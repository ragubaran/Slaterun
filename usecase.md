# Slaterun: Use Cases

_Draft, 2026-10-12. Design in [product.md](product.md); costs in [performance.md](performance.md)._

Each use case is marked by what it needs:
- **Easy.** Works with the first milestone (v0): run, record, exact replay, live UI, a dollar cap per run, exact-repeat loop detection, tool approvals, functions and scripts, local or cloud models.
- **Hard.** Needs later features: fork, breakpoints, run diff, budgets that pass down with the work, trust labels, OS sandbox, exports.

## Summary
| # | Use case | Who | Key features | Mode |
|---|---|---|---|---|
| 1 | Research report with sources | Developers, analysts | Board, lineage, budget cap | Easy |
| 2 | Debug a bad agent run | Agent developers | Replay, fork, diff, breakpoints | Easy → Hard |
| 3 | Model or prompt upgrade in CI | Teams shipping agents | `slaterun test`, replay, diff | Easy → Hard |
| 4 | Bulk triage with a cost ceiling | Support and ops teams | Budgets, loop detection, caching | Easy |
| 5 | CI fix-the-failing-test agent | Engineering teams | Sandbox, budget, approvals, tests | Hard |
| 6 | Incident triage on untrusted input | SRE, security | Trust labels, sensitive tools, audit | Hard |
| 7 | Air-gapped or regulated deployment | Regulated industries | Local models, audit log, no SaaS | Easy → Hard |
| 8 | Document extraction pipeline | Data teams | Typed entries, schema output, tool cache | Easy |
| 9 | Training data from real runs | Teams fine-tuning models | Fork, diff, SFT/DPO export | Hard |
| 10 | Learning how agents behave | Students, new agent builders | Live UI, replay | Easy |

## 1. Research report with sources
**Scenario.** Ask a question and get an answer whose every claim links to a source.

**Board.** `question` → researcher posts `finding` → critic turns doubts into new `question` → writer posts `answer` once there are three findings. The full YAML is in product.md.

**Features.** Lineage edges link each sentence in the answer to the findings and fetched pages behind it. The budget caps spend. Loop detection stops the critic and researcher from waking each other forever.

**Why here.** In chain and graph frameworks, sources disappear into the prompt history. Here, "where did this claim come from?" is a click in the UI.

## 2. Debug a bad agent run
**Scenario.** An agent gave a wrong answer or called the wrong tool yesterday. Find out why and fix it.

**Easy:**
1. `slaterun ui` shows the run.
2. `slaterun replay <run>` reproduces it exactly, with zero model calls and no cost.

**Hard:**
1. `slaterun replay <run> --fork-at <event>` replays up to the bad step, then continues live with a fixed prompt or model.
2. `slaterun diff <old> <new>` shows what changed.
3. Breakpoints pause before the bad tool call so you can edit it and continue.

**Why here.** Other tools either re-call the model on replay, so the run drifts, or need an SDK plus ClickHouse.

## 3. Model or prompt upgrade in CI
**Scenario.** Moving from one model to another, or editing a prompt, without breaking behaviour that works today.

**Easy:**
1. Freeze good runs with `slaterun test add <run>`.
2. `slaterun test` replays them offline in CI to check the runtime and config still produce the same events.

**Hard:** fork each fixture at event 0 with the new model and tool results served from the log (`--tools recorded`). This makes model calls but repeats no tool side effects. The diff then shows tool-sequence and output changes, and the cost difference.

**Why here.** Regression tests come from real runs, not hand-written datasets, and cost nothing to run once recorded.

## 4. Bulk triage with a cost ceiling
**Scenario.** Classify and route 5,000 support tickets overnight without a surprise bill.

**Board.** `ticket` → classifier posts `label` → router posts `route`. Each ticket is its own run.

**Features:**
- Each run reserves its worst-case price before every call, so the dollar cap is never exceeded.
- Loop detection kills stuck runs early.
- A stable prompt prefix lets the provider cache serve about 80% of input tokens.
- `cache: exact` on the classifier reuses answers for identical tickets.

