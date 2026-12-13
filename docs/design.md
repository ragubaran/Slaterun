# Slaterun: Design

_Status: draft for review, 2026-10-12. Covers **v0 (easy mode)** in full; later versions are listed as deltas at the end. Product context: [product.md](product.md). Module layout: [architecture.md](architecture.md). Build steps: [implementation_plan.md](implementation_plan.md)._

## 1. Concepts
| Term | Meaning |
|---|---|
| **Run** | One execution of a config file. It has a run ID, an event chain, and a final status. |
| **Board** | The shared, append-only list of entries for one run. It is rebuilt from `board.write` events. |
| **Entry** | `{n, kind, data, by}`. `n` is the 1-based position on the board, `kind` is a board kind, `data` is a JSON object, `by` is the writer (an agent name, or `run`). |
| **Kind** | A named entry type with typed fields, declared under `board:`. |
| **Agent** | A board participant. A *model agent* has `model:`; a *script participant* has `run:` instead. |
| **Function** | A tool backed by a local command, which model agents can call. |
| **Toolset** | A group of built-in tools (`shell`, `fs`, `think`) or one MCP server. |
| **Event** | One row in the log: `{seq, id, parent, kind, agent, payload, ts_ms}`. |
| **Effect** | Any nondeterministic step: a model call, tool call, script run or MCP listing. Its result is recorded so replay can serve it back. |

## 2. Config reference
One YAML file. Unknown keys are errors. Relative paths (commands, response files) resolve against the config file's directory.

```yaml
models:                                  # prices in USD per 1M tokens; needed for every model when run.budget.usd is set
  anthropic/claude-sonnet-5-5: { input: 2.00, output: 10.00, cached_input: 0.20 }
  ollama/qwen3:                { input: 0, output: 0 }

providers:                               # optional; built-in prefixes: openai, anthropic, ollama, fireworks
  local: { kind: openai, base_url: "http://localhost:8080/v1" }
  fake:  { kind: script, responses: fixtures/research.jsonl }   # test provider

board:                                   # kind -> field -> type (string|number|integer|boolean|object|array)
  question: { text: string }
  finding:  { claim: string, source: string }
  answer:   { text: string }

functions:
  lookup_customer:
    description: Find a customer by email.
    input: { email: string }
    run: [./bin/lookup_customer]
    approve: auto                        # ask | auto | deny; default auto for functions
    timeout_secs: 30

sandbox:                                 # optional; applies to shell, functions, scripts and MCP servers
  fs: workspace-write                    # workspace-write (default) | read-only | off
  net: deny                              # deny (default) | allow
  env: []                                # extra env variable names forwarded to child processes
  writable: []                           # extra writable directories/paths

agents:
  researcher:
    model: anthropic/claude-sonnet-5-5
    instruction: Find evidence for the question. One finding per source.
    on: question                         # wakes on each new `question` entry
    reads: [question, finding]
    writes: [finding]
    view: { max: 40, pin: [question] }   # optional; collapses older unpinned entries in blocks of max/2
    sandbox: { fs: workspace-write, net: allow, env: [SEARCH_API_KEY] }   # optional per-agent override
    toolsets:
      - { type: think }
      - { type: fs }                     # read_file (always allowed), write_file (approve applies)
      - { type: shell, approve: ask }
      - { type: mcp, command: npx, args: [some-search-server], approve: auto }
    functions: [lookup_customer]
    max_tokens: 16000                    # default 16000
    max_turns: 20                        # model calls per wake; default 20
    loop_threshold: 3                    # identical repeats before stop; default 3
    extra: {}                            # merged verbatim into the provider request body
  writer:
    model: ollama/qwen3
    on: { kind: finding, min: 3 }        # wakes on each new finding once there are at least 3
    reads: [question, finding]
    writes: [answer]
  validator:                             # script participant: `run` instead of `model`
    run: [python3, checks/validate.py]
    on: answer
    reads: [answer]
    writes: [question]
    timeout_secs: 10                     # default 30

run:
  post:                                  # first entries, posted in kind-name order
    question: { text: "Which OSS agent runtimes ship a local trace UI?" }
  until: answer                          # end the run when this kind is written
  budget: { usd: 2.00, steps: 60 }       # both optional
```

