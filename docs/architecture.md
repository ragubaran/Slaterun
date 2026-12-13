# Slaterun: Architecture

_Status: draft for review, 2026-10-12. This document covers how v0 is put together. Behaviour and contracts are in [design.md](design.md); build order is in [implementation_plan.md](implementation_plan.md)._

## 1. Shape
v0 is one Rust crate, `slaterun`, with a library and a binary. It runs one async runtime (tokio) and executes one run at a time. All state lives in one SQLite file.

```
                 slaterun.yaml
                      │
                      ▼
 ┌───────────┐   ┌─────────┐   ┌──────────┐
 │  main.rs  │──▶│ config  │──▶│  check   │  slaterun check
 │   (CLI)   │   └─────────┘   └──────────┘
 └─────┬─────┘
       │ run / replay
       ▼
 ┌────────────────────────────────────────────────────────────┐
 │ scheduler   board scan → wake queue → step → end checks    │
 │    │                                                       │
 │    ▼                                                       │
 │ agent       model step (prompt, post, turn loop)           │
 │             script step (stdin/stdout JSON)                │
 │    │                                                       │
 │    ▼                                                       │
 │ effects     Live: do it │ Replay: pop recorded result      │──▶ log (append event)
 │    │                                                       │
 │    ├──▶ provider   render / send / parse (OpenAI, Anthropic, script)  ──▶ HTTPS
 │    ├──▶ tools      think, fs, shell, functions, MCP, approvals        ──▶ child processes
 │    ├──▶ mcp        rmcp client over stdio                             ──▶ MCP servers
 │    └──▶ script     spawn command, JSON in/out, timeout                ──▶ child processes
 │                                                            │
 │ budget  loops  board   (pure state, owned by the run)      │
 └────────────────────────────────────────────────────────────┘
                      │
                      ▼
             log (SQLite, WAL) ◀──── ui (axum, SSE polling) ◀── browser
```

## 2. Modules
| File | Responsibility | Depends on |
|---|---|---|
| `src/canon.rs` | canonical JSON and the length-prefixed BLAKE3 hash | – |
| `src/log.rs` | SQLite schema, runs, append-with-chain, event reads | canon |
| `src/config.rs` | YAML types, load, validation | board (field checks) |
| `src/check.rs` | trigger table, cycle, unwritten-kind and model-ends-run warnings | config |
| `src/audit.rs` | `audit`, `audit_run`: repeated work, unresolved failures, unverified finish | config, log, canon |
| `src/board.rs` | `Entry`, `Board`, field validation, JSON Schema for kinds | config types |
| `src/provider.rs` | neutral message types, `Provider`, `Providers`, render/send/parse | config, canon |
| `src/effects.rs` | `Mode`, `Recorded`, `Effects::run` | log, canon |
| `src/budget.rs` | reserve and settle | config, provider (`Usage`) |
| `src/loops.rs` | repeat counter | canon |
| `src/sandbox.rs` | env scrubbing, macOS Seatbelt (`sandbox-exec`), Linux Landlock + seccomp | config, libc |
| `src/script.rs` | `run_cmd`: sandboxed spawn, stdin, timeout, output cap | config, sandbox |
| `src/tools.rs` | `AgentTools`: tool definitions, symlink-safe `fs`, execution, approvals | config, board, script, mcp, provider (`ToolDef`) |
| `src/mcp.rs` | `Mcp`: sandboxed connect, list and call over rmcp | config, sandbox, provider (`ToolDef`) |
| `src/agent.rs` | `Ctx`, `model_step`, `script_step`, `post` | everything above |
| `src/scheduler.rs` | `run`, `replay`, `resume`, `Outcome` | agent, effects, log |
| `src/ui.rs`, `src/ui/index.html` | HTTP API, SSE, single-page viewer | log |
| `src/main.rs` | clap CLI | lib |

The rule that keeps later versions additive: **only `effects.rs` decides whether an outside action happens, and only `log.rs` writes state.** Every other module is either pure or is called through `Effects::run`.

## 3. Runtime model
- **Async runtime:** one multi-threaded tokio runtime (`#[tokio::main]`). The run itself is a single task, so no locks are needed around run state. `Ctx` owns the board, budget, loop detector and effects.
- **Waiting is async:** HTTP (`reqwest`), child processes (`tokio::process`) and MCP all await.
- **SQLite writes are synchronous** on the run task. Each event is one small transaction in WAL mode, which costs well under a model call. v1 moves writes to a dedicated writer task fed by a channel, once parallel wakes exist.
- **UI:** a separate `slaterun ui` process. It opens the same database read-mostly; WAL allows a concurrent reader while a run writes.

## 4. One model call, end to end
```
agent::model_step
  ├─ provider.render(Request)          → (url, body)             pure
  ├─ budget.reserve(price, bytes, max) → Ok or stop              pure
  ├─ effects.run("model.call", {url, body}, live = provider.send)
  │     Live:   send (HTTP, retries)  → raw JSON
  │     Replay: recorded[key].pop()   → raw JSON
  │     then    log.append(model.call {effect_key, request, result})
  ├─ provider.parse(raw)               → Reply {text, calls, usage, raw_assistant}
  ├─ budget.settle(price, usage)       → log.append(cost)
  ├─ loops.observe(agent, key, raw)    → Ok or stop
  └─ for each call: post (inline) or effects.run("tool.call", …, live = tools.exec)
```

