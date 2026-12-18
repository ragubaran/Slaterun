# slaterun: Architecture

_Status: v0 shipped 2026-10-29. Updated 2026-12-15 for resume, fork, audit, run diff, trace-to-test, compaction by offloading and the OS sandbox. Planned work is in section 11._

## 1. Shape
slaterun is one Rust crate, `slaterun`, with a library and a binary. It runs one async runtime (tokio) and executes one run at a time. All state lives in one SQLite file.

```
                 slaterun.yaml
                      │
                      ▼
 ┌───────────┐   ┌─────────┐   ┌──────────┐
 │  main.rs  │──▶│ config  │──▶│  check   │  slaterun check
 │   (CLI)   │   └─────────┘   └──────────┘
 └─────┬─────┘
       │ run / replay / resume / fork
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
                      ▲
                      └──── audit · diff · test      (read the log; no outside calls)
```

`slaterun audit` and `slaterun diff` only read the log. `slaterun test` replays frozen fixtures offline through the same scheduler.

### Constraints
- **Canonical JSON** is our own implementation: object keys sorted bytewise, no whitespace. Nothing relies on serde_json's map order.
- **Event ID** is BLAKE3 over the length-prefixed parts `parent`, `kind`, `agent` and the canonical `payload`. `seq`, `ts_ms` and the run ID are never hashed, so identical runs get identical IDs.
- **Effect requests** never contain run IDs, timestamps, absolute paths or API keys. API keys are read from the environment when a request is sent and only go into HTTP headers.
- **`prompt_cache_key`** is the agent name, so related requests share a cache and replays stay byte-identical.
- **The viewer** binds `127.0.0.1` only and renders payloads with `textContent`.
- **Platforms:** Linux and macOS (Windows via WSL2). Shell commands run through `sh -c`. No Docker anywhere. No GPL or LGPL dependencies.
- **Defaults:** `max_tokens` 16000, `max_turns` 20, `loop_threshold` 3, script and function timeout 30 s, shell timeout 120 s, output cap 50,000 characters, HTTP timeout 600 s, 3 retries on 429 and 5xx.

## 2. Modules
| File | Responsibility | Depends on |
|---|---|---|
| `src/canon.rs` | canonical JSON and the length-prefixed BLAKE3 hash | – |
| `src/log.rs` | SQLite schema, runs, append-with-chain, event reads | canon |
| `src/config.rs` | YAML types, load, validation | board (field checks) |
| `src/check.rs` | trigger table, cycle, unwritten-kind and model-ends-run warnings | config |
| `src/audit.rs` | `audit`, `audit_run`: repeated work, unresolved failures, unverified finish | config, log, canon |
| `src/diff.rs` | `diff_runs`, `diff_events`: shared hash prefix, LCS over board writes and effects, token, cost and time deltas | log, canon |
| `src/state.rs` | state directory, default run log path, head-hash anchors | canon, log |
| `src/verify.rs` | `verify_run`, `chain_problems`: recompute the hash chain, compare the head with the anchor | log |
| `src/testing.rs` | `add_fixture`, `run_suite`: trace-to-test fixtures and `--tools-recorded` checks | audit, diff, scheduler, log |
| `src/board.rs` | `Entry`, `Board`, field validation, JSON Schema for kinds | config types |
| `src/provider.rs` | neutral message types, `Provider`, `Providers`, render/send/parse | config, canon |
| `src/effects.rs` | `Mode` (`Live`, `Replay`, `Resume`, `ToolsRecorded`), `Recorded`, `Effects::run` | log, canon |
| `src/budget.rs` | reserve and settle | config, provider (`Usage`) |
| `src/loops.rs` | repeat counter | canon |
| `src/sandbox.rs` | env scrubbing, macOS Seatbelt (`sandbox-exec`), Linux Landlock + seccomp | config, libc |
| `src/script.rs` | `run_cmd`: sandboxed spawn, stdin, timeout, output cap | config, sandbox |
| `src/tools.rs` | `AgentTools`: tool definitions (`post`, `read_entry`, `think`, `read_file`, `write_file`, `shell`), symlink-safe `fs`, execution, approvals | config, board, script, mcp, provider (`ToolDef`) |
| `src/mcp.rs` | `Mcp`: sandboxed connect, list and call over rmcp | config, sandbox, provider (`ToolDef`) |
| `src/agent.rs` | `Ctx`, `model_step`, `script_step`, `post`, board view rendering (`render_view`, `read_entry`) | everything above |
| `src/scheduler.rs` | `run`, `replay`, `resume`, `fork`, `run_tools_recorded`, Ctrl-C handling, `Outcome` | agent, effects, log |
| `src/ui.rs`, `src/ui/index.html` | HTTP API (`/api/runs`, `events`, `budget`, `audit`, `diff`, `stream`), SSE, single-page viewer | log, audit, diff |
| `src/main.rs` | clap CLI: `check`, `run`, `replay`, `resume`, `fork`, `diff`, `test`, `audit`, `runs`, `show`, `ui` | lib |

