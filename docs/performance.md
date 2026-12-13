# Slaterun: Performance

_Status: design targets, 2026-10-12. Nothing is built or measured yet. Every number below is labelled as a **target**, a **provider price**, a **reported** figure from someone else, or an **illustrative** calculation._

See [product.md](product.md) for the design this document refers to.

## Where time and money go
- **Model calls** take seconds each and make up nearly all of the cost.
- **Tools** take milliseconds to seconds.
- **The runtime itself** should take milliseconds per run.

Performance work therefore means two things: fewer, cheaper, cached model calls, and keeping the recorder out of the way.

Rust's gains are startup time, memory use and a single binary. Rust does not make agents faster at the model step; a Python framework calling the same model waits just as long.

## Targets
| Metric | Target | How it's checked |
|---|---|---|
| Startup to first model request | < 100 ms, cold, UI off | `time` on a fixture with a stub provider |
| Binary size | < 30 MB | release build in CI |
| Runtime share of a live run | < 5% of wall time | replay time ÷ live time for the same run |
| Memory added by the recorder | < 50 MB RSS | peak RSS in CI replay |
| Hash plus append per event | ≤ 100 µs | micro-benchmark. For comparison, about 48 µs for hashing alone is **reported** (Agent Flight Recorder preprint) |
| Replay speed | 1,000 events in < 1 s, with zero outbound calls | CI replay of fixtures |
| UI live latency | event visible < 250 ms after commit | timestamp diff in the UI test |
| Provider cache hit rate | ≥ 80% of input tokens in a steady loop | `cached_tokens` / `cache_read_input_tokens` |
| Cost accuracy | recorded cost within 2% of the provider bill | nightly live run against usage reports |
| Budget overrun | zero, given correct prices | reservation is pessimistic (see below) |

## Cost levers
Ordered by expected saving.

1. **Provider prompt cache.**
   - Prompts use a stable-prefix layout, append-only board views, and `prompt_cache_key`. Details are in the Caching section of [product.md](product.md).
   - In a steady loop, about 75–80% of total cost is saved (illustrative; see the table below).
2. **Replay, fork and tests from the effect log.**
   - Recorded responses are served locally, so 100% of model cost is removed for the replayed part of a run.
   - Debugging a failure from step 15 of a run costs only the steps after 15.
3. **Scripts for deterministic steps.** Validation, formatting and test runs done as script participants cost nothing in model fees and give exact results.
4. **Board views (`reads`).** Each agent sees only the entry kinds it needs, not the whole board, so prompts stay small as the board grows.
4. **Compaction instead of a sliding window.**
   - A sliding window changes the prompt prefix on every step and destroys the cache.
   - Collapsing old entries into an index, a whole block at a time, breaks the prefix once per block. Collapsed entries stay one `read_entry` call away, so nothing is lost to a summary.
5. **Per-agent model and effort.** Simple agents run on a small model or at low effort. Only agents that need it get the expensive setting.
6. **Tool result cache and single-flight.** Read-only tools are cached within a run, and identical in-flight calls are merged into one. This means fewer external calls and fewer rate-limit hits.
7. **Budget `downgrade`.**
   - Switching to a cheaper model saves money, but caches are per model, so the switch starts cold.
   - The downgrade estimate includes one cache write of the prefix. It only switches when the remaining work outweighs that write.

Skipped:
- **Provider batch APIs:** multi-turn agents don't fit 12–72 hour batches, and replay is already free.
- **Semantic caching:** a near match returns a wrong answer.

## Latency levers
- **Concurrency.** Agents woken by different entries run in parallel on tokio. A per-provider concurrency limit and `retry-after` handling on 429 keep this within rate limits.
- **Staggered same-agent wakes.** When one agent wakes several times at once, the extra wakes wait for the first one's first token so they can read its cache entry. This costs one time-to-first-token of delay and saves full-price prefixes on the rest. Config: `stagger: auto | off`.
- **Streaming.** Every model call streams, and the UI shows tokens as they arrive.
- **Prompt cache.** A cached prefix also reduces time to first token. OpenAI cites up to 80% lower latency for prompts over 10k tokens (**reported**, older cookbook figure).
- **Pre-warming** (Anthropic `max_tokens: 0`) is off by default. Agent steps less than 5 minutes apart keep the cache warm on their own. Interactive use can turn it on later.

