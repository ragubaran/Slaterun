# Slaterun: Idea

A from-scratch, Rust-native agent runtime in one binary, where the log is the program. Full product write-up: [product.md](product.md).

## Concept
Agents don't form chains or graphs. They watch a shared **board**, wake when an entry matches their trigger, and post typed entries back. The board is a view over an append-only, hash-linked **event log**. Monitoring, replay, budgets and audit all come from that one log.

```yaml
board:
  question: { text: string }
  finding:  { claim: string, source: string }
  answer:   { text: string }

agents:
  researcher:
    model: anthropic/claude-sonnet
    on: question
    reads: [question, finding]
    writes: [finding]
    toolsets: [{ type: mcp, command: npx, args: [some-search-server] }]
  writer:
    model: ollama/qwen3
    on: { kind: finding, min: 3 }
    reads: [question, finding]
    writes: [answer]

run:
  post: { question: { text: "..." } }
  until: answer
  budget: { usd: 2.00, steps: 60, on_breach: stop }
```

```sh
slaterun check agent.yaml     # trigger table, cycle warnings
slaterun run agent.yaml
slaterun ui                   # live trace viewer
slaterun replay <run> --fork-at <event>
```

## Key Features
- **Blackboard orchestration:** no chains, no graphs. Delegation, fan-out and review loops are entry patterns.
- **Built-in flight recorder:** a BLAKE3 Merkle event log in SQLite, an embedded live UI, exact replay, fork from any event, breakpoints, run diff, trace-to-test.
- **Budgets that stop runs:** dollars, tokens, steps and time, held in escrow along the work and checked before each call.
- **Loop and stuck detection:** native, plus a static cycle check before the run.
- **Lineage and trust labels:** trace any claim to its sources, and gate sensitive tools on untrusted input.
- **Tools:** built-ins (shell, fs, think, todo) plus any MCP server (stdio or HTTP).
- **Extensions in any language** (JSON over stdin/stdout), every call and edit recorded:
  - **functions:** script-backed tools the model can call, no MCP server needed
  - **scripts:** non-LLM board participants
  - **processors:** hooks before and after model and tool calls (redact PII, strip HTML, enforce rules)
- **Provider agnostic:** OpenAI-compatible (OpenAI, Ollama, llama.cpp, vLLM), Anthropic; Gemini and Bedrock later.
- **No Docker:** OS-native sandbox (Landlock + seccomp, Seatbelt), git or OCI-registry sharing, Apache-2.0, no GPL/LGPL deps.

## Why Rust (not Elixir)
- Single static binary and fast startup. Elixir needs Burrito, which unpacks on first run and requires per-target NIF builds.
- The official MCP SDK (`rmcp`) is Tier 1. The Elixir MCP option is a community LGPL library.
- The sandbox crates (`landlock`, `seccompiler`) are Rust, and Codex is reference code.
- Blackboard agents are short steps started from log events, so pause, resume and kill are log operations. That removes most of BEAM's supervision advantage.
- Libraries:
  - `tokio`, `reqwest`, `rmcp`, `clap`
  - `rusqlite`, `blake3`
  - `axum` + `rust-embed` (UI)
  - a maintained `serde_yaml` fork, because `serde_yaml` itself is unmaintained

## Architecture (Cargo workspace)
| Crate | Role |
|---|---|
| `slaterun-config` | YAML schema, board kinds, trigger table, cycle check |
| `slaterun-llm` | Provider trait, streaming, tool calls |
| `slaterun-tools` | Built-in tools, OS sandbox |
| `slaterun-mcp` | MCP client |
| `slaterun-log` | Merkle event log, effect log, replay, fork, diff |
| `slaterun-core` | Board projection, scheduler, budgets, loop detection |
| `slaterun-ui` | Embedded web UI (SSE) |
| `slaterun-cli` | `slaterun` binary |

v0 starts as one crate with these as modules. It splits into the workspace when compile time hurts.

## Roadmap
Details and the easy/hard build tracks are in [product.md](product.md).
- **v0 (easy mode):** board, sequential scheduler, providers, tools, MCP, event log, exact replay, single-file UI, per-run dollar cap, functions and scripts.
- **v1:** parallel scheduler, escrow budgets, fork, caching, processors.
- **v2:** breakpoints, diff, `slaterun test`, trust labels, sandbox, OTel export.
- **Later:** training-data export, Lua and WASM extensions, bidding scheduler, TUI, `oci://` sharing, RAG.

## Feasibility
High for v1: the board, the scheduler and the log are small, well-understood pieces. The hardest parts:
- replay fidelity across streaming providers
- the UI, as the main extra cost of choosing Rust
- tuning the loop-detection thresholds

The main risks are that blackboard orchestration is backed mainly by recent research, and that the MCP and OTel GenAI specs keep changing.
