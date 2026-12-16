# slaterun: Product

_Status: updated 2026-12-15. v0 shipped 2026-10-29; resume, audit, fork, run diff, `slaterun test`, compaction by offloading and the OS sandbox shipped after it (see [Status and roadmap](#status-and-roadmap)). Market facts were checked 2026-10-12; star counts and prices drift. Research preprints cited here were checked at abstract level only._

## One line
An open-source agent runtime in one binary where the log is the program. Agents coordinate on a shared board instead of chains or graphs. Every board write is a hashed event, so watching, pausing, replaying, forking, budgeting, diffing and testing a run all work on one structure. You can extend it with functions, scripts and processors in any language. No SDK, no SaaS, no Docker.

## Problem
Agent frameworks are good at running agents and bad at explaining them. Monitoring is bolted on afterwards:
- **Heavy or closed stacks.** LangSmith self-host is Enterprise-only (Kubernetes, ClickHouse, Postgres, Redis, 16 vCPU / 64 GB minimum). Langfuse needs six services. Opik, Laminar and Helicone all need ClickHouse.
- **Vendor risk.** In 2026 Langfuse (bought by ClickHouse), Helicone (Mintlify) and Traceloop (ServiceNow) were acquired, Flowise was archived, and AgentOps stalled.
- **Watching is not stopping.** Observers log a runaway loop; they cannot stop it. `max_tokens` caps one call, not a run. Reported cases of looping agent pairs burning thousands of dollars all had logging.
- **Runs can't be reproduced.** Replay in most tools re-calls the model, so it diverges. Step debugging exists in one mainstream tool (Laminar), and it needs an SDK and ClickHouse.
- **Multi-agent root cause is invisible.** A wrong answer often starts three hand-offs up the chain, and OTel GenAI conventions (still at "Development" stability) define no hand-off span.
- **Traces don't become tests.** Most tools stop at "add trace to dataset".
- **Chains and graphs are rigid.** Every framework makes you draw the flow (LangGraph, CrewAI Flows, MS Agent Framework, Mastra workflows). Research in 2025-26 shows agents that pick their own work from a shared board beat fixed master/worker flows, and use fewer tokens doing it.

## Who it is for
1. **Developers building agents** who want to see and fix what the agent did, locally, today.
2. **Teams shipping agents to CI and production** who need cost caps, audit trails and regression tests without buying a platform.
3. **Privacy-bound users** (regulated, air-gapped, on-prem) for whom "send traces to a SaaS" is a non-starter.


## Core idea: the log is the agent
Two decisions, one structure.

1. **Orchestration is a blackboard, not a chain or a graph.** Agents never call each other. They watch a shared board, wake when an entry matches their trigger, and post typed entries back. Nobody draws the flow; it follows from what is on the board.
2. **The board is a projection of an append-only, content-addressed event log.** Every board write, LLM call, tool call, MCP message, approval and budget decision is an event. Its ID is the BLAKE3 hash of its payload plus its parent IDs.

Orchestration state and trace are the same data, so monitoring needs no separate system:

| Feature | Operation on the log |
|---|---|
| Live UI | read it |
| Replay | re-fold it, serving LLM and tool results from the recorded effects |
| Fork from event N | branch at N, continue live with a change |
| Breakpoint | predicate checked before each append |
| Budget | escrow check before each append |
| Loop / stuck detection | pattern on the tail: repeats, ping-pong, no new entries |
| Run diff | align two logs by event hash; shared prefix is free |
| Trace to test | freeze a log plus assertions |
| Audit | the hash chain is the log itself |
| Lineage | parent edges say which entry fed which claim |

Prior art: in 2026, research prototypes reached the same conclusion: ActiveGraph ("The Log is the Agent", arXiv 2605.21997), ESAA (2602.23193) and Agent Flight Recorder (2609.01931). No shipping framework does it. The mainstream ones are chains or graphs with tracing attached.

## Orchestration: the board
```yaml
board:
  question: { text: string }
  finding:  { claim: string, source: string }
  answer:   { text: string }

agents:
  researcher:
    model: anthropic/claude-sonnet
    on: question                 # wakes for each new question entry
    reads: [question, finding]
    writes: [finding]
    toolsets: [{ type: mcp, command: npx, args: [some-search-server] }]
  critic:
    model: openai/gpt-4o-mini
    on: finding
    reads: [finding]
    writes: [question]           # a doubt becomes a new question
  writer:
    model: openai/gpt-4o-mini
    on: { kind: finding, min: 3 }
    reads: [question, finding]
    writes: [answer]

run:
  post: { question: { text: "Which OSS agent runtimes ship a local trace UI?" } }
  until: answer
  budget: { usd: 2.00, steps: 60, on_breach: stop }
```

How a run works:
1. `run.post` writes the first entry.
2. The scheduler finds agents whose `on` trigger matches a new entry and whose budget allows a step. The scheduler is plain code, not an LLM, so it is cheap and replays identically. Order is priority, then agent name.
3. An agent sees only the kinds in `reads`, not the whole board. This keeps prompts small as the board grows. Projections are append-only; past a size limit, older entries collapse into a one-line index, and the agent can still fetch any of them with a tool call (see Caching).
4. Output must validate against a kind in `writes`. Invalid output is rejected and recorded as an event.
5. The run ends when an `until` entry appears, the budget runs out, or the board goes quiet (no trigger matches).

Delegation, fan-out, review loops and debate are all patterns, not features. An agent writes an entry that another agent's trigger matches. There are no edges to draw. Typed entry kinds replace hand-off contracts: what crosses between agents is schema-checked and recorded.

`slaterun check` builds the static trigger table (which kind wakes which agent, which agent writes which kind). It warns about cycles, such as critic and researcher above waking each other, and about kinds nobody writes, before any money is spent.

Alternatives considered:
- **Actors with supervision trees:** borrowed as policy (restart, escalate, kill), not as the model. Mailbox order would need logging anyway.
- **Contract-net market** (agents bid a cost on a task entry; the budget is escrow): planned as an optional scheduler later. Deferred because LLM cost estimates are poorly calibrated and each auction costs extra calls.
- **Tuple space:** a blackboard with weaker semantics.
- **Stigmergy:** too emergent to budget.
- **HTN planning:** tree-shaped, too close to a graph.
- **Code-as-orchestration (recursive LMs):** breakpoints inside generated code are hard.

## Extensions: functions, scripts and processors
Users extend the runtime with their own code at three points. All three share one contract (JSON over stdin/stdout, in any language), one sandbox, and one rule: every call and every edit is an event in the log.

| Extension | Who calls it | Use it for |
|---|---|---|
| **Function** | the model, as a tool | custom tools without writing an MCP server |
| **Script** | the board, when its trigger matches | deterministic steps: validate, format, run tests, call an internal API |
| **Processor** | the runtime, at a boundary | redact, filter, trim, enforce rules on every request or result |

Deterministic work done as code is cheaper, faster and exact.

**Functions are tools backed by a script.** The model sees a normal tool definition built from `input`:

```yaml
functions:
  lookup_customer:
    description: Find a customer by email.
    input: { email: string }
    run: [./bin/lookup_customer]   # args JSON on stdin, result JSON on stdout
    read_only: true                # allows the tool result cache

agents:
  support:
    model: anthropic/claude-sonnet
    on: ticket
    functions: [lookup_customer]
```

Functions follow the same approval, trust-label and caching rules as MCP tools. A function marked `sensitive` is gated like any sensitive tool.

**Scripts are board participants without a model.** They use the same `on` / `reads` / `writes` as agents, with `run` instead of `model`:

```yaml
agents:
  extractor:
    model: ollama/qwen3
    on: document
    reads: [document]
    writes: [record]
  validator:                       # a script, not an LLM
    run: [python3, checks/validate.py]
    on: record
    reads: [record]
    writes: [issue, approved]
    timeout: 10s

processors:
  - at: before_llm                 # every model request
    run: builtin:redact_pii
  - at: after_tool
    agents: [triager]
    run: [./scripts/strip_html.sh]
```

- **Contract:** matching entries arrive as JSON on stdin, and the script prints new entries as JSON lines on stdout. Any language works. Output is schema-checked like an agent's.
- **Sandbox:** scripts run under the same OS sandbox and approval rules as the shell tool.

**Processors are hooks at five boundaries:** `before_llm`, `after_llm`, `before_tool`, `after_tool` and `before_write`.
- **What they can do:** modify the payload, reject it, or add labels.
- **Typical jobs:** redact PII before a prompt leaves the machine, strip HTML from tool results, trim context, enforce business rules before a board write.
- **Built-ins:** Rust built-ins (`redact_pii`, `json_validate`, `truncate`) cover the common cases. Anything else uses the same stdin/stdout contract.

**How they fit the log:**
- **Events:** script output and processor changes are events, stored with the before and after. The UI can show "redact_pii removed 3 emails", and lineage includes the processor.
- **Replay** serves recorded output instead of re-running scripts. `--rerun-scripts` on a fork runs them again, which tests a changed script against old runs.
- **Budgets:** scripts cost $0 in model fees but count toward step and wall-time budgets. Loop detection applies to them too.
- **Trust:** output inherits its inputs' labels. A processor may add labels but never remove one. Clearing `untrusted` needs human approval.
- **Shared packages:** a script that arrives in a shared agent package (git or OCI) runs only after approval, and is pinned by hash.
- **Caching:** read-only scripts can opt into the tool result cache, keyed by a hash of the script bytes plus its input.

**Runtimes, cheapest first:**
1. External command with stdin/stdout JSON (v0 for functions and scripts, v1 for processors).
2. Embedded Lua via `mlua`, for small in-process processors and predicates (later).
3. WASM via `wasmtime` (Apache-2.0), for portable sandboxed plugins in any language (later; it adds binary size).

Prior art: Mastra input/output processors and LangChain 1.0 agent middleware. Both run in-process, in their own language. Here every edit becomes an event in the log.

## Trace structure
- **Event:** `{kind, payload, parents[], agent, cost, labels}`. ID = BLAKE3(canonical payload ‖ parent IDs). Reported cost is about 48 µs and 512 B per event.
- **Storage:** one SQLite table, plus blobs deduplicated by hash.
- **Effect log:** every nondeterministic input (LLM response, tool or MCP result, clock, random) is recorded and keyed by a hash of the request. Replay serves from it and makes zero outbound calls. Tools with side effects are never re-run during replay. They only run again after a fork goes live, and the UI says so.
- **Ordering:** one process and one writer give a total order for free, and parent edges are the happens-before relation. No vector clocks. Hybrid logical clocks are needed only if the runtime goes multi-node.
- **Lineage:** parent edges are W3C PROV-shaped, so "where did this claim come from?" is a graph walk.
- **Trust labels:** entries derived from untrusted sources (web pages, files, MCP output) carry `untrusted`, and the label propagates along parents. A tool marked `sensitive` refuses arguments built from untrusted entries unless a human approves. This is a lighter version of CaMeL and FIDES. It costs some task success (CaMeL completes 77% of AgentDojo tasks vs 84% undefended), so it is opt-in per tool.
- **Diff:** Myers alignment over event-hash sequences, skipping the shared prefix. The board is flat, so no tree edit distance is needed.
- **Loop detection:**
  - v1: count hash(tool, canonical args, result), and detect ping-pong between two agents and quiet rounds. Thresholds are per agent, because OpenHands' fixed thresholds misfire on deliberate polling.
  - Exact matching alone catches only literal repeats (IBM reports F1 0.08 structural-only vs 0.72 with an embedding check added). The semantic check comes later.
- **Critical path:** a reverse walk of the DAG, computed twice: once for latency and once for dollars.
- **Skipped:** vector clocks (single process) and tail sampling (local keeps everything; sampling applies only to OTel export).

## Caching

Repeated requests are handled at four layers. Each needs its own rule, because a repeat means something different in a replay than in a live run.

| Layer | Applies to | Key | Benefit |
|---|---|---|---|
| Effect log | replay, the replayed part of a fork, `slaterun test` | BLAKE3 of the canonical request | zero calls, zero cost, offline |
| Provider prompt cache | every live LLM call | provider-side prefix match | lower input cost and latency |
| Tool result cache | read-only, idempotent tools within one run | hash(tool, canonical args) | fewer external calls |
| Single-flight | identical tool calls already in flight | same | one call, several consumers |

**Live LLM requests are never answered from a local cache by default.** In a live run, an identical request usually means the agent is stuck. Serving the stored answer would produce the same output again and lock in the loop, so the loop detector counts the repeat instead. An agent can opt in with `cache: exact` for steps where reuse is safe, such as extraction or classification. It is opt-in because current Claude models reject non-default sampling settings, so there is no reliable "deterministic" mode. Semantic (near-match) caching is out: a near miss returns a wrong answer and breaks lineage.

**Prompt layout for provider caches.** Order: tool definitions, then system prompt, then board-kind schemas, then board entries in append order, then the triggering entry.
- Never reorder or rewrite earlier entries. No timestamps or run IDs in the system prompt.
- Projections are append-only. When one passes its size limit, the oldest entries collapse, in whole blocks, into a one-line index (compaction). Pinned kinds never collapse, and a `read_entry` tool returns any collapsed entry in full. The cached prefix then breaks once per block, instead of on every step as a sliding "latest N" window would cause.
- Compaction offloads; it does not summarize. A summary written by a model costs an extra call, differs on every run, and drops details a later step may need.
- Anthropic: one explicit `cache_control` breakpoint at the end of the static part, plus automatic caching for the growing tail. Use the 5-minute TTL by default, since agent steps usually start well under 5 minutes apart. Use 1-hour only for agents that wake rarely.
- OpenAI and Fireworks cache automatically. Send `prompt_cache_key` = agent name, so related requests reach the same replica. It contains no run ID, which keeps replays byte-identical and lets runs share caches.

**Traps specific to the board design:**
- **Parallel wakes.** A cache entry becomes readable only after the first response starts streaming. Several wakes of the same agent started together all pay full price. The scheduler holds back the extra wakes until the first one's first token arrives.
- **Model switch.** Caches are per model, so a budget `downgrade` starts cold. The budget accounts for that.
- **Effort and thinking settings** are part of the prompt, so changing them invalidates the cache. Keep them fixed per agent.
- **Minimum prefix.** Below the model's minimum (512–4096 tokens on Claude, 1024 on OpenAI) nothing is cached. Short agents gain nothing from caching, which is fine.

**Tool cache rules.** A tool is cached only if it is read-only and idempotent. The default comes from the MCP `readOnlyHint` and `idempotentHint` annotations, which YAML can override, because annotations come from the server and are only hints. The cache is scoped to one run and has a TTL. Tools with side effects are never cached. Cache hits are recorded as events, so replay and lineage still see them.

**Budget accounting.** Before a call, reserve the uncached price plus `max_tokens`. After it, settle at the real price, with cache reads and writes priced separately. Because the reservation is pessimistic, caching can only make a run cheaper than planned, never push it over budget.

**Storage.** Agents resend their whole growing context on every step. The log stores each message once by hash, and a request is a list of message hashes. Log size therefore grows linearly with the run, not quadratically.

**Expected benefit.** Illustrative example: Anthropic prices, 5-minute TTL, a 20-step agent with a 10k-token static prefix that adds 2k tokens per step.
- Without the cache: 620k input tokens at full price.
- With the cache: about 50k tokens written at 1.25× and 570k read at 0.1×, roughly 120k at full-price equivalent. That is about 80% less input cost, or about 85% on Claude Opus 5.5, whose cache reads are 0.05×.
- Latency: OpenAI cites up to 80% lower latency for prompts over 10k tokens (an older cookbook figure).
- Replay, the replayed part of a fork, and tests: 100% of model cost removed.

**Provider reference** (checked 2026-10-12):
- **Anthropic:** writes cost 1.25× (5 min) or 2× (1 h). Reads cost 0.1× base input (0.05× on Opus 5.5, 0.025× on Fable 5.1). Minimum prefix is 512–4096 tokens depending on the model. Up to 4 breakpoints. Caches are isolated per workspace.
- **OpenAI:** automatic from 1024 tokens, in 128-token steps. `prompt_cache_key` for routing, and `prompt_cache_retention: "24h"` for extended retention. The discount varies by model and was not confirmed on an official page in this check.
- **Fireworks:** automatic, about 50% off cached input by default (varies by model). `prompt_cache_key` or `x-session-affinity` for routing.

## Differentiators
Each one was checked against the frameworks and tools under Landscape.

1. **Blackboard orchestration on an event log.** No chains, no graphs, no shipping competitor.
2. **Embedded trace UI, zero services.** `slaterun ui` serves a live viewer from the binary. Nearest rivals: Mastra Studio, ADK web and MAF DevUI, which all need a Node or Python runtime. docker-agent has no viewer.
3. **Counterfactual replay.** Replay exactly to event N, then continue live with a changed prompt, model, tool or tool result. Shipped as `slaterun fork <run> --at <seq> <file>` (and `slaterun resume` for the end of a run); editing a tool result mid-run is not built yet. docker-agent and Rig cassettes replay for tests only. LangGraph replay re-calls the model. Laminar is closest but needs an SDK and ClickHouse.
4. **Conditional breakpoints with edit-and-continue.** Break on agent, entry kind, tool, argument pattern, cost or step. Inspect or edit the pending event, then resume. Not built yet.
5. **Hierarchical budgets as escrow.** Dollars, tokens, wall time and steps. A run's budget funds the first entry, and an agent that picks up an entry draws from it. Entries it writes can carry a slice. Breach policy: `warn`, `downgrade` (cheaper model) or `stop`, checked before the call. Cached input tokens are priced separately, so the budget matches the bill. LangSmith Gateway blocks at org and key scope. Claude Agent SDK caps one query. Neither follows the work.
6. **Native loop and stuck detection**, plus a static cycle check before the run.
7. **Run diff** across all agents: per-event output, tokens, cost and latency. Shipped as `slaterun diff <old> <new> [--json]` and a viewer card.
8. **Trace to test in one command.** `slaterun test add <run>` freezes a run as a fixture with assertions. `slaterun test` replays it offline in CI. Shipped, including `--tools-recorded` for model-upgrade checks and a clean-audit assertion.
9. **Tamper-evident by construction.** The audit trail is the Merkle log, not a second store.
10. **Lineage and trust labels.** Answer "where did this claim come from?", and block tool calls tainted by prompt injection. Span-tree tools can't do either.
11. **Runs become training data.** Export recorded runs as SFT JSONL (OpenAI chat format with tool calls). A fork and its original, once judged by a user or a test, form a chosen/rejected pair for DPO. An optional export to Eval Protocol `EvaluationRow` JSONL (MIT) feeds open RL trainers such as TRL and Unsloth. Debugging a run and collecting data become the same act.
12. **Recorded extensions in any language.** Functions, scripts and processors use JSON over stdin/stdout. Every edit they make is an event with a before and after, it can be replayed or re-run on a fork, and it can never remove a trust label. Mastra processors and LangChain middleware run in-process, in one language, and are not replayable.

Everything exports as OTel GenAI spans (version pinned) for teams already on Langfuse, Phoenix or LangSmith. An agent waking maps to `invoke_agent`, a tool call to `execute_tool`, and a board write to a custom span whose parent is the entry that triggered it.

## LangSmith: what to match and what to beat
LangSmith is the reference product. As of 2026-10 it offers Observability, Evaluation, Studio, Deployment, Fleet (no-code builder), Polly / Insights / Engine (AI over traces) and an LLM Gateway with spend policies.

- **Match:** the loop from trace to dataset to experiment to comparison (our trace-to-test plus run diff, with a pairwise compare view). Spend enforcement that blocks before the call and is visible in the trace.
- **Beat:**
  - Local and open source. LangSmith is closed, and self-host is Enterprise-only with a license beacon.
  - No retention cliff. LangSmith keeps base traces 14 days.
  - No per-trace bill.
  - Deterministic replay and fork, plus rules that act on the run. LangSmith's analysis is an AI reading traces after the fact.
- **Later, optional:** "ask this trace" using a local model through the same provider layer.

## Fireworks AI: what to use
Fireworks is an inference and fine-tuning provider, not an agent or tracing product. Checked 2026-10-12.

**Adopt in v1**
- **Provider preset** over the existing OpenAI- and Anthropic-compatible paths, so no new client is needed.
  - Send `context_length_exceeded_behavior=error` so `max_tokens` is never silently cut.
  - Estimate tokens locally, because `count_tokens` returns 404 on the Anthropic path.
- **Cache-aware cost for every provider.**
  - Read `usage.prompt_tokens_details.cached_tokens` on the OpenAI path and `cache_read_input_tokens` on the Anthropic path. On the Anthropic path `input_tokens` excludes cached tokens.
  - The price table gets a cached-input price per model.
- **`prompt_cache_key`** set to the agent name, so repeated steps from one agent hit the same cache replica.
- **`response_format: json_schema`** built from each board kind's schema, on any OpenAI-compatible provider that supports it.
  - Rust still validates every board write. Fireworks treats `pattern` as best-effort, has no external `$ref`, and disables reasoning output in this mode.
- **Model IDs and prices in user-editable config.**
  - Fireworks removed serverless models in three waves in 2026 and raised prices on 2026-10-01.
  - A 404 from a removed model goes to the budget's fallback path, the same as `downgrade`.
- **Fireworks-only response fields** (`perf_metrics`, `raw_output`) are kept as opaque JSON on the event, with no typed dependency.

**Later**
- Training-data export (differentiator 11).
- Recording per-token logprobs and token IDs when a provider returns them, for RL users.
- BNF `grammar` constrained decoding, if JSON Schema proves too weak.

**Skip**
- **Eval Protocol as the `slaterun test` format.** It is Python/pytest and single-conversation, and its remote rollouts depend on Fireworks' hosted tracing. Export to it instead.
- **Batch API.** Replay already makes zero calls, and multi-turn agents don't fit 12–72 hour batches.
- **Managed RFT** (paused 2026-10-01) **and the Python Training API.** Out of scope.
- **FireRouter.** It chooses the model each turn opaquely, which breaks budget downgrade control and cost attribution.
- **Nexus spend caps.** Server-side and Fireworks-only; escrow budgets already cover this.

Lock-in stays low as long as requests use only the OpenAI and Anthropic shapes. Everything checked is MIT or Apache-2.0.

## No Docker
Docker Desktop is proprietary and paid for organisations with 250+ staff or $10M+ revenue. Docker Engine runs natively only on Linux. slaterun depends on neither; every replacement is OSI-licensed.

| Need | Instead of | Use | License |
|---|---|---|---|
| Shell/tool sandbox | Docker container | Linux: Landlock (`landlock` crate) + seccomp (`seccompiler`), bubblewrap if installed. macOS: Seatbelt profile via `sandbox-exec`, as Codex and Claude Code do. Windows: WSL2 in v1. Evaluate the `nono` crate before writing our own | MIT/Apache-2.0; bubblewrap LGPL, run as an external binary only |
| Network control | container network | Loopback egress proxy with an allowlist; every request becomes an event | ours |
| Local models | Docker Model Runner | Any OpenAI-compatible server via `base_url`; auto-detect Ollama (`:11434`) and llama.cpp `llama-server` (`:8080`). vLLM, LocalAI and mistral.rs also work | MIT / Apache-2.0 |
| Sharing agents | Docker Hub | v1: git URL pinned to a commit. Later: `oci://` push/pull via the `oci-client` crate to any OCI registry (zot, Harbor, GHCR). OCI is a Linux Foundation spec, not Docker | Apache-2.0 |

Project license: **MIT**, the simplest permissive license, compatible with every dependency (rmcp and the OCI specs are Apache-2.0, which MIT projects may use). It has no patent grant. Dependency rule: no GPL or LGPL crates linked into the binary (this rules out `birdcage`, GPL-3.0, and `anubis_mcp`, LGPL-3.0).

## Name and trademark
- **Name:** slaterun. A slate is a board you write on, and every run is recorded.
- **Identifiers:**
  - Binary and crate: `slaterun`
  - Database file: `~/.local/state/slaterun/<directory>-<hash>.db` by default, or `--db`
  - Environment variables: `SLATERUN_*`
  - Future workspace crates: `slaterun-log`, `slaterun-config`, `slaterun-llm`, `slaterun-tools`, `slaterun-mcp`, `slaterun-core`, `slaterun-ui`, `slaterun-cli`
- **Availability** (checked 2026-10-12):
  - `slaterun` and `slaterun-core` are unclaimed on crates.io.
  - No GitHub project uses the name; an unrelated `slaterunner-api` repo exists.
  - The web has no results for the exact word.
  - The nearest software name is "Slater", a Webflow JavaScript/CSS tool. A formal clearance search should check it.
- **Trademark: slaterun™.**
  - Use ™ now. Switch to ® only after a registration is granted.
  - MIT says nothing about trademarks, so it grants none. The README states that forks may use the code but not the name or logo.
- **Next steps** (a checklist, not legal advice):
  1. Run a formal clearance search.
  2. File in class 9 (downloadable software) and class 42 (software services) in each market you ship to.
  3. Claim the GitHub organisation and a domain.
  4. Publish the first real 0.0.x release early to hold the crates.io names.

## Language: Rust (Elixir considered)
| | Rust | Elixir | Go | Gleam | JVM |
|---|---|---|---|---|---|
| Single CLI binary | 5 | 2.5 | 5 | 2 | 2 |
| Concurrency / fault isolation | 3.5 | 5 | 3 | 4.5 | 3.5 |
| Real-time UI effort | 2.5 | 5 | 3 | 3 | 3 |
| LLM / MCP ecosystem | 4 | 3.5 | 4 | 1.5 | 4 |
| Contributor pool | 4 | 2.5 | 4.5 | 1.5 | 4 |
| Performance / memory | 5 | 3.5 | 4.5 | 3.5 | 3 |
| Pause / resume / kill fit | 4 | 5 | 3 | 4 | 3.5 |
| **Total** | **28** | **27** | **27** | **20** | **23** |

**Rust**, because the product is CLI-first, local-first and single-binary:
- The official MCP SDK `rmcp` is Tier 1.
- Sandboxing (Landlock, seccomp, Seatbelt) has Rust crates and reference code in Codex. Elixir would call a Rust helper for it anyway.
- Hierarchical kill maps onto tokio `CancellationToken::child_token()`.
- The workload is IO-bound, so cooperative scheduling is fine.
- The blackboard design also removes most of the BEAM advantage. Agents don't hold long-lived mailboxes or state; they are short steps the scheduler starts from log events. Pause, resume and kill become log operations, which work the same in any language.

**Elixir is the better fit for live supervision alone.** It has process-per-agent isolation, untrappable kill, `:sys.suspend` and LiveView for a near-free real-time UI. It loses on distribution: Burrito unpacks on first run, pins Zig, and needs per-target NIF builds. It also has no official MCP SDK, and the community one is LGPL. Revisit it if slaterun becomes a server-first, multi-tenant platform.

**Go** is viable but is docker-agent's home turf. **Gleam** is too young. The **JVM** makes single-binary distribution painful (GraalVM native-image). **Lua** (via `mlua`) or CEL is the upgrade path for trigger and breakpoint predicates if the v1 syntax (kind plus count) proves too weak.

The real extra cost of Rust is the UI. The plan is axum serving Server-Sent Events from the event table. The frontend starts as one HTML file embedded with `include_str!`, and moves to `rust-embed` only if it outgrows that.

## Landscape (checked 2026-10-12)
**Code-first frameworks.** All are chains or graphs.

| Project | Lang, stars | Monitoring built in | Unique | Gap we exploit |
|---|---|---|---|---|
| docker-agent | Go, 4.4k | OTel, `/cost`, SQLite sessions, `--record`/`--fake` cassettes, `sessions diff` (first divergence), `eval --baseline` | Agents as OCI artifacts | No viewer, no cost cap, `max_iterations` unlimited by default, Docker-centric |
| LangGraph + LangSmith | Py/JS, 43k | Checkpoint time travel, interrupts; tracing via LangSmith SaaS | Durable checkpointed graphs | Replay re-calls the LLM; closed observability |
| CrewAI | Py, 60k | Tracing in paid AMP | Role-based crews + Flows | One hung agent stalls the crew |
| OpenAI Agents SDK | Py/JS, 30k | Tracing on by default to OpenAI | Hand-offs, guardrails, voice | Traces go to OpenAI by default |
| MS Agent Framework | Py/.NET, 14k | OTel, DevUI, checkpoints | YAML agents + graphs on .NET | Migration churn, Azure pull |
| AutoGen Core (in MAF) | Py/.NET | OTel | Actor runtime with topics (pub/sub) | Control flow is implicit; no budgets |
| Agno (AgentOS) | Py, 43k | OTel, run history, audit trail in your DB | Multi-tenant RBAC runtime | UI loads from agno.com |
| Mastra | TS, 29k | Local Studio trace viewer, evals | Best local trace UI today | Needs Node + DB; `ee/` license |
| PydanticAI | Py, 21k | OTel, Logfire, evals, durable execution | Typed outputs | Pushes Logfire |
| Google ADK | Py+, 22k | `adk web` waterfall, `adk eval`, sessions to eval set | Trace-to-test | Gemini/GCP pull |
| Strands | Py/TS, 9k | OTel GenAI spans, evals | Token budgets, steering | AWS pull |
| Rig | Rust, 9k | GenAI semconv, effect-log cassettes | Serializable run state, WASM | No multi-agent; breaking changes |
| goose | Rust, 55k | OTLP via env | LF-governed end-user agent | An app, not a builder |
| Jido | Elixir | `:telemetry` | OTP-supervised agents | Small ecosystem, no binary |

**Visual builders**

| Project | Monitoring built in | Gap |
|---|---|---|
| Dify (158k) | Node-level run logs, dashboards, export to Langfuse and others | ~10-container stack |
| Langflow (156k) | Native traces in its DB | No cost tracking; security record |
| n8n (207k) | Per-node execution data, evaluations | Not OSI open source; CVSS-10 RCE in Jan 2026 |
| Sim (30k) | Span-per-block trace, cost in credits | 7-day retention by default |
| Coze Studio + Coze Loop (Go) | Separate trace, eval and prompt service | Tied to ByteDance's stack |
| Flowise | (archived Aug 2026) | |

**Observability tools**
- **Langfuse:** MIT core, six-service self-host.
- **Arize Phoenix:** lightest, single process on SQLite, but ELv2 (not OSI).
- **Laminar:** debugger with cached re-run, but needs an SDK wrapper and ClickHouse.
- **Opik:** heavy self-host.
- **AgentOps:** loop detection unfinished, stalling.
- **Helicone:** maintenance mode.
- **OpenLLMetry:** instrumentation only.

Together they prove the demand, and none of them runs inside the agent loop.

## Build approach
Two tracks share one foundation. Easy mode is the fastest working product. Hard mode is the full one. Every hard-mode feature is added onto the same event log, so nothing built in easy mode is thrown away.

Rules for both:
1. **Recorder and replay first, built against a fake provider.** The fake provider is the replay engine, so tests exist from day one.
2. **Provider payloads are opaque JSON at the boundary.** Record the exact bytes and parse only text, tool calls and usage. Provider APIs changed a lot in 2026, and this keeps those changes out of our types.
3. **The event table is the only state.** The UI, budgets and loop detection all read it, and no feature keeps its own state. This is what makes the hard-mode features additive.
4. **Deterministic first, parallel later.**
5. **One crate with modules** until compile time hurts, then split into a workspace.
6. **No frontend build chain** until the UI outgrows one file.

| Part | Easy mode | Hard mode |
|---|---|---|
| Providers | `reqwest` plus raw JSON passthrough | per-provider cache and usage quirks, fallback models |
| Board triggers | `on: kind`, count as a YAML field | Lua or CEL predicates, bidding scheduler |
| Scheduler | one agent at a time, fixed order | parallel, with recorded order and staggered wakes |
| Event log | BLAKE3 IDs, single parent | multiple parents, message dedup, zstd |
| Replay | exact replay, resume, fork (shipped) | edit-and-continue, breakpoints |
| Budget | one dollar cap per run, `stop` | escrow along the work, `warn` / `downgrade` / `stop` |
| Loop detection | exact repeats | ping-pong, quiet board, semantic check |
| UI | one HTML file, SSE, searchable run list, stat cards, syntax-highlighted event accordion, kind filters, light/dark toggle, audit card, run diff | critical path, breakpoint controls |
| Tools | approvals, OS sandbox (env scrubbing, Seatbelt, Landlock + seccomp) | egress proxy, trust labels |
| Extensions | functions and scripts via external command | processors, Lua, WASM |
| Caching | stable prompt order, `prompt_cache_key`, compaction by offloading | tool cache, single-flight |

## Scope
Status as of 2026-12-15. Items marked **shipped** are on `main`; the rest are planned.

**v0, easy mode: shipped 2026-10-29**
1. YAML agents and board kinds (`on: kind` or `on: {kind, min}`), sequential scheduler, `slaterun check`, `run`, `replay`, `runs`, `show`.
2. OpenAI-compatible and Anthropic providers via raw JSON passthrough. Works with Ollama, llama.cpp and Fireworks.
3. Built-in tools (`shell`, `read_file`, `write_file`, `think`) and an MCP client (stdio via `rmcp`; streamable HTTP is planned), with approvals (ask / auto / deny). A built-in `todo` tool was dropped: users declare a `task` kind, and the board already is the task file.
4. Event log (BLAKE3, single parent) and effect log in SQLite.
5. Exact replay.
6. `slaterun ui`: a single-file live viewer, including who woke whom, run status, spend/step meters against budget, and per-event-kind filtering.
7. A dollar cap per run with `stop`, and exact-repeat loop detection.
8. Functions and scripts via external command (stdin/stdout JSON).

Exit test: the v0 use cases run end to end, and a single-agent baseline comparison is measured (`tests/benchmarks_and_live.rs`).

**v1**
1. `interrupted` status on Ctrl-C and `slaterun resume`: continue a stopped or crashed run from its recorded effects. **Shipped** (F3).
2. `slaterun audit`: report repeated work, unresolved failures and unverified completion from a run's log. **Shipped** (F4).
3. Parallel scheduler with staggered wakes, on a dedicated log writer task.
4. Escrow budgets with `warn` / `stop`.
5. Fork from event N, generalizing resume to any event. **Shipped** (`slaterun fork`).
6. Ping-pong and quiet-board detection.
7. Provider presets with cache-aware pricing, `prompt_cache_key`, and `json_schema` output for board kinds.
8. Cache-friendly prompt layout with compaction by offloading (collapsed index plus `read_entry`, no summaries). **Shipped** (F2).
9. Tool result cache with single-flight.
10. Multi-parent events, message-level dedup and zstd.
11. Processors, with built-in `redact_pii` and `json_validate`.

**v2:** shipped so far: run diff, `slaterun test` with `--tools-recorded` (model-upgrade tests with tool results served from the log) and a clean-audit assertion, and the OS sandbox. Planned: breakpoints with edit-and-continue, trust labels, egress proxy, budget `downgrade`, OTel export, critical path.

**Release.** CI (clippy, tests on Linux and macOS, release build, `cargo deny`) runs on pull requests. A `v*` tag builds Linux and macOS tarballs for x86_64 and arm64 with `SHA256SUMS`, and `scripts/install.sh` installs them. Nothing is tagged or on crates.io yet; the alpha notes (v0.1.0-alpha.1) are in `RELEASE_NOTES.md`.

**Later:** harness participants such as Claude Code (F6, after a spike), a fresh wake on context pressure once a real run needs it (F5), Lua and WASM script runtimes, training-data export (SFT JSONL, DPO pairs from forks, Eval Protocol rows), logprob recording, contract-net bidding scheduler, semantic loop detection, Lua or CEL predicates, TUI, `oci://` sharing, RAG, Gemini and Bedrock, "ask this trace" with a local model, Windows-native sandbox, multi-node with hybrid logical clocks.

## Status and roadmap
Six features came from a 2026-11-06 review of [Agent Framework vs. Agent Harness](https://blog.dailydoseofds.com/p/agent-framework-vs-agent-harness) (Daily Dose of Data Science). The article's lessons are about long tasks: keep progress in separate, inspectable artifacts instead of one summary; let a deterministic outer workflow hold authority over an inner agent; and test agents by interrupting and resuming them. The board and log already follow the first lesson, so these features cover the rest.

| ID | Feature | What it does | Status |
|---|---|---|---|
| F1 | Verified completion | `examples/verified-answer.yaml` shows a script participant deciding "done". `slaterun check` warns when a model agent can write the `until` kind | Shipped 2026-11-07 |
| F2 | Compaction by offloading | `view: { max, pin }` collapses older entries into a one-line index; `read_entry {n}` fetches one. No summaries | Shipped |
| F3 | Interrupt and resume | Ctrl-C ends a run as `interrupted`. `slaterun resume` serves recorded effects, then goes live | Shipped 2026-11-09 |
| F4 | Audit | `slaterun audit <run>` reports repeated work, unresolved failures and unverified completion; exit 1 for CI | Shipped 2026-11-10 |
| F5 | Fresh wake on context pressure | A long wake saves a typed `progress` entry, then restarts with a fresh board view | Planned: when a real run hits the context window |
| F6 | Harness as a board participant | Claude Code, Codex or Deep Agents as the inner worker, with slaterun as the outer workflow | Planned: after a spike |

**Design decisions behind the shipped four**
- **F1.** The warning fires even when a script also writes the `until` kind, because the model could still skip the gate. It is a warning, not an error, since exploratory runs need no gate. The example's `reviser -> verify -> reviser` cycle is intended and bounded by `budget.steps`.
- **F2.** The view collapses in whole blocks of `max / 2`, so the cached prompt prefix breaks once per block, not on every step. Pinned kinds never collapse. `read_entry` is deterministic, is not an effect, only returns kinds in the agent's `reads`, and is offered only to agents with `view.max`. The board itself stays complete. Open question: count estimated tokens instead of entries.
- **F3.** Resume is fork at the last event. The config file is required; editing `budget` or `loop_threshold` is allowed, and an edit that changes a request diverges before the switch. The budget is rebuilt from replayed cost settlements. Lineage lives in `runs` columns (`resumed_from`, `fork_seq`), not events, so a resumed run still replays as identical.
- **F4.** A pure read over the log. Findings fall in three groups (repeated work, unresolved failures, completion), and a footer separates rule outcomes (script participants, approval denials) from agent problems (rejects, tool errors, `max_turns`, loops).

**Planned, with their designs**
- **F5.** Per agent: `context: { limit: 120000, save: progress }`, where `save` names a typed kind such as `progress: { done: array, todo: array, failing: array }` that the agent both reads and writes. Before each model call the runtime estimates tokens as request bytes / 2, the same rule the budget uses. The first time the estimate passes `limit`, it adds one user message asking for a `progress` entry, ends the step with `step.context_full {tokens, limit}`, and puts a new wake of the same agent at the front of the queue. The decision uses request bytes only, so replay stays identical, and each fresh wake counts against `budget.steps`. Build it after a real run needs it; until then `max_turns` bounds a wake.
- **F6.** A participant kind `harness: { kind: claude-code, args: [...] }`. The adapter renders the trigger and board view as the prompt and reads board entries back as JSON lines, the same protocol script participants use. The whole harness run is one `harness.run` effect, so board-level replay stays exact (steps inside are recorded, not individually replayable). The adapter reads the harness's cost reports and kills the process group before spend passes the run budget. The harness's own permission settings apply inside it; slaterun's approvals and sandbox do not reach in. The spike must answer how stable the stream format is, how cost is reported, and how to pass the prompt without shell quoting. Positioning: "Bring your harness. slaterun is the outer workflow and keeps the receipts."

**Deliberately not planned**
- A built-in `todo` tool. The board is the task file.
- A model judge for completion. A model checking a model brings back the problem F1 solves; the gate stays deterministic, though a model reviewer can sit in front of it.
- Narrative summaries of chats or of the board. F2 and F5 replace them.
- Idempotency keys for `resume`. A crash between an effect running and being recorded re-runs that effect; the release notes say so.

## Non-goals
- Chains and graph editors: no `next:` edges, no DAG files.
- A hosted SaaS or a multi-tenant control plane.
- A visual drag-and-drop builder. Flowise's shutdown is the cautionary tale.
- An eval-research platform. We ship regression tests from traces, not a metric zoo.
- Replacing Langfuse or LangSmith for teams that have them. We export to them.

## Success measures
- **Install to first trace:** one binary, one YAML file, under 5 minutes, no account.
- **Replay fidelity:** a replayed run reaches the same root hash with zero outbound calls.
- **Budget safety:** no run exceeds its dollar budget, given correct prices. Each call reserves the uncached price plus `max_tokens` before it starts.
- **Cost accuracy:** recorded cost is within 2% of the provider's bill, cached tokens included.
- **Cache hit rate:** in a steady agent loop on Anthropic, OpenAI or Fireworks, at least 80% of input tokens are served from the provider cache.
- **Overhead:** the recorder adds under 5% wall time and under 50 MB RSS to a typical run.
- **Adoption signal:** users write `slaterun test` fixtures from real runs and keep them in CI.

**Measured 2026-12-15** on the release binary (Linux VM, fake provider), so these show recorder and scheduler cost, not provider behavior:
- **Replay fidelity:** met. `replay` returns an identical head in the end-to-end test and in every scheduler test; `fork` at an early event with an unchanged config is identical to its source.
- **Overhead:** a one-agent, nine-event run takes 0.07 s wall and 9.7 MB peak RSS (target: under 50 MB). The under-5%-wall-time target has not been measured against a real run yet.
- **Cost accuracy:** the recorded total matches hand-computed prices within 0.1% on mock usage (target: 2% against the provider's bill, which has not been compared).
- **Cache hit rate:** 83% on simulated usage (target: at least 80% on a live provider, not yet measured).
- **Binary size:** 15.2 MB.

## Risks
- **Emergent flow is harder to predict than a drawn graph.** Mitigations: `slaterun check` shows the static trigger table and cycles; the UI shows who woke whom; budgets and quiet-board detection bound the damage.
- **docker-agent closes the gap.** It already records, diffs and evals. Our moat is the combination (board, UI, fork, breakpoints, escrow budgets, lineage, one binary), so it has to ship together.
- **Thin research base.** The blackboard and event-log results are fresh preprints. Build v1 small and measure tokens and success rate against a simple single-agent baseline.
- **Spec churn.** MCP and OTel GenAI both still change. Pin versions and keep adapters thin.
- **UI scope creep.** Keep the UI to a viewer plus breakpoint controls. No dashboard builder.
- **Extensions run arbitrary code.** Functions, scripts, MCP servers and shell commands run in the OS sandbox by default (`fs: workspace-write`, `net: deny`, scrubbed environment) and follow the same approval rules as tools. Network control is all-or-nothing until the egress proxy ships. Processors and shared packages (planned) will run only after explicit approval and be pinned by hash. A harness participant (F6) runs under its own permission settings, which slaterun's sandbox does not reach.
- **Resume can repeat an unrecorded side effect.** If the process dies after an effect ran but before SQLite recorded it, `slaterun resume` runs that step again. Idempotency keys would fix it and are not planned, so the docs say so plainly.