Validation errors, reported all at once:
- An agent must have exactly one of `model` and `run`.
- Every kind named in `on`, `reads`, `writes`, `run.post` and `run.until` must exist in `board`. `on.min` must be at least 1.
- Every name in `functions` must exist.
- `run.post` data must match its kind's fields.
- Every `model` must be `<provider>/<model-id>`, with a built-in or configured provider. The split is at the first `/`, so Fireworks IDs containing `/` work.
- A configured provider of kind `openai` needs `base_url`, and one of kind `script` needs `responses`.
- When `run.budget.usd` is set, every model in use needs an entry under `models`.
- Model prices (`input`, `output`, `cached_input`, `cache_write`) must not be negative.
- `max_tokens`, `max_turns`, `loop_threshold` and `timeout_secs` must each be at least 1.
- A function whose name collides with a built-in tool name (`post`, `think`, `read_file`, `write_file`, `shell`) is caught by `slaterun check` (§12), not `load`, since the collision only matters once an agent combines them.

## 3. Run lifecycle
1. **Start.** Insert the `runs` row (config text stored verbatim) and append `run.start`.
2. **List MCP tools.** For each model agent in name order, list each MCP toolset in order (effect `mcp.list`).
3. **Seed the board.** Post `run.post` entries in kind-name order (`board.write`, `by: run`).
4. **Scan new entries in board order.**
   - If an entry's kind equals `run.until`, the run ends with `done`.
   - Otherwise, each agent (in name order) whose trigger matches is queued. `on: K` matches every new `K` entry. `on: {kind: K, min: M}` matches every new `K` entry once the board holds at least `M` entries of `K` up to and including that entry.
5. **Pop the next wake** (FIFO). With an empty queue, the run ends with `quiet`.
6. **Count a step against `budget.steps`.** Over the limit, append `run.stop` and end with `budget`.
7. **Run the agent.** Append `wake {entry: n}`, then run a model step (§4) or a script step (§5). Steps run one at a time in v0.
8. **Handle the step's end.**
   - A step that ends on budget or loop detection appends `run.stop {reason}` and ends the run with `budget` or `loop`.
   - Otherwise, go back to 4.
9. **Finish.** On any end, append `run.end {status, error}` and set `runs.status`. An `Err` (network failure after retries, replay divergence) ends the run with `error` and the message.

**Interrupt.** Ctrl-C (SIGINT) at any point appends `run.stop {reason: "interrupted"}` and ends the run with `interrupted`. The step in flight is dropped, and its child process is killed with it. The signal handler is installed before the run starts, so there is no window where SIGINT kills the process unrecorded. A process killed outright (SIGKILL, power loss) still leaves its run `running`; `slaterun resume` handles both.

**Statuses:**
- Success: `done`, `quiet`.
- Stopped: `budget`, `loop`, `interrupted`.
- Failed: `error`.

## 4. Model step
**Prompt layout.** The order is fixed to keep provider cache prefixes stable:
- **System prompt** (fixed per agent): the agent's `instruction`, then the board protocol, then one line per writable kind with its JSON Schema.
- **First user message** — the board view:
  - Entries whose kind is in `reads`, plus the trigger's kind, in board order.
  - One line each: `[#n kind by writer] {canonical data}`.
  - A closing line: `You were woken by entry #n.`
- **Tools:** `post`, then the toolsets in config order, then `functions`.

