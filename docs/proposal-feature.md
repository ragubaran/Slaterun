# Slaterun: Feature Proposal

_Status: proposal, 2026-11-06. F1 and the F2 doc change shipped 2026-11-07; progress is tracked in [implementation_plan.md](implementation_plan.md#after-v0) under "After v0". Checked against `main` at `545d6c1`. Source: [Agent Framework vs. Agent Harness](https://blog.dailydoseofds.com/p/agent-framework-vs-agent-harness) (Daily Dose of Data Science). Related: [product.md](product.md), [design.md](design.md), [product_slaterun.md](product_slaterun.md)._

## Summary
The article draws one line: a framework gives you parts to assemble, a harness gives you a working agent to configure. Its practical lessons are about long tasks: keep progress in separate artifacts instead of one summary, let a deterministic outer workflow hold authority over an inner agent, and test agents by interrupting and resuming them.

Slaterun already follows the first lesson by design. This proposal covers the rest in six features.

| ID | Feature | Article lesson | When | Size |
|---|---|---|---|---|
| F1 | Verified-completion example and `check` warning | Outer workflow enforces the rules | Done 2026-11-07 | S |
| F2 | Compaction by offloading, not summary | A narrative summary drops what the next session needs | Doc done 2026-11-07, code in v1 | S doc, M code |
| F3 | `interrupted` status and `slaterun resume` | Resume interrupted tasks | Done 2026-11-09 | M |
| F4 | `slaterun audit` | Did it redo work, miss failures, claim done without checking? | Done 2026-11-10 | M |
| F5 | Fresh wake on context pressure | Progress lives outside the context window | When a real run hits the window | M |
| F6 | Harness as a board participant | Hybrid: workflow outside, harness inside | Later, after a spike | L |

## What the article says
- **Framework:** components (models, tools, state, orchestration) you assemble yourself. Example: LangGraph. Fits fixed rules, such as invoice processing, where the model proposes and the application validates.
- **Harness:** a packaged agent loop with an environment. Example: Deep Agents, which adds filesystem tools, context offloading and subagent delegation. Fits open-ended work such as coding.
- **State across context windows:** keep progress in separate, inspectable artifacts: commits (what changed), test results (what passed), a task file (what is left). Folding everything into one narrative summary loses information.
- **Hybrid:** an outer workflow handles authorization and records outcomes; an inner harness investigates and returns evidence. The boundary tells you whether a business rule failed or the agent misbehaved.
- **Evaluation:** interrupt a task, resume it, and check whether the agent repeats finished work, misses unresolved failures, or claims completion without verification.

## Where Slaterun stands today
| Article idea | Slaterun on `main` |
|---|---|
| Parts to assemble vs agent to configure | One YAML file, no graph code. Closer to a harness you configure. |
| Filesystem tools | `read_file`, `write_file`, `shell` built in |
| Subagent delegation | The board: an agent writes a kind another agent wakes on |
| Context offloading | Not yet (F2, F5) |
| Progress as separate artifacts | Board entries plus the hash-chained log. Each wake starts from a fresh board view, not a chat history. |
| Outer workflow holds authority | Script participants, approvals and the budget can do it, but no example shows the pattern (F1) |
| Interrupt-and-resume test | Exact replay exists. Resume and an audit of the result do not (F3, F4). |

## F1. Verified completion: example config and `check` warning
**Problem.** A run ends `done` when the `until` kind is written. If a model agent writes it, the model decides the job is finished, which is the article's "claims completion without verification" failure. Separately, the README quick start runs `agent.yaml`, which is not in the repo (release blocker #3 in [product_slaterun.md](product_slaterun.md)).

**Proposal.**
1. Ship `examples/verified-answer.yaml` and `examples/checks/verify.py`. Model agents research and draft; a script participant decides whether the run is done.
2. `slaterun check` warns for each model agent whose `writes` includes the `until` kind: ``model agent `writer` can end the run by writing `answer`; let a script participant write it to verify completion``. It fires even when a script also writes the kind, because the model could still skip the gate. A warning, not an error, because exploratory runs don't need a gate.

```yaml
models:
  anthropic/claude-sonnet-5-5: { input: 2.00, output: 10.00, cached_input: 0.20 }

board:
  question: { text: string }
  finding:  { claim: string, source: string }
  draft:    { text: string, sources: array }
  feedback: { why: string }
  approved: { text: string, sources: array }

agents:
  researcher:
    model: anthropic/claude-sonnet-5-5
    instruction: Find evidence for the question. Post one finding per source, with its URL.
    on: question
    reads: [question]
    writes: [finding]
    # a search tool (MCP toolset) goes here
  writer:
    model: anthropic/claude-sonnet-5-5
    instruction: Answer the question from the findings. List every URL you used in `sources`.
    on: { kind: finding, min: 3 }
    reads: [question, finding]
    writes: [draft]
  reviser:
    model: anthropic/claude-sonnet-5-5
    instruction: Rewrite the latest draft so it passes the feedback.
    on: feedback
    reads: [question, finding, draft, feedback]
    writes: [draft]
  verify:                                  # the outer workflow: plain code decides "done"
    run: [python3, checks/verify.py]
    on: draft
    reads: [draft]
    writes: [approved, feedback]

run:
  post: { question: { text: "Which OSS agent runtimes ship a local trace UI?" } }
  until: approved
  budget: { usd: 1.00, steps: 30 }
```

```python
import json, sys

draft = json.load(sys.stdin)["trigger"]["data"]
sources = [s for s in draft.get("sources", []) if str(s).startswith("http")]
if len(sources) >= 2:
    print(json.dumps({"kind": "approved", "data": draft}))
else:
    print(json.dumps({"kind": "feedback", "data": {"why": "cite at least two http(s) sources"}}))
```

`slaterun check` reports the `reviser -> verify -> reviser` cycle. That is intended: `budget.steps` bounds it.

**Touches.** `examples/` (new), `src/check.rs` (one warning), README quick start.

**Status.** Shipped 2026-11-07. Test `check::tests::model_agent_that_writes_the_until_kind_is_a_warning` covers the warning, and `shipped_examples_pass_check_and_end_on_a_script_verdict` in `tests/cli.rs` checks every example. The example also ran end to end offline with the fake provider swapped in: `verify` approved the draft and the run ended `done`. A live run against Anthropic is still open.

**Test.** A unit test for the new warning, and a CLI test that runs `slaterun check` on every file in `examples/` so the example can't rot.

## F2. Compaction by offloading, not summary
**Problem.** [product.md](product.md) plans that once an agent's board view passes a size limit, "older entries are replaced once by a summary entry" ("How a run works" step 3, the Caching section, v1 scope item 6). The article warns against exactly this. The plan also doesn't say who writes the summary. If a model writes it, that is an extra paid call whose content is lossy and differs every run.

**Proposal.** No summary. Past the limit, older entries in the view collapse into a one-line index, and each full entry stays one tool call away. The article calls this context offloading.

```yaml
agents:
  writer:
    reads: [question, finding]
    view: { max: 40, pin: [question] }   # optional; without it the view is unlimited, as in v0
```

- The view is built as today. If it holds more than `max` unpinned entries, the oldest ones collapse in blocks of `max / 2`: collapse the smallest number of whole blocks that brings the view to `max` or fewer. The cut point only moves a whole block at a time, so the cached prompt prefix breaks once per block, not on every step.
- A collapsed stretch renders as one line: `[#3-#41 collapsed: 37 finding. Call read_entry to see one.]`
- Pinned kinds never collapse.
- New built-in tool `read_entry {n}` returns one entry, and only if its kind is in the agent's `reads`. Like `post`, it is deterministic, is not an effect, and replays by re-execution. It is offered only to agents with `view.max` set, so v0 agents keep an unchanged tool list and cache prefix.
- The board itself stays append-only and complete. Only the prompt changes.

**Touches.** `src/config.rs` (`view`), `src/agent.rs` (render the view), `src/tools.rs` (`read_entry`, `BUILTIN_TOOL_NAMES`).

**Status.** Doc change done 2026-11-07: [product.md](product.md), [performance.md](performance.md) and [implementation_plan.md](implementation_plan.md) now describe compaction by offloading. Code waits for v1.

**Test.** A view of 50 entries with `max: 40` collapses the oldest 20 and keeps 30; a pinned entry stays; `read_entry` returns a collapsed entry and refuses a kind outside `reads`; replay stays identical.

**Open question.** The limit could count estimated tokens (request bytes / 2, as the budget does) instead of entries. Entries are simpler and enough to start.

## F3. `interrupted` status and `slaterun resume`
**Problem.** The article's main test is resuming an interrupted task. Today:
- Ctrl-C or a crash leaves the run `running` forever. The status is set only by `log.finish` at the end of `scheduler::run`, so the viewer shows a pulsing LED for a dead run.
- A run stopped by `budget` or a network `error` cannot continue. Running it again repeats, and pays for, everything it already did.
- `slaterun replay` of such a run reports `diverged`. That is correct, but it does not help.

**Proposal.**
1. **Ctrl-C.** `scheduler::run` races `drive` against `tokio::signal::ctrl_c()`. On the signal it appends `run.stop {reason: "interrupted"}` and `run.end`, with status `interrupted`. Child processes already die with the dropped future (`kill_on_drop`). `interrupted` is a stopped status, exit code 1.
2. **`slaterun resume <run-id> <file>`.** Starts a new run that serves the original's recorded effects in order, then switches to live at the first effect with nothing left to serve. This is the v1 "fork from event N" with N at the end of the run, so build it as the first slice of fork.

**Design.**
- **Effects mode.** A new `Mode::Resume(Recorded)` serves recorded results like replay. Once every recorded result has been served, effects run live. A missing result before that point is still a `replay diverged` error, so a resume never silently mixes a changed run with recorded data.
- **Config.** `file` is required: live effects resolve relative paths (scripts, functions, response files) against the config's directory, and the stored config text does not record it. Editing the file lets the user raise `budget` or `loop_threshold`. A change that alters requests (an instruction, a model) diverges before the switch and fails; editing mid-run is v2 edit-and-continue.
- **MCP.** Replay never starts MCP servers, but a resumed run needs them after the switch. In resume mode `mcp.list` always runs live, and the listed tools must equal the recorded list; otherwise the run errors with "MCP server changed since the original run".
- **Budget.** Spend is rebuilt from the replayed cost settlements, so the budget covers the whole task across resumes, not each attempt.
- **Lineage.** The new run stores `resumed_from` in the `runs` table. It is a column, not a log event: an extra event would make a replay of the resumed run diverge. The resume point needs no column: it is the effect after the original run's last recorded one, which F4 can count. This needs a small migration (`ALTER TABLE runs ADD COLUMN`), since the schema is created with `CREATE TABLE IF NOT EXISTS`. The viewer shows a `resume` tag next to the existing `replay` tag.
- **Which runs.** `interrupted`, `running` (crashed), `budget` and `error`. A `loop` run hits the same loop again unless `loop_threshold` is raised; F4 shows why it looped.

**Known risk.** If the process dies after an effect ran but before it was recorded (say, a `shell` command that wrote a file), resume runs it again. Fixing that needs idempotency keys, which this proposal does not add. Release notes must say so.

**Touches.** `src/effects.rs`, `src/scheduler.rs`, `src/main.rs`, `src/log.rs`, `src/ui/index.html` (tag).

**Test.** Record a run against the fake provider, cut its events after effect N to simulate a crash, resume it: the run reaches `done`, and no live call is made for the first N effects. A second test changes an instruction in `file` and expects `replay diverged` before the switch.

**Status.** Shipped 2026-11-09. Tests:
- `resume_finishes_a_budget_stopped_run_without_redoing_recorded_calls` uses a `steps: 1` budget stop rather than cut events: the same path, with less test plumbing.
- `resume_with_a_changed_instruction_diverges_before_going_live`.
- Effects unit tests cover serving then going live, early divergence, and the `mcp.list` check.
- `opening_a_v0_database_adds_the_resumed_from_column` covers the migration.
- `ctrl_c_interrupts_a_run_and_resume_finishes_it` in `tests/cli.rs` covers SIGINT and the `resume` subcommand.

A first version of the Ctrl-C test failed about 1 run in 25. `tokio::select!` polls its branches in random order, and `ctrl_c()` installs its handler only on first poll, so `drive` could start a step before the handler existed. The select is now `biased` with the signal branch first, and the test passed 40 runs in a row.

## F4. `slaterun audit <run-id>`
**Problem.** The article's three post-resume checks, plus "business rule failed or agent misbehaved?", can all be answered from the log, but nothing reads it that way. Loop detection only catches one agent repeating the same call with the same result three times, and it stops the run rather than reporting.

**Proposal.** A read-only command over one run's events. It prints findings in three groups, spends nothing, and exits 1 when group 2 or 3 has a finding, so CI can use it.

1. **Repeated work.** `tool.call` and `script.run` effect keys seen more than once, by any agent. In a resumed run, keys first seen before the resume point (the original run's effect count) and seen again after it are marked as work redone after the resume. Informational only: re-reading a file after editing it is legitimate.
2. **Unresolved failures.**
   - `board.reject` of kind K by agent A, with no later `board.write` of K by A.
   - `script.error` by participant S, with no later successful `script.run` by S.
   - A tool result with `is_error: true`, with no later successful call of the same tool by the same agent. Approval denials are listed separately as rule outcomes.
   - `step.max_turns`: the agent stopped mid-task.
3. **Completion.**
   - `done` with the `until` entry written by a script participant: verified.
   - `done` with the `until` entry written by a model agent: unverified.
   - `quiet`: the `until` kind was never written.
   - `budget`, `loop`, `interrupted`, `error`: incomplete; print the stop reason and the last wake.

A footer splits the run the way the article suggests: rule outcomes (entries written by script participants, approval denials) against agent problems (rejects, tool errors, `max_turns`, loops).

```
$ slaterun audit 01JC9...
repeated work
  tool.call read_file {"path":"src/lib.rs"}   x3  researcher (2 after resume)
unresolved failures
  #14 board.reject finding by researcher: field `source` missing
completion
  done, but `answer` was written by model agent `writer` (unverified)
rules: 2 feedback entries from verify, 0 denials | agent: 1 reject, 0 tool errors, 0 max_turns
```

**Touches.** New `src/audit.rs`: a pure function over the events and the stored config. `src/main.rs` for the command. Later: `GET /api/runs/{id}/audit` and a viewer panel; v2 `slaterun test` can assert that a run audits clean.

**Status.** Shipped 2026-11-10 (design.md §17). Differences from the sketch above: the footer counts loops too, a failed `script.error` without a later success is reported by seq like the others, and the viewer panel is not built. Tests: three in `audit.rs` (repeat, reject and model-written finish; fixed failures plus script verdict audit clean; resume split, max_turns, budget and crashed runs) and `slaterun audit` assertions in both CLI tests.

**Test.** A fixture run with one repeated tool call, one unresolved reject and a model-written `until` entry produces exactly those three findings and exit code 1.

## F5. Fresh wake on context pressure
**Problem.** Each wake starts from a fresh board view, which matches the article. Within one wake, though, the conversation grows every turn until `max_turns`. A long, tool-heavy wake can outgrow the model's context window, and the provider then rejects the request.

**Proposal.** When a wake's next request passes a soft limit, the agent saves its progress to the board and gets a fresh wake. The board is the memory; nothing summarizes the chat.

```yaml
board:
  progress: { done: array, todo: array, failing: array }
agents:
  coder:
    context: { limit: 120000, save: progress }   # tokens, estimated as request bytes / 2
    reads: [task, progress]
    writes: [patch, progress]
```

- Before each model call, estimate tokens as request bytes / 2, the same rule the budget uses. The first time the estimate passes `limit`, add one user message: "Context limit reached. Post a `progress` entry: what is done, what is left, what is failing. Then stop." The agent gets that one turn.
- Then the step ends with `step.context_full {tokens, limit}`, and a new wake of the same agent, on the same trigger, goes to the front of the queue. Its board view includes the progress entry.
- The `save` kind must be in both `reads` and `writes`. `limit` must leave room below the model's window for that last turn.
- The decision depends only on request bytes, so replay stays identical. Each fresh wake counts against `budget.steps`, which bounds a run that keeps hitting the limit.
- The typed fields follow the article: done, left and failing are separate lists, not one narrative.

**When.** Build it after a real run hits the context window. Until then `max_turns` bounds a wake.

**Touches.** `src/config.rs`, `src/agent.rs` (a `StepEnd::ContextFull` variant), `src/scheduler.rs` (push the wake to the front).

**Test.** The fake provider returns a large tool result; the step ends with `step.context_full`, and the next wake's first message contains the progress entry.

## F6. Harness as a board participant
**Problem.** In the article's hybrid, the outer workflow holds authority and an inner harness does the open-ended work. Users will want Claude Code, Codex or Deep Agents as that inner worker. They can already run one as a script participant through a wrapper script, but the harness's steps are invisible (one `script.run` with the final output), and the budget can't see its spend; only the timeout can stop it.

**Proposal.** A participant kind `harness:` with one adapter per harness output format, starting with Claude Code's `--output-format stream-json`.

```yaml
agents:
  fixer:
    harness: { kind: claude-code, args: [--model, claude-sonnet-5-5] }
    on: bug
    reads: [bug, feedback]
    writes: [patch]
    timeout_secs: 900
```

- The adapter renders the trigger and board view as the prompt and asks for board entries as JSON lines at the end, the same protocol script participants use.
- Harness events stream into the effect result, so the viewer can expand them.
- The adapter reads the harness's cost reports as they stream and kills the process group when spend would pass the run budget.
- The whole harness run is one effect (`harness.run`). Replay serves the recorded result, so board-level replay stays exact. Steps inside the harness are recorded but not individually replayable.
- The harness's own permission settings apply inside it. Slaterun's approvals and the future sandbox do not reach in, and the docs must say so.

**When.** Later. It needs a spike first: how stable the stream format is, how cost is reported, and how to pass the prompt without shell quoting.

**Positioning.** "Bring your harness. Slaterun is the outer workflow and keeps the receipts."

## Order of work
| Order | Feature | When | Depends on |
|---|---|---|---|
| 1 | F1 | Done 2026-11-07; cleared release blocker #3 | none |
| 2 | F2 | Doc done 2026-11-07; code with the v1 caching work | none |
| 3 | F3 | Done 2026-11-09 | none |
| 4 | F4 | Done 2026-11-10 | F3 for the resume split; useful without it |
| 5 | F5 | When a real run hits the context window | none |
| 6 | F6 | Later, after a spike | F3 and F4 make it easier to debug |

## Not proposed
- **A built-in `todo` tool** (in the original v0 scope, never built). Users declare a `task` kind; the board already is the task file.
- **A model judge for completion.** A model checking a model brings back the problem F1 solves. The gate stays deterministic. A model reviewer can still sit in front of the script gate.
- **Narrative summaries** of chats or of the board. F2 and F5 replace them.
- **Resume from any event with edits.** That is v2 breakpoints and fork.
- **New filesystem tools or subagent delegation.** v0 has the file tools, and the board does delegation.

## Doc changes
Status as of 2026-11-07: `[x]` done, `[ ]` waits for the feature it describes.

- [x] [product.md](product.md): replace the summary-entry compaction wording ("How a run works" step 3, the Caching section, v1 scope item 6) with F2. Also done in [performance.md](performance.md) and [implementation_plan.md](implementation_plan.md).
- [x] [design.md](design.md) §12: the new `check` warning (F1).
- [ ] [design.md](design.md): §2 config keys (`view`, `context`), §3 lifecycle (`interrupted`, resume), §6 events (`step.context_full`), §13 CLI (`resume`, `audit`), §16 deltas.
- [ ] [difference.md](difference.md): one line on frameworks vs harnesses, and harnesses (Deep Agents, Claude Code) in the comparison.
- [x] README: point the quick start at `examples/verified-answer.yaml`.
- [x] [product_slaterun.md](product_slaterun.md): mark release blocker #3 as covered by F1.
- [x] [implementation_plan.md](implementation_plan.md): F1 recorded as addenda on Tasks 5 and 14; F1 to F6 added to "After v0" with status.
