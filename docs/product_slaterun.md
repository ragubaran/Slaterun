# Slaterun: Product, Features and Release Status

_Written for the release lead. Status as of 2026-11-01, checked against `main` at `545d6c1`. Deeper detail lives in [product.md](product.md) (vision and market), [design.md](design.md) (behaviour and contracts) and [architecture.md](architecture.md) (modules and storage)._

## At a glance
- **What it is:** an open-source agent runtime shipped as one Rust binary. Agents coordinate on a shared board, and every step is written to a hash-chained log you can watch live, replay exactly and inspect in a local web viewer.
- **Where it is:** v0 ("easy mode") is feature-complete on `main`; `feat/harness-lessons` adds F1 (`examples/verified-answer.yaml` + `check` warning), F2 (compaction by offloading + `read_entry`), F3 (`interrupted` + `slaterun resume`), F4 (`slaterun audit` + UI panel), the OS sandbox (`src/sandbox.rs`: env scrubbing, macOS Seatbelt, Linux Landlock + seccomp), symlink-escape protection in file tools, and GitHub Actions CI. All 76 tests pass. The crate is at version `0.0.1`.
- **What is not done:** nothing has been released to crates.io or tagged yet. Live model providers are not covered by automated tests.
- **Biggest known limitation:** network sandboxing is currently binary (`net: deny | allow`); per-domain allowlisting via a loopback egress proxy arrives in v2.

## 1. The product

### The problem
Agent frameworks run agents well but explain them poorly. Monitoring is a separate system added later. In most tools today:
- self-hosting the tracing stack means running several services, such as ClickHouse, Postgres and Redis;
- an observer can log a runaway loop but cannot stop it, so cost overruns still happen;
- replay calls the model again, so the replayed run comes out different;
- traces rarely become regression tests.

### Who it is for
1. **Developers building agents** who want to see and fix what an agent did, on their own machine.
2. **Teams shipping agents to CI and production** who need cost caps, an audit trail and regression tests without buying a platform.
3. **Privacy-bound users** (regulated, air-gapped or on-prem) who cannot send traces to a SaaS.

### Who it is not for
- Fixed, known flows (ETL, a three-step pipeline). A script or a graph framework is simpler.
- High-traffic, multi-tenant chat backends. There is no hosted control plane.
- Non-developers who want drag-and-drop automation.
- Teams already happy with LangSmith or Langfuse who only need tracing.

### The core idea: the log is the program
Two design decisions sit underneath everything:

1. **Agents coordinate on a board, not a chain or graph.** Agents never call each other. Each agent declares which entry kind wakes it (`on`), which kinds it can see (`reads`) and which it may post (`writes`). Nobody draws the flow; it follows from what is on the board.
2. **The board is built from an append-only event log.** Every board write, model call, tool call and budget decision is an event whose ID is a BLAKE3 hash of its content and its parent. Identical runs produce identical IDs.

Because orchestration state and trace are the same data, the live viewer, replay, budgets and loop detection all read one structure. No separate monitoring system is needed.

A minimal config looks like this:

```yaml
board:
  question: { text: string }
  finding:  { claim: string, source: string }
  answer:   { text: string }

agents:
  researcher: { model: anthropic/claude-sonnet-5-5, on: question, reads: [question, finding], writes: [finding] }
  writer:     { model: ollama/qwen3, on: { kind: finding, min: 3 }, reads: [question, finding], writes: [answer] }

run:
  post: { question: { text: "Which OSS agent runtimes ship a local trace UI?" } }
  until: answer
  budget: { usd: 2.00, steps: 60 }
```

### Positioning
Replay, diff, trace-to-test and loop detection each exist somewhere in the market already, but spread across separate tools, sold as SaaS or tied to heavy stacks. What no shipping product has is board orchestration on an event log, plus the full combination in one binary with no services. The closest rivals are docker-agent (records and diffs runs, but has no viewer or cost cap) and Laminar (has a debugger, but needs its SDK and ClickHouse). The edge comes from the combination, so the roadmap features need to keep shipping together. Full comparison: [difference.md](difference.md).

## 2. Features shipped in v0

### Commands
| Command | What it does |
|---|---|
| `slaterun check <file>` | Validates the config, prints which kind wakes which agent, and warns about cycles, kinds nobody writes and name collisions. Spends nothing. |
| `slaterun run <file>` | Runs the agents live and records every step to `slaterun.db`. |
| `slaterun replay <run-id>` | Re-runs a recorded run using only recorded results, with zero network calls, and reports `identical` or `diverged`. |
| `slaterun runs` | Lists recorded runs. |
| `slaterun resume <run-id> <file>` | Continues a stopped, interrupted or crashed run: recorded results first, then live. |
| `slaterun audit <run-id>` | Checks a run's log for repeated work, unresolved failures and an unverified finish. Exit 1 on a problem. |
| `slaterun show <run-id>` | Prints a run's events, one per line. |
| `slaterun ui` | Serves the live trace viewer at `http://127.0.0.1:7878`. |