**`post` tool.**
- Input: `{kind, data}`, where `kind` is restricted to `writes`.
- On success: appends `board.write` and returns `posted #n`.
- If `kind` isn't writable or `data` fails validation: appends `board.reject {kind, data, why}` and returns `rejected: …` as an error result, so the model can retry.
- `post` is not an effect: it is deterministic and replays by re-execution.

**Turn loop**, up to `max_turns` times:
1. Render the request (§8) and reserve budget (§9). If the reservation fails, end the step and the run with `budget`.
2. Run effect `model.call`, parse the reply, settle the cost, and append `cost {usd, total}`.
3. Check loop detection on `(model.call key, raw reply)` (§10).
4. Append the assistant message to the conversation. The provider's own assistant payload is echoed back verbatim, including Anthropic thinking blocks.
5. If there are no tool calls, the step ends.
6. Otherwise, run each tool call in order: `post` is handled inline, anything else runs as effect `tool.call`. Each result is followed by a loop check and then appended as a tool result.

When `max_turns` runs out, the step appends `step.max_turns` and ends normally.

**Edge cases:**
- **Malformed tool arguments.** OpenAI-kind providers send `arguments` as a JSON-encoded string; some non-compliant servers send it as an object directly, which is accepted as-is. If `arguments` is a string that isn't valid JSON, or is valid JSON but not an object (an array, number, etc.), it is passed as `{"_invalid_json": "<text>"}`. The tool returns an error result and the run continues.
- **Refusal.** A refusal (Anthropic `stop_reason: "refusal"`) arrives as a reply with empty text and no calls, so the step ends normally.

## 5. Script participants and functions
Both run a local command:
- **Working directory:** the config directory.
- **Input:** JSON on stdin.
- **Timeout:** the child is killed when the timeout expires.
- **Output size:** stdout and stderr are capped at 50,000 characters.

| | Script participant | Function |
|---|---|---|
| stdin | `{"trigger": Entry, "board": [Entry, …]}`, where the board holds the same view as §4 | the tool arguments object |
| stdout | zero or more JSON lines `{"kind": …, "data": …}`, each handled like `post` | free text, returned to the model as the tool result |
| Non-zero exit or timeout | `script.error {output}`; the step ends, the run continues | an error tool result |
| Effect kind | `script.run` | `tool.call` |

## 6. Events
Every event is appended to the run's chain:
- `parent` = the previous event's `id` (none for the first event).
- `id` = BLAKE3 over the length-prefixed parts `parent`, `kind`, `agent` and the canonical `payload`.
- `seq` and `ts_ms` are stored but are **not** part of the hash, and neither is the run ID. Two runs that do the same things therefore have identical IDs and an identical head.

**Canonical JSON:** object keys sorted bytewise, no whitespace, standard JSON string escaping. It is implemented in our own code, so it does not depend on serde_json feature flags.

| Kind | Agent | Payload |
|---|---|---|
| `run.start` | – | `{}` |
| `board.write` | writer or none | `Entry` |
| `board.reject` | writer | `{kind, data, why}` or `{line, why}` |
| `wake` | agent | `{entry}` |
| `mcp.list` / `model.call` / `tool.call` / `script.run` | agent | `{effect_key, request, result}` |
| `cost` | agent | `{usd, total}` |
| `script.error` | agent | `{output}` |
| `step.max_turns` | agent | `{max_turns}` |
| `run.stop` | – | `{reason}` |
| `run.end` | – | `{status, error}` |

## 7. Effects and replay
- **Effect key:** BLAKE3 over `effect kind` and the canonical request.
- **Float determinism:** `serde_json`'s `float_roundtrip` feature is on, so a float parsed from a recorded event re-serializes to the exact same canonical form it was hashed with — without it, a small fraction of float literals round-trip to a different nearest `f64` and silently change the hash chain.
- **What a request may contain:** only what determines the result. That means URL, body, tool name and arguments, command and stdin. It never contains run IDs, timestamps, absolute paths or API keys.
- **Live mode:** perform the effect, then append the event with `request` and `result`.
- **Replay mode** (`slaterun replay <run>`):
  1. Load the original config text from `runs`.
  2. Build one queue of recorded results per effect key, from the original run's events, in order.
  3. Run the same scheduler. Each effect pops the next recorded result for its key instead of acting.
  4. A missing result is an `Err` whose message starts with `replay diverged`.