## Recorder design for low overhead
- **Single writer.**
  - v0 appends on the run task itself, which is fine while steps are sequential.
  - v1 moves appends to one writer task fed by a channel. Parallel agents then never block on disk, except under the durability rule below.
- **SQLite in WAL mode** with group commit every few milliseconds.
- **Durability rule:** a model response or tool result is committed before the agent consumes it. A crash then never loses a response that was already paid for, and replay stays exact. Budget decisions and board writes follow the same rule.
- **Streaming token deltas are not stored one by one.** They go to the UI live; only the final message is persisted. This is the largest single saving in write volume.
- **BLAKE3** over canonical bytes, computed once per event. It is SIMD-accelerated.
- **Message-level dedup plus zstd** on blobs. A request is stored as a list of message hashes.
- **UI:**
  - v0: the separate `slaterun ui` process polls SQLite by `seq` every 200 ms. WAL allows this read while a run writes.
  - v1: an in-memory broadcast feeds the UI when it runs inside `slaterun run`.

## Storage growth
Agents resend their whole growing context on every step. Dedup stores each message once, so the log grows linearly with the run instead of quadratically.

Illustrative 20-step run (10k-token fixed prefix, 2k tokens added per step, about 4 bytes per token):
- **Stored per request:** 620k tokens, about 2.5 MB of text.
- **With message-level dedup:** about 50k tokens, about 200 KB before compression.

## Illustrative run costs
Assumptions:
- a 20-step agent, 10k-token fixed prefix, 2k tokens added per step, 500 output tokens per step
- 5-minute cache
- **provider prices** for Claude as of 2026-10-06: cache writes cost 1.25× input, reads as listed

| Model | Price per 1M tokens (input / output / cache read) | No cache | With cache | Saving |
|---|---|---|---|---|
| Claude Opus 5.5 | $4 / $20 / $0.20 | $2.68 | $0.56 | 79% |
| Claude Sonnet 5.5 | $2 / $10 / $0.20 | $1.34 | $0.34 | 75% |
| Replay of either | | $0 | $0 | 100% |

How the numbers come out:
- **Without a cache,** the run sends 620k input tokens at full price.
- **With a cache,** it writes about 50k tokens and reads 570k.
- **Output** (10k tokens) costs the same in both cases. It is why the total saving is lower than the roughly 80–85% saving on input.

## Budget accounting
1. **Before each call,** reserve the uncached input price plus `max_tokens` at the output price.
2. **After the call,** settle at the real price, with cache reads and writes priced separately, and release the rest of the reservation.
3. **Consequences:**
   - Caching can only make a run cheaper than planned.
   - Parallel calls each hold their own reservation, so together they can't overshoot.
   - The remaining risk is a wrong price table, which the cost-accuracy target catches.

## Benchmarks to build in v1
No new command. These use `slaterun test` and standard tools.
- **Fixtures:** three recorded runs: a single agent, a 20-step loop, and a four-agent board. CI replays each one and checks that it makes zero outbound calls, records wall time and peak RSS, and reaches the same root hash.
- **Nightly live run** (paid, opt-in): the same configs against each provider. It records cache hit rate and recorded versus billed cost.
- **Baseline:** the same task run by one plain agent. Compare tokens, cost and success rate, to show the board design pays for itself.

## Limits
- Rust does not make the model faster.
- Staggering trades a little latency for cost. Set `stagger: off` when latency matters more.
- Cache gains need prompts above the provider minimum (512–4096 tokens on Claude, 1024 on OpenAI) and steps that start within the cache lifetime. Short agents gain nothing.
- OpenAI's cache discount was not confirmed on an official page. Fireworks' discount varies by model.
- The 48 µs hashing figure comes from a preprint. Measure our own.