## 5. Storage
File: `slaterun.db`, with SQLite's `-wal` and `-shm` files alongside it.

```sql
CREATE TABLE runs (
  run_id     TEXT PRIMARY KEY,      -- 16 hex chars
  started_ms INTEGER NOT NULL,
  config     TEXT NOT NULL,         -- YAML exactly as loaded
  replay_of  TEXT,
  status     TEXT NOT NULL DEFAULT 'running',
  head       TEXT,                  -- id of the last event
  resumed_from TEXT                 -- added after v0; Log::open adds it to older databases
);
CREATE TABLE events (
  run_id  TEXT NOT NULL,
  seq     INTEGER NOT NULL,         -- 1, 2, 3 … within the run
  id      TEXT NOT NULL,            -- BLAKE3 hex; equal across identical runs
  parent  TEXT,
  kind    TEXT NOT NULL,
  agent   TEXT,
  payload TEXT NOT NULL,            -- canonical JSON
  ts_ms   INTEGER NOT NULL,         -- not hashed
  PRIMARY KEY (run_id, seq)
);
```

v0 stores each `model.call` request in full, so storage grows quadratically with conversation length. v1 adds message-level dedup and zstd (see [performance.md](performance.md)).

## 6. Replay
`scheduler::replay(log, run_id)`:
1. Read `runs.config` and parse it, with base directory `.`. No file referenced by the config is touched.
2. Call `Recorded::from_events(original events)`.
3. Call `scheduler::run(cfg, text, log, Mode::Replay(recorded), replay_of = run_id)`.
4. Compare the new head with the original head.

The replay goes through the same code path as a live run. The only difference is the branch inside `Effects::run`, which is why replay doubles as the test harness.

`scheduler::resume(log, run_id, cfg, text)` is the same path with `Mode::Resume(recorded)`: recorded results are served until all are used, then effects go live (design.md §7). The new run gets `resumed_from = run_id`.

## 7. Process and trust boundaries
| Boundary | What crosses it | v0 control |
|---|---|---|
| Network to providers | request bodies, API keys in headers | keys come from the environment at send time; never logged |
| Child processes (shell, functions, scripts) | JSON on stdin, text on stdout and stderr | env scrubbing, OS sandbox (`workspace-write` + `net: deny` default via Seatbelt / Landlock + seccomp), approvals, timeouts, output cap |
| MCP servers | MCP JSON-RPC over stdio | env scrubbing, OS sandbox, approvals; listing and calls recorded |
| Local browser | event JSON | bound to 127.0.0.1; rendered with `textContent` |

## 8. Dependencies
| Crate | Use | License |
|---|---|---|
| tokio, futures | runtime, child processes, SSE stream | MIT |
| serde, serde_json | types, JSON | MIT/Apache-2.0 |
| serde_yaml_ng | YAML (maintained fork, same API as serde_yaml) | MIT/Apache-2.0 |
| reqwest (rustls) | HTTPS | MIT/Apache-2.0 |
| rusqlite (bundled) | SQLite | MIT; SQLite itself is public domain |
| blake3 | hashing | CC0/Apache-2.0 |
| rmcp | MCP client | Apache-2.0 |
| clap | CLI | MIT/Apache-2.0 |
| axum | UI server | MIT |
| anyhow | errors | MIT/Apache-2.0 |
| tempfile, tower (dev only) | tests | MIT/Apache-2.0 |

No GPL or LGPL. v1 adds `cargo deny` to CI to enforce this.

## 9. Testing
- **Unit tests** live inside each module (`#[cfg(test)]`) and need no network.
- **Provider tests** use JSON fixtures inline.
- **The `script` provider** makes full runs testable offline. It serves OpenAI-shaped responses from a JSONL file.
- **Integration tests:**
  - `tests/scheduler.rs`: full runs and replays through the library.
  - `tests/cli.rs`: runs the built binary (`CARGO_BIN_EXE_slaterun`).
- **Replay identity is the main correctness test.** Every scheduler test replays its run and asserts an identical head, after deleting the responses file.

## 10. Evolution
| Later change | Architectural move |
|---|---|
| Compile time grows | split into `slaterun-log`, `slaterun-config`, `slaterun-llm`, `slaterun-tools`, `slaterun-mcp`, `slaterun-core`, `slaterun-ui` and `slaterun-cli` (see [idea.md](idea.md)) along the module boundaries above |
| Parallel wakes (v1) | writer task plus channel for `Log`; the scheduler spawns steps; in-memory broadcast for an in-process UI |
| Processors (v1) | middleware around `Effects::run`, with before and after events |
| Fork (v1) | `Mode::Replay` with a stop point that switches to `Mode::Live` |
| Breakpoints (v2) | `Log::append` consults a predicate and waits on a resume channel |
| Egress proxy (v2) | loopback HTTP/HTTPS proxy with domain allowlist when `net` needs per-host rules |