- **Result:** the replay run is new (`replay_of` set). The replay is **identical** when its head ID equals the original's.
- **Resume mode** (`slaterun resume <run> <file>`): continues a stopped or crashed run in a new run (`resumed_from` set).
  1. Build the same queues as replay, from the original run's events.
  2. Run the scheduler with the config from `<file>`. Each effect pops its recorded result, exactly as in replay, until every recorded result has been served. From then on, effects run live.
  3. A missing result before that point is a `replay diverged` error, so a changed config never mixes silently with recorded data. Raising `budget` or `loop_threshold` is fine because neither changes a request.
  4. `mcp.list` always runs live, because the live part needs the MCP servers running. Its result must equal the recorded one, or the run fails with "MCP server changed since the original run".
  5. Spend is rebuilt from the replayed cost settlements, so the budget covers the whole task across resumes.
  - The config file is required: live effects resolve relative paths against its directory, which the stored config text does not record.
  - Lineage is a `runs` column, not an event, so a resumed run replays as identical like any other.
  - **Known risk:** an effect that ran but was not recorded before a crash (for example a `shell` command) runs again on resume.
- **What replay guarantees:**
  - It makes no network calls.
  - It runs no tools or scripts and starts no MCP servers.
  - It doesn't need the `responses` file.
  - It works from any directory.
- **Tool calls that need approval** don't ask again in replay. The decision is part of the recorded tool result (`approved_by`).

## 8. Providers
A model string is `<prefix>/<model-id>`.