**Why here.** Observability tools only watch the spend. This runtime stops it.

## 5. CI fix-the-failing-test agent
**Scenario.** On a red build, an agent reads the failure, edits code, and reruns the tests.

**Features:**
- Shell and file tools run inside an OS sandbox (Landlock + seccomp on Linux, Seatbelt on macOS) with no Docker.
- Network goes through a proxy allowlist.
- A budget cap per build.
- Approvals set to `deny` for `git push`.
- Every successful fix can become a test fixture.

**Why here.** One binary drops into any CI runner, with no Docker-in-Docker and no SaaS keys for tracing.

## 6. Incident triage on untrusted input
**Scenario.** An agent reads alerts, logs and customer emails, then suggests or runs remediation.

```yaml
agents:
  triager:
    model: anthropic/claude-sonnet
    on: alert
    reads: [alert, log_excerpt]
    writes: [action]
    toolsets:
      - type: mcp
        command: ops-mcp
        sensitive: [restart_service, page_oncall]
```

**Features.**
- Logs and emails are labelled `untrusted`, and the label follows everything derived from them.
- A call to `restart_service` whose arguments came from untrusted text needs human approval, so a prompt injection hidden in an email can't trigger it.
- The hash-chained log is the audit record of who approved what.

**Why here.** Span-tree tracing records an injection after it happens. Trust labels block it before the call.

## 7. Air-gapped or regulated deployment
**Scenario.** A bank, hospital or government team can't send prompts or traces to a SaaS.

**Easy.**
- Models run locally through Ollama or llama.cpp `llama-server`.
- Traces stay in a local SQLite file.
- No account, no telemetry, no Docker.
- Apache-2.0 with no GPL/LGPL dependencies, which keeps legal review simple.

**Hard.**
- Tamper-evident audit export: any edit to the log breaks the hash chain.
- OS sandbox for tools.
- OTel export to an in-house collector.

**Why here.** LangSmith self-host is Enterprise-only and needs Kubernetes. Langfuse needs six services.

## 8. Document extraction pipeline
**Scenario.** Extract structured fields from invoices or contracts, and have a validator check them.

**Board.** `document` → extractor posts `record` → validator posts `issue` or `approved`. The validator is a script (schema check plus business rules), not a model, so it costs nothing in model fees and gives the same result every time.

**Features.**
- Board kinds define the schema.
- Providers that support it get `json_schema` output.
- Every write is validated in Rust anyway.
- Read-only fetch and OCR tools are cached within a run.
- Lineage ties each field to the page it came from.

**Why here.** Schema-checked hand-offs between agents come free from typed entry kinds.

## 9. Training data from real runs
**Scenario.** Improve a smaller in-house model on your own agent tasks.

**Features.**
1. Export good runs as SFT JSONL (OpenAI chat format with tool calls).
2. When a fork fixes a bad run, the original and the fork form a preference pair for DPO.
3. Optionally export Eval Protocol rows for open RL trainers such as TRL and Unsloth.

**Why here.** Debugging a run and collecting training data become the same act.

## 10. Learning how agents behave
**Scenario.** A student or a new agent builder wants to see what agents actually do.

**Features.**
- Watch the board fill up live in `slaterun ui`.
- See who woke whom and what each step cost.
- Replay any run for free and step through it.

**Why here.** One binary, one YAML file, no account, a first trace in under 5 minutes.

## When not to use Slaterun
- **A fixed, known flow** such as ETL or a three-step pipeline. A script or a graph framework is simpler, and the board adds nothing.
- **A high-traffic multi-tenant chat backend.** There is no hosted control plane or tenant isolation; that is a non-goal.
- **Drag-and-drop automation for non-developers.** Visual workflow tools fit better.
- **Teams already happy on LangSmith or Langfuse** who only need tracing. Keep those tools; Slaterun can export OTel to them.
