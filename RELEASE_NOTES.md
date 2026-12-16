# slaterun v0.1.0-alpha.1 Release Notes

_Status: alpha, planned and not yet released. Nothing is tagged or published. Config keys, CLI flags and the SQLite schema may change before a stable 0.1.0. The install commands below work once `v0.1.0-alpha.1` is tagged and the Release workflow has uploaded the binaries._

slaterun is an open-source agent runtime in one Rust binary with a built-in flight recorder. Agents coordinate on a shared, typed board rather than rigid chains or graphs, and every step is recorded in a tamper-evident BLAKE3 hash-chained SQLite log.

## Highlights

- **Shared-Board Orchestration & Static Checks:** Declare typed board kinds, model agents (`model:`), deterministic script participants (`run:`), and custom tool `functions` in one YAML file. `slaterun check` prints the static trigger table and warns about cycles, unwritten kinds, tool name collisions, disabled sandboxes, and unverified model-written `run.until` finishes.
- **Verified Completion Pattern:** [`examples/verified-answer.yaml`](examples/verified-answer.yaml) has model agents research and draft an answer while a script participant ([`examples/checks/verify.py`](examples/checks/verify.py)) decides when the run is done, so the model never grades its own work.
- **Exact Offline Replay, Resume & Fork:**
  - `slaterun replay <run-id>` reproduces any recorded run with zero network calls and verifies the root BLAKE3 event hash matches.
  - `slaterun resume <run-id> <file>` continues an `interrupted`, `budget`-stopped, `error`, or crashed run from its recorded effects before switching live. `Ctrl-C` ends a run cleanly as `interrupted`; the budget covers the whole task across resumes.
  - `slaterun fork <run-id> --at <seq> <file>` branches from any event `#seq` (`0..=last_seq`) and continues live with edited prompts, models, or budgets.
- **CI Regression Testing & Run Diffs:**
  - `slaterun diff <old> <new> [--json]` compares two runs across shared hash prefixes, board writes, tool/script calls, tokens, USD cost, and wall-clock duration.
  - `slaterun test add <run-id>` freezes a run into a self-contained JSON fixture; `slaterun test` replays and audits every fixture offline in CI (`--tools-recorded <file>` runs upgraded prompts/models live while serving recorded tool/MCP results with zero external side effects).
  - `slaterun audit <run-id>` flags repeated work, unresolved failures, and unverified finishes (exit code `1` for CI).
  - `slaterun verify <run-id>` recomputes a run's hash chain and compares its head with a copy recorded outside the log when the run ended (exit code `1` if either differs).
- **OS Sandbox & Secret Hygiene (Enabled by Default):**
  - Default `sandbox: { fs: workspace-write, net: deny }` across `shell`, `functions`, `run:` scripts, and stdio MCP servers (with per-agent overrides).
  - Scrubs inherited environment variables (`env_clear()` + safe baseline + `sandbox.env` allowlist) so provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …) never leak into child processes.
  - Enforces filesystem and network boundaries via **Seatbelt (`sandbox-exec`)** on macOS and **Landlock (`ABI v1+`) + seccomp-bpf** on Linux, plus symlink-safe `read_file` / `write_file` scoping (`write_file` opens each path component with no-follow, so a link swapped in mid-call cannot redirect it). The Linux filter also refuses `io_uring_setup` and other-ABI syscalls, which would otherwise bypass `net: deny`.
- **Cost & Context Controls:**
  - Pessimistic pre-call USD budget reservation (`run.budget.usd` / `run.budget.steps`) and per-agent exact-repeat loop detection (`loop_threshold`).
  - Block-aligned context offloading (`view: { max, pin }` + deterministic `read_entry` tool) preserving prompt-cache prefixes without lossy LLM summaries.
- **Tested & Benchmarked:** CI runs `clippy -D warnings`, the test suite on Linux and macOS, a release build, and `cargo deny` on every pull request. `tests/benchmarks_and_live.rs` measures recorder overhead, cost accuracy, prompt-cache prefix stability and a board-vs-single-agent token baseline against a fake provider.
- **Embedded Live Trace Viewer (`slaterun ui`):**
  - Zero-build single-page viewer on `http://127.0.0.1:7878` with live SSE streaming, budget meters, Audit card, side-by-side Run Diff selector, kind filters, `/` search, and light/dark themes.

## Installation

### Prebuilt Binary (macOS & Linux, x86_64 & arm64)
```sh
curl -fsSL https://raw.githubusercontent.com/ragubaran/slaterun/main/scripts/install.sh | sh
```

The script downloads the tarball for your platform from the latest GitHub Release and checks it against the release's `SHA256SUMS` before installing to `~/.local/bin`. Override with `SLATERUN_VERSION=v0.1.0-alpha.1` and `SLATERUN_INSTALL_DIR=<dir>`. Tarballs (`slaterun-<tag>-<target>.tar.gz`, targets `x86_64`/`aarch64` for `unknown-linux-gnu` and `apple-darwin`) and `SHA256SUMS` can also be downloaded and verified by hand from the Releases page.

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
- **Run log on Linux:** Landlock cannot deny a single file inside a writable directory, so a `shell` tool could modify a run log kept in the project or `/tmp`. The default log now lives under `~/.local/state/slaterun/`, and `run`, `resume` and `fork` refuse to start an agent with a `shell` tool when the log is somewhere its sandbox can write (`--allow-exposed-log` overrides). macOS denies it, and `write_file` refuses it on both.
- **Sandbox reads are unrestricted:** the OS sandbox confines writes and network, not reads. Keep `net: deny` for agents that run model-chosen commands.
- **`audit` is a heuristic:** a failed tool call counts as resolved by any later successful call of the same tool by the same agent, whatever its arguments.
- **MCP transport:** Stdio MCP servers are supported today; Streamable HTTP MCP transport is planned for a future release.
- **`resume` and `fork` need the config file:** relative paths for scripts and functions resolve against its directory, which the stored config does not record. An edit that changes a request (an instruction or a model) before the switch point ends the run with `replay diverged`; editing a run in place is planned for v2.
- **Live providers are not in CI:** automated tests use a fake provider. Set `SLATERUN_LIVE_MODEL` to run the opt-in live smoke test against a real provider.

## Not in This Release

Planned for later versions: parallel wakes, escrow budgets, breakpoints with edit-and-continue, trust labels, the domain-level egress proxy, OpenTelemetry export, a fresh agent wake on context pressure, and harness participants such as Claude Code.

## License & Trademark

Licensed under the **MIT License** (see `LICENSE`). `cargo-deny` enforces permissive dependency licenses, with zero GPL/LGPL/AGPL dependencies.
**slaterun™** is an unregistered trademark of the slaterun project owner; the MIT license covers the source code, not the slaterun name or logo. Before commercial redistribution under the slaterun name, perform an independent trademark clearance check in your jurisdiction (note existing unrelated Webflow scripting product "Slater").
