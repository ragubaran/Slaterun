# Slaterun: How It Differs From the Market

_Checked 2026-10-12. Full context in [product.md](product.md)._

## Market today
Almost every framework runs agents as a sequence or a graph. Monitoring is a separate product: a SaaS such as LangSmith, or a heavy self-host stack (Langfuse needs six services; Opik, Laminar and Helicone need ClickHouse). Those tools record what happened. They can't stop a run.

Slaterun puts monitoring inside the runtime. The data that drives the run is the same data that records it.

## Comparison
| Area | Market today (closest rival) | Slaterun |
|---|---|---|
| Orchestration | Sequences or graphs: LangGraph, CrewAI Flows, MS Agent Framework, Mastra. AutoGen uses message topics | A shared board where agents wake when a matching entry appears. Only research prototypes do this; no shipping product |
| Where monitoring lives | LangSmith (closed, self-host Enterprise-only), Langfuse, or Mastra Studio / ADK web (need Node or Python) | Inside the binary, on SQLite, via `slaterun ui`. No services |
| Replay | LangGraph re-calls the model, so replays drift. docker-agent and Rig replay for tests only. Laminar replays from cache but needs its SDK plus ClickHouse | Exact replay with zero model calls, plus fork from any event and continue live |
| Budgets | LangSmith Gateway caps per org or API key. Claude Agent SDK caps per query. Strands caps tokens | A dollar budget travels with the work and is checked before every call. On breach: warn, switch to a cheaper model, or stop |
| Loops | Mostly step-count caps. OpenHands has a stuck detector with fixed thresholds | Native detection with per-agent thresholds, plus a cycle check before the run starts |
| Run diff | docker-agent shows the first point of divergence. LangSmith compare is SaaS | Full per-event diff: output, tokens, cost, latency |
| Trace to test | ADK turns sessions into eval sets; docker-agent `--record`; LangSmith datasets | `slaterun test add <run>` turns a run into a test that replays offline in CI |
| Training data | LangSmith turns traces into datasets (SaaS). Fireworks Eval Protocol rollouts depend on its hosted tracing | Runs export as SFT JSONL; a fork and its original form a DPO pair; optional Eval Protocol rows. Local, works with any trainer |
| Extensions | Mastra processors and LangChain middleware run in-process, in one language, and are not replayable | Functions, scripts and processors in any language. Every edit is a replayable event and can't remove a trust label |
| Audit | Agno stores an audit trail in your database | Tamper-evident by design: the hash-linked event log is the audit trail |
| Lineage and prompt injection | No framework has it; research only (CaMeL, FIDES) | Trace each claim to its sources. Untrusted labels can block sensitive tool calls |
| Retention and cost | LangSmith keeps base traces 14 days and bills per trace. Sim keeps 7 days | Local, kept until you delete it, free |
| License | LangSmith closed, n8n not OSI, Phoenix ELv2, docker-agent built around Docker | Apache-2.0, no Docker, no GPL/LGPL dependencies |

## Frameworks, harnesses and Slaterun
A framework gives you parts to assemble (LangGraph, CrewAI, Mastra). A harness gives you a working agent to configure (Deep Agents, Claude Code): a packaged loop with file tools, context offloading and subagents. Slaterun is neither. It is the outer workflow that keeps the receipts:
- **Rules outside the model.** A script participant, not a model, can decide when a run is done. `slaterun check` warns when a model can end the run alone. See `examples/verified-answer.yaml`.
- **State outside the chat.** Progress lives on the board and in the hash-chained log, not in a conversation summary.
- **Resume and audit.** `slaterun resume` continues an interrupted run from its recorded effects. `slaterun audit` reports repeated work, unresolved failures and unverified finishes from the log.
- **Harnesses inside.** A harness can already run as a script participant. Recording its inner steps and capping its spend is planned (see [proposal-feature.md](proposal-feature.md) F6).

## Same as everyone
These are table stakes, not differentiators: YAML agents, MCP tools, multiple model providers, OTel export, tool approvals.

## Honest picture
- **New in a shipping product:**
  - board orchestration on an event log
  - lineage and trust labels
  - budgets that travel with the work instead of sitting at org or query level
  - runs that become training data, with forks as preference pairs
- **Exists somewhere already:** replay, diff, trace-to-test and loop detection. Today they are spread across separate tools, sold as SaaS, or need heavy stacks.
- **Closest rivals:**
  - **docker-agent** already records, diffs and evaluates runs, but has no trace viewer and no budget cap.
  - **Laminar** has a debugger, but needs its SDK plus ClickHouse.

The edge is the whole combination, in one binary, on one data structure. No single feature carries it, so they need to ship together.
