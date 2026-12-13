# Slaterun v0.1.0 Release Notes

Slaterun is an open-source agent runtime in one Rust binary with a built-in flight recorder. Agents coordinate on a shared, typed board rather than rigid chains or graphs, and every step is recorded in a tamper-evident BLAKE3 hash-chained SQLite log.

## Highlights

- **Shared-Board Orchestration & Static Checks:** Declare typed board kinds, model agents (`model:`), deterministic script participants (`run:`), and custom tool `functions` in one YAML file. `slaterun check` prints the static trigger table and warns about cycles, unwritten kinds, tool name collisions, disabled sandboxes, and unverified model-written `run.until` finishes.
- **Exact Offline Replay, Resume & Fork:**
  - `slaterun replay <run-id>` reproduces any recorded run with zero network calls and verifies the root BLAKE3 event hash matches.
  - `slaterun resume <run-id> <file>` continues an `interrupted` (`Ctrl-C`), `budget`-stopped, or crashed run from its recorded effects before switching live.
  - `slaterun fork <run-id> --at <seq> <file>` branches from any event `#seq` (`0..=last_seq`) and continues live with edited prompts, models, or budgets.
- **CI Regression Testing & Run Diffs:**
  - `slaterun diff <old> <new> [--json]` compares two runs across shared hash prefixes, board writes, tool/script calls, tokens, USD cost, and wall-clock duration.
  - `slaterun test add <run-id>` freezes a run into a self-contained JSON fixture; `slaterun test` replays and audits every fixture offline in CI (`--tools-recorded <file>` runs upgraded prompts/models live while serving recorded tool/MCP results with zero external side effects).
  - `slaterun audit <run-id>` flags repeated work, unresolved failures, and unverified finishes (exit code `1` for CI).
- **OS Sandbox & Secret Hygiene (Enabled by Default):**
  - Default `sandbox: { fs: workspace-write, net: deny }` across `shell`, `functions`, `run:` scripts, and stdio MCP servers (with per-agent overrides).
  - Scrubs inherited environment variables (`env_clear()` + safe baseline + `sandbox.env` allowlist) so provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …) never leak into child processes.
  - Enforces filesystem and network boundaries via **Seatbelt (`sandbox-exec`)** on macOS and **Landlock (`ABI v1+`) + seccomp-bpf** on Linux, plus symlink-safe `read_file` / `write_file` scoping.
- **Cost & Context Controls:**
  - Pessimistic pre-call USD budget reservation (`run.budget.usd` / `run.budget.steps`) and per-agent exact-repeat loop detection (`loop_threshold`).
  - Block-aligned context offloading (`view: { max, pin }` + deterministic `read_entry` tool) preserving prompt-cache prefixes without lossy LLM summaries.
- **Embedded Live Trace Viewer (`slaterun ui`):**
  - Zero-build single-page viewer on `http://127.0.0.1:7878` with live SSE streaming, budget meters, Audit card, side-by-side Run Diff selector, kind filters, `/` search, and light/dark themes.

## Installation

### Prebuilt Binary (macOS & Linux, x86_64 & arm64)
```sh
curl -fsSL https://raw.githubusercontent.com/ragubaran/Slaterun/main/scripts/install.sh | sh
```

### From Source (Rust 1.89+)
```sh
cargo install --path .
```

## Known Limitations & Operational Notes

- **Binary network policy (`net: deny | allow`):** Outbound network access in the OS sandbox is currently all-or-nothing per agent (`deny` by default). Per-domain allowlisting via a loopback egress proxy is planned for v2.
- **Platform support:** Linux (kernel 5.13+ for Landlock) and macOS; Windows via WSL2.
- **Crash-window side effects on `resume`:** If the process is killed (`SIGKILL` / power loss) *after* an external tool executes a side effect but *before* SQLite commits the event, `slaterun resume` will execute that unrecorded step again.
- **Sequential steps & storage growth:** Steps execute sequentially within a run (parallel wakes arrive in v1), and full model request bodies are stored per turn until v1 message deduplication and `zstd` compression land.
- **User-supplied model prices:** The pessimistic `budget.usd` guarantee holds only when prices configured under `models:` match your provider's billing rates.
- **Local UI authentication:** `slaterun ui` binds strictly to `127.0.0.1` with no authentication and loads Inter / JetBrains Mono from Google Fonts (no run data is sent externally; offline rendering falls back to system fonts).
- **MCP transport:** Stdio MCP servers are supported today; Streamable HTTP MCP transport is planned for a future release.

## License & Trademark

Licensed under **Apache-2.0** (enforced via `cargo-deny` with zero GPL/LGPL/AGPL dependencies).
**Slaterun™** is an unregistered trademark of the Slaterun project owner; the Apache-2.0 license covers the source code, not the Slaterun name or logo. Before commercial redistribution under the Slaterun name, perform an independent trademark clearance check in your jurisdiction (note existing unrelated Webflow scripting product "Slater").