### Capabilities
| Area | What the user gets |
|---|---|
| **Board orchestration** | YAML-defined agents with typed board entries. Triggers are `on: kind` or `on: {kind, min}`. Agent output that does not match a declared kind is rejected and recorded. Steps run one at a time in a fixed order, so runs are deterministic. |
| **Script participants** | A board participant can be a local command (`run:`) instead of a model, for deterministic steps such as validation. JSON in on stdin, JSON lines out on stdout, in any language. |
| **Functions** | Custom tools for the model, backed by a local command, with no MCP server needed. |
| **Model providers** | OpenAI, Anthropic, Fireworks and Ollama built in. Any OpenAI-compatible server (llama.cpp, vLLM and others) via `base_url`. Provider responses are stored as raw JSON. |
| **Prompt caching** | Stable prompt layout and `prompt_cache_key` per agent; Anthropic cache breakpoints. Cost tracking prices cached tokens separately. |
| **Tools** | Built-in `think`, `read_file`, `write_file` and `shell`, plus MCP servers over stdio. |
| **Approvals** | Per toolset: `ask`, `auto` or `deny`. `ask` prompts in the terminal and denies when there is no terminal. Every decision is recorded. |
| **OS sandbox** | Default `fs: workspace-write, net: deny` across `shell`, functions, scripts and MCP servers, with per-agent overrides. Scrubs environment variables (no leaked provider API keys), enforces filesystem boundaries via macOS Seatbelt or Linux Landlock, and blocks `AF_INET`/`AF_INET6` sockets when `net: deny`. |
| **Budget cap** | Per-run dollar and step limits. Each model call reserves a worst-case cost before it is sent, so a run cannot exceed its dollar budget as long as the configured prices are right. |
| **Loop detection** | Stops the run when an agent repeats an identical call with an identical result (default threshold: 3). |
| **Exact replay** | Any run can be replayed offline with no API keys, and the result is checked hash-for-hash against the original. |
| **Event log** | One SQLite file. Hash-chained events, tamper-evident by construction. |
| **Trace viewer** | Searchable run list with a status light per run; cost, steps, duration and agent cards with budget meters; a live-updating event list with syntax-highlighted, copyable JSON; a filter per event kind; full-text search (`/` to focus); light and dark themes. |

### Run outcomes
Every run ends with one status: `done` (the `until` kind was written), `quiet` (nothing left to wake), `budget` (dollar or step limit reached), `loop` (repeat detected) or `error` (for example, network failure after retries).

