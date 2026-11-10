# Slaterun

An open-source agent runtime in one binary. Agents coordinate on a shared board, and every step is recorded in a hash-chained log you can watch, replay and test.

## Concepts

- **Board.** A shared, append-only list of typed entries (`question`, `finding`, …) for one run. Agents read it and post to it.
- **Agent.** A board participant: a *model agent* (`model:`) calling an LLM, or a *script participant* (`run:`) running a local command. Each wakes on a trigger (`on: kind` or `on: {kind, min}`) and declares what it reads and writes.
- **Effect.** Any nondeterministic step — a model call, tool call, script run or MCP listing. `effects.rs` is the only place that decides whether it actually runs (live) or replays a recorded result.
- **Log.** Every step appends a hash-chained event to a SQLite file. `log.rs` is the only writer of state. `slaterun replay <run-id>` re-runs a recorded run with zero outside calls and checks the resulting head ID matches.
- **Guards.** A budget (`run.budget.usd` / `.steps`) and loop detection (repeated identical effects) stop a run before it burns money or spins forever.

## Architecture

One Rust crate (library + binary) on tokio, one run at a time, all state in one SQLite file:

```
slaterun.yaml → config → check          (slaterun check)
             → scheduler (board scan → wake queue → step → end checks)
                  → agent (model step / script step)
                     → effects (live: do it / replay: pop recorded result) → log
                        → provider (OpenAI, Anthropic, script)  → HTTPS
                        → tools (think, fs, shell, functions, MCP)
                        → mcp (rmcp over stdio)
                        → script (spawn, stdin/stdout, timeout)
             → log (SQLite, WAL) ← ui (axum, SSE) ← browser
```

| Module | Responsibility |
|---|---|
| `canon` | canonical JSON + BLAKE3 hashing |
| `log` | SQLite schema, hash-chained event log |
| `config` / `check` | YAML config, validation, trigger table |
| `board` | entries, field validation, JSON Schema |
| `provider` | OpenAI / Anthropic / script request-response |
| `effects` | the live-vs-replay boundary |
| `budget` / `loops` | spend cap, loop detection |
| `audit` | `slaterun audit`: repeated work, unresolved failures, unverified finish |
| `tools` / `mcp` / `script` | built-in tools, MCP client, command runner |
| `agent` / `scheduler` | model/script steps, the run loop, replay |
| `ui` | trace viewer: HTTP API, SSE, single-page app |

Full write-up, module dependencies and runtime model: [docs/architecture.md](docs/architecture.md). Behavior and contracts: [docs/design.md](docs/design.md). Product context: [docs/product.md](docs/product.md).

## Quick start

```sh
cargo install --path .
export ANTHROPIC_API_KEY=...
slaterun check examples/verified-answer.yaml   # trigger table and warnings
slaterun run examples/verified-answer.yaml     # live run, recorded to slaterun.db
slaterun replay <run-id>         # exact replay with zero outside calls
slaterun ui                      # http://127.0.0.1:7878
```

[`examples/verified-answer.yaml`](examples/verified-answer.yaml) has model agents research and draft an answer, while a script participant ([`checks/verify.py`](examples/checks/verify.py)) decides when the run is done. `slaterun check` warns when a model agent can end a run by writing the `until` kind itself.

## Trace viewer

`slaterun ui` serves a single-page trace viewer (a static design reference lives at [docs/ui-mockup.html](docs/ui-mockup.html), kept in lockstep with the live page):

- a searchable run list with a status LED per run (running / done / stopped / error);
- stat cards for cost and steps vs. `budget.usd`/`budget.steps`, run duration and the agents involved;
- a live (SSE) event accordion — expand a row for syntax-highlighted, copyable JSON;
- a filter chip per event kind with live counts, plus full-text event search (`/` to focus);
- a light/dark theme toggle that remembers your choice.

## Security (v0)

v0 has **no sandbox**. Shell tools, functions, scripts and MCP servers run with your user's permissions. `ask` approvals prompt on the terminal and deny when there is no terminal. The viewer listens on 127.0.0.1 only, with no authentication; it does load its fonts from Google Fonts, but sends no run or event data there. An OS sandbox (Landlock and seccomp, or Seatbelt) arrives in v2.

License: Apache-2.0. Slaterun™ is a trademark of the Slaterun project owner. The license covers the code, not the name or logo.