| Prefix | Kind | Base URL | Key env | Notes |
|---|---|---|---|---|
| `openai` | openai | `https://api.openai.com/v1` | `OPENAI_API_KEY` | sends `max_completion_tokens` and `prompt_cache_key` |
| `fireworks` | openai | `https://api.fireworks.ai/inference/v1` | `FIREWORKS_API_KEY` | sends `max_tokens` and `prompt_cache_key` |
| `ollama` | openai | `http://localhost:11434/v1` | none | sends `max_tokens` |
| `anthropic` | anthropic | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` | Messages API, `anthropic-version: 2023-06-01` |
| configured | openai / anthropic / script | from config | `api_key_env` | `script` pops OpenAI-shaped responses from a JSONL file, for tests |

**Request rendering:**
- **OpenAI kind** (`POST {base}/chat/completions`):
  - Body: `{model, messages, tools?, <max field>, prompt_cache_key?}`, plus `extra`.
  - Messages: system first, then user, then the assistant `{role, content, tool_calls}` rebuilt from the reply, then `{role: tool, tool_call_id, content}`.
- **Anthropic kind** (`POST {base}/v1/messages`):
  - Body: `{model, max_tokens, system, messages, tools?, cache_control}`, plus `extra`.
  - System prompt: one text block with `cache_control: {type: ephemeral}`. Top-level `cache_control: {type: ephemeral}` turns on automatic caching for the growing tail.
  - Messages: the assistant `content` array is echoed verbatim. Consecutive tool results are merged into **one** user message of `tool_result` blocks.
  - No sampling parameters and no forced `tool_choice`, because current Claude models reject both.
- **`prompt_cache_key`** is the agent name. It is the same across runs and replays.

**Response parsing:**
- **Normalised usage:** `{input (uncached), output, cache_read, cache_write}`.
  - OpenAI: `input = prompt_tokens − prompt_tokens_details.cached_tokens`.
  - Anthropic: `input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`.
- **Retries:** 429 and 5xx up to 3 times. The wait is `retry-after` seconds, or 1, 2, 4 seconds, capped at 60. Other non-2xx responses are an `Err` carrying the response body.
- **Timeout:** 600 s client timeout, since v0 calls are non-streaming.
- **API keys** are read from the environment when a request is sent, so replay needs no keys. They go only in headers, never in bodies or events.

## 9. Budget
**`budget.usd` reservation.** Before every model call:

`worst = (request_bytes / 2) × input_price + max_tokens × output_price`

`request_bytes / 2` deliberately overestimates tokens, including for CJK text. If `spent + worst > usd`, the call is not made.

**Settling.** After the call:

`cost = input × input_price + output × output_price + cache_read × (cached_input or input_price) + cache_write × (cache_write or 1.25 × input_price)`

The cost is added to `spent`. All prices are per 1M tokens.

**`budget.steps`** counts wakes, including script participants.

**Guarantee:** given correct prices, `spent` never exceeds `usd`.

## 10. Loop detection
For each `(agent, effect key, canonical result)`, count occurrences. Reaching `loop_threshold` (default 3) ends the run with `loop`. The check applies to `model.call`, `tool.call` and `script.run` results.

Anthropic replies carry a unique ID, so repeated model calls only trip the check through tool calls. That is intended. v1 adds ping-pong and quiet-board detection.

## 11. Tools and approvals
| Tool | Toolset | Input | Approval |
|---|---|---|---|
| `post` | always (model agents) | `{kind, data}` | none |
| `think` | `think` | `{thought}` → `ok` | none |
| `read_file` | `fs` | `{path}` | none |
| `write_file` | `fs` | `{path, content}` | toolset `approve` (default `ask`) |
| `shell` | `shell` | `{command}`, run as `sh -c`, 120 s timeout | toolset `approve` (default `ask`) |
| MCP tools | `mcp` | server schema | toolset `approve` (default `ask`) |
| functions | `functions:` | declared `input` | function `approve` (default `auto`) |

- **Approvals:**
  - `deny` returns an error result.
  - `auto` runs the tool.
  - `ask` prompts on stderr and reads `y` from stdin. If stdin is not a terminal, `ask` is treated as `deny`.
  - The decision is stored in the tool result as `approved_by: policy | user`.
- **Paths** for `fs` tools must be relative, with no `..`, and must not traverse symlinks escaping the project directory. In `sandbox.fs: read-only`, `write_file` is also denied.
- **Tool names** must be unique per agent. A duplicate MCP tool name is a startup error.

## 12. `slaterun check`
**Prints:**
- One line per kind: `kind  <- writers  -> woken agents`.
- Warnings (warnings never fail the command; config errors do with exit 1).
- Active default sandbox summary: `sandbox: fs=<mode>, net=<mode>`.

**Warnings:**
- **Cycles in the agent graph.** A → B when A writes a kind that B is triggered by. Each cycle is printed once, for example `researcher -> critic -> researcher`.
- **Kinds nobody writes.** A kind that triggers an agent, or is `run.until`, but that no agent writes and `run.post` doesn't seed.
- **A function shadows a built-in tool name.** `post`, `read_entry`, `think`, `read_file`, `write_file` or `shell` defined under `functions:` collides with the built-in of the same name on any agent that has both.
- **A model agent can end the run.** A model agent whose `writes` includes the `run.until` kind can declare the run `done` without any check. The warning suggests letting a script participant write that kind instead, as in `examples/verified-answer.yaml`.
- **Sandbox disabled.** `sandbox.fs: off` globally or on an agent warns that commands can write anywhere on the host.

## 13. CLI
| Command | Effect | Exit code |
|---|---|---|
| `slaterun check <file>` | validate and print the trigger table and warnings | 0, or 1 on config errors |
| `slaterun run <file> [--tools-recorded <run>]` | live run (or live models with recorded tool/MCP results); prints `run <id>: <status>` | 0 for `done`/`quiet`, 1 otherwise |
| `slaterun replay <run>` | replay; prints `identical` or `diverged` with both heads | 0 if identical, 1 otherwise |
| `slaterun resume <run> <file>` | continue a stopped or crashed run (§7); prints `run <id>: <status> (resumed from <run>)` | 0 for `done`/`quiet`, 1 otherwise |
| `slaterun fork <run> --at <seq> <file>` | branch from event `#seq` (`0..=last_seq`): replay prefix effects, then go live | 0 for `done`/`quiet`, 1 otherwise |
| `slaterun diff <old> <new> [--json]` | compare shared hash prefix, board/effect LCS changes, tokens, cost and duration | 0 |
| `slaterun test [add <run> \| run]` | export recorded run fixtures (`tests/slaterun/*.json`) or replay & audit them offline (or with `--tools-recorded <file>`) | 0 if all pass, 1 on any failure |
| `slaterun audit <run>` | read-only check of one run's log (§17); prints three groups and a rules-vs-agent footer | 0 if clean, 1 on an unresolved failure or an incomplete or unverified finish |
| `slaterun runs` | list runs, marking `replay of` and `resumed from` | 0 |
| `slaterun show <run>` | print events, one line each | 0 |
| `slaterun ui [--port 7878]` | serve the viewer on `127.0.0.1` | – |