### Use cases supported today
From [usecase.md](usecase.md), these work with v0:
- **Research report with sources** (#1)
- **Bulk triage with a cost ceiling** (#4). The tool-result cache that makes this cheaper arrives in v1.
- **Document extraction pipeline** (#8)
- **Learning how agents behave** (#10)
- **Partly:** debugging a bad run (#2), model or prompt upgrade checks (#3) and air-gapped use with local models (#7). Their full versions need fork, diff, `slaterun test` or the sandbox.

## 3. Design decisions worth knowing
- **One binary, no services, no Docker.** Rust was chosen for single-binary distribution, the official MCP SDK (`rmcp`) and sandboxing crates. Elixir was the runner-up.
- **Two rules keep future features additive:** only `effects.rs` decides whether an outside action happens, and only `log.rs` writes state. Replay goes through the same code path as a live run, which is why replay doubles as the test harness.
- **Live model calls are never answered from a local cache.** An identical request in a live run usually means the agent is stuck, so loop detection counts it instead.
- **The viewer is one embedded HTML file with hand-written CSS.** There is no frontend build chain. [ui-mockup.html](ui-mockup.html) is the design reference and is kept in step with the live page.
- **Viewer safety:** it binds to `127.0.0.1` only and renders all model output as plain text, never as HTML, because model output is untrusted.
- **Licensing:** Apache-2.0. No GPL or LGPL dependencies. "Slaterun" is used as an unregistered trademark (™).

## 4. Current status

### Timeline
| Date | Milestone |
|---|---|
| 2026-10-12 | Product, design and architecture docs drafted |
| 2026-10-28 | Implementation plan committed; build started |
| 2026-10-29 | v0 shipped to `main`: all 14 planned tasks plus final-review fixes |
| 2026-10-30 | Trace viewer redesign (budget meters, filters, search, themes) |

### Code and tests
- **Size:** about 2,850 lines of Rust in one crate, a 618-line embedded HTML viewer and 230 lines of integration tests.
- **Tests:** 54 passing on 2026-11-01 (47 unit, 6 scheduler integration, 1 end-to-end CLI). All run offline against a scripted fake provider.
- **Risk areas pinned by named tests:**
  - replay stays identical after the recorded responses file is deleted;
  - malformed tool arguments from a model are rejected and the run continues;
  - non-English (CJK) input is still over-reserved by the budget;
  - model output containing HTML shows as text in the viewer;
  - a hanging script or function is killed at its timeout and the run continues.

### Roadmap
| Version | Main additions |
|---|---|
| **v1** | `interrupted` status and `slaterun resume`; `slaterun audit`; parallel scheduler; budgets that travel with the work (`warn` / `stop`); fork a run from event N and continue live; compaction by offloading; ping-pong and quiet-board detection; tool-result cache; storage dedup and compression; processors (hooks such as `redact_pii`) |
| **v2** | Breakpoints with edit-and-continue; run diff; `slaterun test` (turn a run into a CI test); trust labels; OS sandbox and network allowlist; budget `downgrade` to a cheaper model; OpenTelemetry export |
| **Later** | Harness participants such as Claude Code; a fresh wake on context pressure; training-data export, Lua and WASM extensions, terminal UI, sharing agents via OCI registries, Gemini and Bedrock, multi-node |

## 5. Release readiness

### Must do before a first public release
1. **Create the public repository and claim names.** There is no git remote. [product.md](product.md) recommends publishing an early `0.0.x` to hold the `slaterun` crate names, and claiming the GitHub organisation and a domain. Nothing in the repo shows these are done.
2. **Add CI.** Done: `.github/workflows/ci.yml` runs `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` on Linux and macOS, `cargo build --release --locked`, and `cargo deny check licenses advisories` (using `deny.toml` to enforce the no-GPL rule).
3. **Ship an example config.** Done 2026-11-07: `examples/verified-answer.yaml`, used by the README quick start and checked by `tests/cli.rs`. It still needs one live run against Anthropic (see item 4).
4. **Smoke-test live providers.** Automated tests use only the scripted fake provider. Run at least one real run each against OpenAI, Anthropic and Ollama before release.
5. **Decide the install path.** Today the only install is `cargo install --path .`, which needs Rust 1.89 or newer. Decide whether the first release ships prebuilt binaries or crates.io only.
6. **Trademark clearance.** [product.md](product.md) lists a formal clearance search (nearest name: "Slater", a Webflow tool) as a next step. No record that it has been done.

### Must appear in release notes (known v0 limits)
- **OS sandbox scope (Linux & macOS).** Child processes run under Seatbelt (`sandbox-exec`) on macOS and Landlock + seccomp on Linux (`fs: workspace-write, net: deny` by default), with scrubbed environments. Network control is binary (`deny | allow`); domain-level egress allowlisting lands in v2. Setting `sandbox: { fs: off }` disables filesystem confinement (and `slaterun check` warns when set).
- **File-tool scoping:** `read_file` and `write_file` reject absolute paths, `..`, and symlinks escaping the project directory (including symlinked parent dirs and dangling symlinks), and `write_file` is blocked under `sandbox.fs: read-only`.
- **The viewer has no authentication.** It is reachable only from the local machine. It loads fonts from Google Fonts; no run data is sent there, and it works offline with system fonts.
- **Unix only.** Linux and macOS; Windows through WSL2.
- **Storage grows quickly on long runs.** v0 stores each model request in full, so database size grows roughly with the square of conversation length. v1 adds dedup and compression.
- **One run at a time, sequential steps.** Parallel agents arrive in v1.
- **MCP over stdio only.** Streamable HTTP and the `todo` tool, listed in the original v0 scope in [product.md](product.md), were not built. [design.md](design.md) is the accurate contract.
- **Prices are user-supplied.** The budget guarantee holds only if the prices under `models:` are correct.

### Success measures vs evidence today
| Measure (from [product.md](product.md)) | Target | Evidence today |
|---|---|---|
| Install to first trace | Under 5 minutes, no account | Not measured. Blocked by the Rust toolchain requirement. |
| Replay fidelity | Same root hash, zero outbound calls | Covered by tests on every scheduler run. |
| Budget safety | No run exceeds its dollar budget | Covered by unit tests (pessimistic reservation, CJK input). Not tried against real bills. |
| Cost accuracy | Within 2% of the provider bill | Not measured. |
| Cache hit rate | 80%+ of input tokens from provider cache | Not measured. |
| Recorder overhead | Under 5% wall time, under 50 MB memory | Not measured. Benchmarks are planned for v1. |
| v0 exit test | v0 use cases run end to end; single-agent baseline compared | Not evidenced in the repo. |

### Housekeeping
[implementation_plan.md](implementation_plan.md) said 53 tests and MSRV 1.85; fixed 2026-11-07, it now states MSRV 1.89 and the current test count (56). Market facts in [product.md](product.md) were checked on 2026-10-12 and will drift.

## 6. Product risks
- **Emergent flow is harder to predict than a drawn graph.** Mitigated by `slaterun check`, the viewer showing who woke whom, budgets and loop detection.
- **docker-agent could close the gap.** It already records, diffs and evaluates runs. The advantage depends on shipping the full combination.
- **Thin research base.** The board-plus-log approach rests on 2026 preprints. Measure tokens and success rate against a single-agent baseline early.
- **Spec churn.** MCP and OpenTelemetry's GenAI conventions are still changing. Versions are pinned and adapters kept thin.
- **Extensions run arbitrary code** until the v2 sandbox. Docs must say so plainly.