The rule that keeps later versions additive: **only `effects.rs` decides whether an outside action happens, and only `log.rs` writes state.** Every other module is either pure or is called through `Effects::run`. Resume, fork and trace-to-test were all added this way: each is a new `Mode` or a new reader of the log, with no change to the recording path.

## 3. Runtime model
- **Async runtime:** one multi-threaded tokio runtime (`#[tokio::main]`). The run itself is a single task, so no locks are needed around run state. `Ctx` owns the board, budget, loop detector and effects.
- **Waiting is async:** HTTP (`reqwest`), child processes (`tokio::process`) and MCP all await.
- **SQLite writes are synchronous** on the run task. Each event is one small transaction in WAL mode, which costs well under a model call. v1 moves writes to a dedicated writer task fed by a channel, once parallel wakes exist.
- **Ctrl-C:** `scheduler::finish` races the run against `tokio::signal::ctrl_c()`, with the signal branch first (`biased`), because `ctrl_c()` installs its handler only on first poll. On the signal it appends `run.stop {reason: "interrupted"}` and `run.end`, and the run gets status `interrupted`. Child processes die with the dropped future (`kill_on_drop`).
- **UI:** a separate `slaterun ui` process. It opens the same database read-mostly; WAL allows a concurrent reader while a run writes.

## 4. One model call, end to end
```
agent::model_step
  ├─ render_view(board, trigger, view) → first user message      pure (collapses older entries when `view.max` is set)
  ├─ provider.render(Request)          → (url, body)             pure
  ├─ budget.reserve(price, bytes, max) → Ok or stop              pure
  ├─ effects.run("model.call", {url, body}, live = provider.send)
  │     Live:   send (HTTP, retries)  → raw JSON
  │     Replay: recorded[key].pop()   → raw JSON
  │     then    log.append(model.call {effect_key, request, result})
  ├─ provider.parse(raw)               → Reply {text, calls, usage, raw_assistant}
  ├─ budget.settle(price, usage)       → log.append(cost)
  ├─ loops.observe(agent, key, raw)    → Ok or stop
  └─ for each call: post or read_entry (inline, deterministic) or effects.run("tool.call", …, live = tools.exec)
```

## 5. Storage
File: `--db`, by default `~/.local/state/slaterun/<directory>-<hash>.db` (one per working directory, in `$XDG_STATE_HOME` when set), with SQLite's `-wal` and `-shm` files alongside it. The default sits outside every directory an agent's sandbox can write. When a run ends, `src/state.rs` also appends `run_id head` to `anchors` in the same state directory; `slaterun verify` (`src/verify.rs`) recomputes the hash chain and compares the head with that copy.

