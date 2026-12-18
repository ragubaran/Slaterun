# slaterun

[![CI](https://github.com/ragubaran/slaterun/actions/workflows/ci.yml/badge.svg)](https://github.com/ragubaran/slaterun/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**Stop paying for runaway agents. slaterun runs multi-agent workflows with a hard cost cap, records every step, replays any run offline with zero API calls, and freezes it into a CI test. One Rust binary, one SQLite file, no services.**

<p align="center"><img src="docs/assets/features.svg" alt="slaterun features: shared board, hard cost cap, exact replay, resume, fork and diff, audit, trace to test, context offloading, OS sandbox" width="900"></p>

| Without slaterun | With slaterun |
|---|---|
| An agent loops and burns your budget while you watch the dashboard. | `budget.usd` / `budget.steps` and loop detection stop the run before it overspends. |
| "Replay" calls the model again and comes out different. | `slaterun replay` re-runs from the log with no network and checks the head hash matches. |
| A bad run is a screenshot in a bug report. | `slaterun test add` freezes it into a fixture; `slaterun test` runs it offline in CI. |
| Tracing means running ClickHouse, Postgres and Redis. | `slaterun ui` reads one local SQLite file. |

## Quick start

```sh
# 1. Install (macOS & Linux), or build from source with: cargo install --path .
curl -fsSL https://raw.githubusercontent.com/ragubaran/slaterun/main/scripts/install.sh | sh

# 2. Check and run the example (`check` is free; `run` needs a model key)
git clone https://github.com/ragubaran/slaterun && cd slaterun
export ANTHROPIC_API_KEY=...
slaterun check examples/verified-answer.yaml
slaterun run examples/verified-answer.yaml

# 3. Replay it exactly with zero outside calls, then open the trace viewer
slaterun replay <run-id>
slaterun ui                                    # http://127.0.0.1:7878
```

[`examples/verified-answer.yaml`](examples/verified-answer.yaml) has model agents research and draft an answer, while a script participant ([`checks/verify.py`](examples/checks/verify.py)) decides when the run is done. `slaterun check` warns when a model agent can end a run by writing the `until` kind itself.

More commands:

```sh
slaterun fork <run-id> --at 6 edited.yaml      # branch from event #6 and continue live
slaterun diff <run-id> <fork-run-id>           # compare prefix, board/tool diffs, tokens and cost
slaterun test add <run-id> --name verified     # freeze run into tests/slaterun/verified.json
slaterun test                                  # offline CI regression + clean-audit check
slaterun verify <run-id>                       # recompute the hash chain, compare the head with the outside copy
```

## Concepts

- **Board.** A shared, append-only list of typed entries (`question`, `finding`, …) for one run. Agents read it and post to it.
- **Agent.** A board participant: a *model agent* (`model:`) calling an LLM, or a *script participant* (`run:`) running a local command. Each wakes on a trigger (`on: kind` or `on: {kind, min}`) and declares what it reads and writes.
- **Effect.** Any nondeterministic step — a model call, tool call, script run or MCP listing. `effects.rs` is the only place that decides whether it actually runs (live) or replays a recorded result.
- **Log.** Every step appends a hash-chained event to a SQLite file. `log.rs` is the only writer of state. `slaterun replay <run-id>` re-runs a recorded run with zero outside calls and checks the resulting head ID matches. By default the file lives under `~/.local/state/slaterun/` (one per working directory), outside anything an agent's sandbox can write; `--db` overrides. When a run ends, its head hash is also appended to `anchors` in that directory, and `slaterun verify <run-id>` recomputes the chain and compares the head with that copy.
- **Guards.** A budget (`run.budget.usd` / `.steps`) and loop detection (repeated identical effects) stop a run before it burns money or spins forever.

Module map, runtime model and storage layout: [docs/architecture.md](docs/architecture.md). Product context: [docs/product.md](docs/product.md).

## Trace viewer

`slaterun ui` serves a single-page trace viewer:

- a searchable run list with a status LED per run (running / done / stopped / error);
- stat cards for cost and steps vs. `budget.usd`/`budget.steps`, run duration and the agents involved;
- a live (SSE) event accordion — expand a row for syntax-highlighted, copyable JSON;
- a filter chip per event kind with live counts, plus full-text event search (`/` to focus);
- a light/dark theme toggle that remembers your choice.

## Security & Sandbox

Child processes (`shell`, functions, script participants and MCP servers) run inside a built-in OS sandbox by default (`sandbox: { fs: workspace-write, net: deny }`), with per-agent overrides supported:

- **Environment scrubbing (all platforms):** child processes start with a cleared environment plus a safe baseline (`PATH`, `HOME`, `TMPDIR`, locale/terminal vars) and any variable names listed in `sandbox.env`. Provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …) never leak into tools by default.
- **Filesystem confinement (`fs: workspace-write | read-only | off`):** enforced by Seatbelt (`sandbox-exec`) on macOS and Landlock on Linux. `workspace-write` limits writes to the project directory, system temp directories and `sandbox.writable`; `read-only` also blocks the built-in `write_file` tool. `read_file` and `write_file` reject absolute paths, `..` and symlinks escaping the project, and `write_file` opens every path component without following symlinks, so a link swapped in after the check cannot redirect the write.
- **Network control (`net: deny | allow | proxy`):** default `deny`, enforced by Seatbelt on macOS and seccomp-bpf on Linux, which refuses `AF_INET`/`AF_INET6` sockets, `io_uring_setup` and every syscall from another ABI (32-bit compat, x32). `net: proxy` reaches only the hosts in `sandbox.net_allow` (exact names or `*.`-wildcards, optionally restricted to given ports), through a loopback HTTP/HTTPS proxy the runtime starts for the child; `sandbox.net_deny_private` (default on) also blocks loopback, link-local, RFC 1918 and the cloud metadata address even for an allowed name, checked against the address actually resolved. On macOS, Seatbelt restricts outbound connections to that one proxy port. On Linux, this needs Landlock ABI v4 (kernel ≥ 6.7) to restrict `connect()` to the proxy's port — and that kernel rule keys on the port number alone, not the destination address, so it is best-effort rather than a hard guarantee (see NET-2 in the design notes); on an older kernel, `net: proxy` fails closed instead of running with no kernel enforcement. Every connect attempt, allowed or not, is logged as a `net.request` event.
- **Run log protection:** the SQLite log is the flight recorder, so agents must not rewrite it. `write_file` refuses it (and the anchor file) everywhere, and on macOS the Seatbelt profile denies writes to them and refuses to rename or remove the directories that hold them. On Linux, Landlock cannot carve a file out of a writable directory, so a `shell` tool could modify a log kept inside the project or `/tmp`. The default log location is outside those, and `run`, `resume` and `fork` refuse to start an agent with a `shell` tool when the log is somewhere its sandbox can write, unless you pass `--allow-exposed-log`; the same goes for a `--state-dir` it can write, because anchors there could be forged. `slaterun verify` catches a rewrite that left the hashes stale; the head hash recorded outside the log catches one that recomputed them.
- **Reads are not restricted.** The sandbox limits writes and network, not reads, so a command can read any file you can. Keep `net: deny` (the default) on agents that run untrusted model-chosen commands.
- **Approvals & UI:** `ask` approvals prompt on the terminal and deny when there is no terminal. The viewer listens on `127.0.0.1` only, answers only requests addressed to `localhost`, `127.0.0.1` or `[::1]` (which blocks DNS-rebinding), and has no authentication. It loads fonts from Google Fonts, sending no run or event data there.

License: MIT. slaterun™ is a trademark of the slaterun project owner. The license covers the code, not the name or logo.