All commands take `--db <path>`, default `slaterun.db` in the current directory.

## 14. UI
- **Pages:** a single HTML page with a run list, an event table and a live tail. A static design reference lives at [ui-mockup.html](ui-mockup.html) — same markup, CSS and class names as the live page, with fixture data instead of a backend; keep both in lockstep.
- **API:**
  - `GET /api/runs`
  - `GET /api/runs/{id}/events`
  - `GET /api/runs/{id}/stream` (SSE; polls the database by `seq` every 200 ms; each message is a JSON array of new events)
  - `GET /api/runs/{id}/budget` → `{usd, steps}`, the run's configured budget limits (either may be `null`), parsed from its stored config text.
  - `GET /api/runs/{id}/audit` → `{clean, repeated, failures, completion, summary}`, the read-only audit report (§17) rendered in an Audit card above Events.
  - `GET /api/runs/{id}/diff/{other}` → `DiffReport` comparing shared prefix, board/effect changes, tokens, cost and duration, rendered in a Diff card via the topbar "Compare run…" selector.
- **Rendering:**
  - Sidebar: a searchable run list (filters client-side on run ID and status), each row with a status LED (pulsing while `running`; `interrupted` shares the stopped color), relative time from `started_ms`, and a `replay` tag when `replay_of` is set or a `resume` tag when `resumed_from` is set.
  - Overview: four stat cards — Cost (vs. `budget.usd`), Steps (vs. `budget.steps`, from `wake` events), Duration (last event's `ts_ms` minus the first), Agents (distinct non-`run` agents seen). A card's ratio bar only appears when that budget limit is set.
  - A filter chip per event kind, with a live count, toggles that kind's rows on and off; "All"/"None" link-buttons reset them. An event search box (`/` to focus) filters on kind, agent and payload text, client-side.
  - The event list is an accordion: each row shows seq, elapsed time, kind, agent and a one-line payload preview; clicking it expands a syntax-highlighted JSON body with a Copy button. Payload text is built with `textContent` or `Node.append(string)` only — both produce plain text nodes, never parsed as markup — because model output is untrusted. Syntax highlighting is done by inserting colored `<span>`s around regex-matched tokens via the same DOM-only construction, never by parsing the JSON text as HTML.
  - A light/dark theme toggle persists a per-viewer override in `localStorage`, read before first paint to avoid a flash; it defaults to `prefers-color-scheme` when no override is stored.
  - `wake` rows show who woke whom. `cost` rows feed the running spend total.
- **Styling:** hand-rolled CSS using `light-dark()`, `:has()` and `color-mix()` (no utility framework), plus Google Fonts for Inter (UI chrome) and JetBrains Mono (IDs, kinds, JSON). The font link is loaded over the network and negotiates by user agent, so it has nothing to pin with Subresource Integrity; it is Google's own CDN. Offline, the page still renders and functions (semantic HTML, text-node-only content) with the system font stack instead.

## 15. Security and Sandbox
- **OS sandbox (`src/sandbox.rs`).** Enabled by default (`fs: workspace-write, net: deny`) for `shell`, functions, script participants and MCP servers, with optional per-agent overrides:
  - **Environment scrubbing:** clears inherited env vars, forwarding only a safe baseline (`PATH`, `HOME`, `TMPDIR`, locale/terminal vars) plus variable names explicitly listed in `sandbox.env`, keeping provider API keys out of child processes.
  - **macOS:** Seatbelt profile via `/usr/bin/sandbox-exec` restricting `file-write*` (to workspace, system temp dirs and `sandbox.writable` in `workspace-write`, or `/dev/null` only in `read-only`) and outbound `network*`.
  - **Linux:** `PR_SET_NO_NEW_PRIVS` + Landlock (`ABI v1+`) for filesystem confinement + seccomp-bpf blocking `AF_INET`/`AF_INET6` sockets when `net: deny`.
- **`fs` scoping** blocks absolute paths, `..` and symlinks escaping the project directory, and denies `write_file` when `sandbox.fs` is `read-only`.
- **Domain-level egress allowlist** (loopback proxy) remains planned for v2 (§16).
- **The UI** binds to localhost only and has no authentication. It does reach out to Google Fonts for its typefaces (§14); no run or event data is sent there.

## 17. Audit
`slaterun audit <run>` reads one run's events and its stored config. It spends nothing and calls nothing outside.
- **Repeated work** (informational, never fails): `tool.call` and `script.run` effect keys seen more than once, with the agents involved. In a resumed run, repeats of keys first seen before the resume point are marked `(N after resume)`. The resume point is the number of effects the original run recorded.
- **Unresolved failures** (exit 1):
  - `board.reject` with no later `board.write` of that kind by the same agent;
  - `script.error` with no later successful `script.run` by that participant;
  - a failed `tool.call` with no later successful call of the same tool by the same agent (`denied by` results count as denials, not failures);
  - `step.max_turns`.
- **Completion** (exit 1 unless `ok`): `done` is verified only when the last `until` entry was written by a script participant. A model-written one is `unverified`. `quiet` with an `until` kind means it was never written. `budget`, `loop`, `interrupted` and `error` print the stop reason. A run with no `run.end` is reported as crashed or still running.
- **Footer:** rule outcomes (entries from script participants, approval denials) against agent problems (rejects, tool errors, `max_turns`, loops).

## 16. Deltas after v0
| Version | Change | Where it lands |
|---|---|---|
| v1 | parallel scheduler, staggered wakes, recorded interleaving | scheduler queue becomes a set of tasks; wake order is recorded as events |
| v1 | escrow budgets | `Budget` per entry lineage instead of per run |
| v1 | fork from event N | replay to N, then switch `Effects` to live |
| v1 | processors | wrap `Effects::run` with before/after hooks; each edit is an event |
| v1 | caching layers | tool cache and single-flight inside `Effects`; message dedup in the log |
| v1 | multi-parent events | `parent` becomes `parents[]`; the hash covers all parents |
| v2 | breakpoints | the predicate is checked before `Log::append`; a pause blocks the writer |
| v2 | diff, `slaterun test`, `--tools recorded` | built on `Recorded`, plus Myers alignment over IDs |
| v2 | trust labels | a `labels` field on events, propagated along parents |
| v2 | sandbox, egress proxy | inside `script::run_cmd` and the shell tool |
| v2 | OTel export | a reader over the event table |