```sql
CREATE TABLE runs (
  run_id     TEXT PRIMARY KEY,      -- 16 hex chars
  started_ms INTEGER NOT NULL,
  config     TEXT NOT NULL,         -- YAML exactly as loaded
  replay_of  TEXT,
  status     TEXT NOT NULL DEFAULT 'running',
  head       TEXT,                  -- id of the last event
  resumed_from TEXT,                -- added after v0: the run this one resumed or forked from
  fork_seq     INTEGER              -- added after v0: event seq a fork branched at (NULL for resume)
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

Lineage is stored as columns, not log events: an extra event would make a replay of the resumed run diverge. `Log::open` adds the two columns to databases created by v0.

v0 stores each `model.call` request in full, so storage grows quadratically with conversation length. v1 adds message-level dedup and zstd.

## 6. Replay, resume and fork
`scheduler::replay(log, run_id)`:
1. Read `runs.config` and parse it, with base directory `.`. No file referenced by the config is touched.
2. Call `Recorded::from_events(original events)`.
3. Call `scheduler::run(cfg, text, log, Mode::Replay(recorded), replay_of = run_id)`.
4. Compare the new head with the original head.

Recorded results are queued per request key and remember which agent recorded them, so two agents that make an identical request never receive each other's result, even after a fork or resume that changes the agent order. Every mode goes through the same code path as a live run. The only difference is the branch inside `Effects::run`, which is why replay doubles as the test harness.

| Mode | Recorded results | When they run out | Used by |
|---|---|---|---|
| `Live` | none | – | `run` |
| `Replay` | all of them, in order per request and agent; a missing one is a `replay diverged` error | – (the run must end with the same head) | `replay`, `test` |
| `Resume` | all of them, in order | effects go live | `resume`, `fork` |
| `ToolsRecorded` | `tool.call`, `mcp.list`, and `script.run` when the key matches | `model.call` always runs live | `run --tools-recorded`, `test --tools-recorded` |

**Resume.** `scheduler::resume(log, run_id, cfg, text)` starts a new run with `resumed_from = run_id`.
- The config file is required: live effects resolve relative paths against its directory, and the stored text does not record it. Editing it lets the user raise `budget` or `loop_threshold`. A change that alters requests (an instruction, a model) diverges before the switch and fails, so a resume never silently mixes a changed run with recorded data.
- `mcp.list` always runs live in resume mode, and the listed tools must equal the recorded list; otherwise the run errors with "MCP server changed since the original run".
- Spend is rebuilt from the replayed cost settlements, so the budget covers the whole task across resumes.
- It works on `interrupted`, `running` (crashed), `budget` and `error` runs. A `loop` run hits the same loop again unless `loop_threshold` is raised.

**Fork.** `scheduler::fork(log, run_id, at_seq, cfg, text)` is resume with a stop point. `at_seq` must be in `0..=last_seq`. Only events with `seq <= at_seq` become the recorded prefix. The new run stores `resumed_from` and `fork_seq`, then continues live with the edited config. Resume is fork at the last event.

**Known risk.** If the process dies after an effect ran but before SQLite recorded it (say, a `shell` command that wrote a file), `resume` runs that effect again. Fixing it needs idempotency keys, which are not planned. The release notes say so.

## 7. Reading the log: audit, diff and test
These three never write to a run.
- **Audit.** `audit(cfg, events, resume_at)` is a pure function over one run's events and its stored config. It reports repeated work, unresolved failures and how the run finished (verified by a script participant, unverified when a model agent wrote the `until` kind, or incomplete). In a resumed run, `resume_at` is the original's effect count, so work redone after the resume is marked. `slaterun audit` exits 1 on an unresolved failure or an unverified or incomplete finish.
- **Diff.** `diff_runs` aligns two runs by event ID, which gives the exact shared prefix in one pass. After the first divergence it computes an LCS over board writes and external effects, plus token, cost and wall-clock deltas. `slaterun diff --json` and `/api/runs/{id}/diff/{other}` return the same report.
- **Test.** `slaterun test add <run-id>` writes a self-contained JSON `Fixture` (name, source run, expected status, expected head, config, events). `slaterun test` replays every fixture in memory and fails if the status or head hash differs, or if `audit` is not clean (`--allow-unverified` relaxes the last check). With `--tools-recorded <config>` it runs the new config's models live while serving recorded tool and MCP results, which tests a model or prompt upgrade with no outside side effects.

### Compaction by offloading
An agent with `view: { max, pin }` gets a bounded board view without a summary. When the view holds more than `max` unpinned entries, the oldest collapse in whole blocks of `max / 2` into one line (`[#3-#41 collapsed: 37 finding. Call read_entry to see one.]`), so the cached prompt prefix breaks once per block instead of on every step. Pinned kinds never collapse. `read_entry {n}` returns one entry if its kind is in the agent's `reads`; it is deterministic, is not an effect, and replays by re-execution. Only agents with `view.max` are offered the tool, so other agents keep an unchanged tool list and cache prefix. The board itself stays append-only and complete.

## 8. Process and trust boundaries
| Boundary | What crosses it | v0 control |
|---|---|---|
| Network to providers | request bodies, API keys in headers | keys come from the environment at send time; never logged |
| Child processes (shell, functions, scripts) | JSON on stdin, text on stdout and stderr | env scrubbing, OS sandbox (`workspace-write` + `net: deny` default via Seatbelt / Landlock + seccomp; `net: proxy` reaches only `sandbox.net_allow` hosts through a loopback proxy, kernel-restricted to that port via Seatbelt or Landlock v4, logged as `net.request`), approvals, timeouts, output cap; the run log, and the directories that hold it, are denied to them (Seatbelt) and the log to `write_file` (checked on the opened file, not just the path), but on Linux a `shell` tool could reach a log inside a writable directory, so `run`, `resume` and `fork` refuse to start such an agent (`--allow-exposed-log` overrides) and the default log is outside every writable directory |
| MCP servers | MCP JSON-RPC over stdio | env scrubbing, OS sandbox, approvals; listing and calls recorded |
| Local browser | event JSON | bound to 127.0.0.1; requests must be addressed to a loopback host (DNS-rebinding guard); rendered with `textContent` |

## 9. Dependencies
| Crate | Use | License |
|---|---|---|
| tokio, futures | runtime, child processes, SSE stream | MIT |
| serde, serde_json | types, JSON | MIT/Apache-2.0 |
| serde_yaml_ng | YAML (maintained fork, same API as serde_yaml) | MIT/Apache-2.0 |
| reqwest (rustls) | HTTPS | MIT/Apache-2.0 |
| rusqlite (bundled) | SQLite | MIT; SQLite itself is public domain |
| blake3 | hashing | CC0/Apache-2.0 |
| rmcp | MCP client (stdio) | Apache-2.0 |
| libc | Landlock and seccomp syscalls in the sandbox | MIT/Apache-2.0 |
| clap | CLI | MIT/Apache-2.0 |
| axum | UI server | MIT |
| anyhow | errors | MIT/Apache-2.0 |
| tempfile, tower (dev only) | tests | MIT/Apache-2.0 |

No GPL or LGPL. CI runs `cargo deny check licenses advisories` against `deny.toml`, which allows only permissive licenses.

## 10. Testing
- **Unit tests** live inside each module (`#[cfg(test)]`) and need no network.
- **Provider tests** use JSON fixtures inline.
- **The `script` provider** makes full runs testable offline. It serves OpenAI-shaped responses from a JSONL file.
- **Integration tests:**
  - `tests/scheduler.rs`: full runs and replays through the library.
  - `tests/cli.rs`: runs the built binary (`CARGO_BIN_EXE_slaterun`).
- **Replay identity is the main correctness test.** Every scheduler test replays its run and asserts an identical head, after deleting the responses file.
- **Resume, fork and audit** have their own tests: a budget-stopped run resumes without redoing recorded calls, a changed instruction diverges before the switch, a SIGINT test interrupts and resumes a real process, and an old database gains the new columns.
- **Benchmarks:** `tests/benchmarks_and_live.rs` measures recorder overhead, cost accuracy, prompt-cache prefix stability and the board-versus-single-agent token baseline against a fake provider. Its live-provider smoke test runs only when `SLATERUN_LIVE_MODEL` is set.
- **CI** (GitHub Actions, on pull requests only): `cargo clippy -D warnings`, `cargo test --locked` on Linux and macOS, a release build, and `cargo deny`. Tagging `v*` builds Linux and macOS tarballs for x86_64 and arm64 with `SHA256SUMS`.
- **Project fixtures:** `slaterun test` runs the frozen runs in `tests/slaterun/` offline in CI.
- **End-to-end tests** drive the built binary (`tests/cli.rs`): check, run, replay, audit, show and runs; every shipped example through `check`; Ctrl-C then resume; and fork, diff and trace-to-test, including a tampered fixture that must fail. `tests/scheduler.rs` covers full runs, replay identity, divergence and resume through the library. The viewer's HTTP API is tested with in-process requests (`src/tests/ui.rs`), not a real browser.

**Latest verified run** (2026-12-15, remote Linux VM, 6 vCPUs, Rust 1.100.0, `--locked`):

| Check | Result |
|---|---|
| `cargo test` | 107 passed, 0 failed: 90 unit (library), 2 unit (binary), 3 benchmark, 4 CLI end-to-end, 8 scheduler integration |
| `cargo clippy --all-targets -D warnings` | clean |
| `cargo deny check licenses advisories` | ok |
| Release binary | 15.2 MB (15,233,352 bytes); release build 166 s from a cold target directory |
| End-to-end smoke on the release binary (fake provider, 1 agent, 9 events) | `run` 0.07 s wall, 9.7 MB peak RSS; `replay` 0.05 s, identical head; `fork --at 3` identical to its source; database 36 KB |

These numbers use a fake provider, so they measure the recorder and scheduler, not network or model latency. The live-provider smoke test returns early, and still reports `ok`, when `SLATERUN_LIVE_MODEL` is unset, so a passing run says nothing about live providers unless you set it.

## 11. Evolution
Shipped since v0: resume and Ctrl-C handling, fork, audit, run diff, trace-to-test, compaction by offloading, the OS sandbox and release packaging.

| Later change | Architectural move |
|---|---|
| Compile time grows | split into `slaterun-log`, `slaterun-config`, `slaterun-llm`, `slaterun-tools`, `slaterun-mcp`, `slaterun-core`, `slaterun-ui` and `slaterun-cli` along the module boundaries above |
| Parallel wakes (v1) | writer task plus channel for `Log`; the scheduler spawns steps; in-memory broadcast for an in-process UI |
| Processors (v1) | middleware around `Effects::run`, with before and after events |
| Breakpoints (v2) | `Log::append` consults a predicate and waits on a resume channel |
| Egress proxy (v2) | loopback HTTP/HTTPS proxy with domain allowlist when `net` needs per-host rules |
| Streamable HTTP MCP | a second `rmcp` transport next to stdio in `mcp.rs` |
| Fresh wake on context pressure (F5) | a `StepEnd::ContextFull` variant in `agent.rs`; the scheduler pushes the same agent's wake to the front of the queue. The decision uses request bytes only, so replay stays identical. |
| Harness participant (F6) | an adapter per harness output format; the whole harness run is one `harness.run` effect, so board-level replay stays exact and steps inside it are recorded but not individually replayable |
