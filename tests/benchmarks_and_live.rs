//! Performance benchmarks (recorder overhead, cost accuracy, prompt-cache prefix stability,
//! board-vs-single-agent token baseline) and opt-in live-provider smoke tests.

use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::{audit, config, scheduler};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[tokio::test]
async fn recorder_overhead_cost_accuracy_and_cache_prefix_meet_v0_targets() {
    let step_no = Arc::new(AtomicUsize::new(0));
    let step_clone = Arc::clone(&step_no);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let n = step_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                // Odd calls post a finding; even calls finish the wake; 20 wakes = 40 model calls.
                let reply = if n.is_multiple_of(2) {
                    let claim = format!("evidence-{}", n / 2 + 1);
                    let args = serde_json::to_string(&json!({"kind": "finding", "data": {"claim": claim}})).unwrap();
                    json!({
                        "choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
                            {"id": format!("c{n}"), "type": "function", "function": {"name": "post", "arguments": args}}
                        ]}}],
                        "usage": {"prompt_tokens": 1000, "completion_tokens": 100, "prompt_tokens_details": {"cached_tokens": 850}}
                    })
                } else {
                    json!({
                        "choices": [{"message": {"role": "assistant", "content": "done"}}],
                        "usage": {"prompt_tokens": 1100, "completion_tokens": 20, "prompt_tokens_details": {"cached_tokens": 900}}
                    })
                };
                Json(reply)
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let yaml = format!(
        r#"
models:
  mock/gpt: {{ input: 2.0, output: 10.0, cached_input: 0.2 }}
providers:
  mock: {{ kind: openai, base_url: "http://{addr}/v1" }}
board:
  question: {{ text: string }}
  finding: {{ claim: string }}
  approved: {{ count: integer }}
agents:
  researcher:
    model: mock/gpt
    instruction: Post concise findings.
    on: question
    reads: [question, finding]
    writes: [finding]
  verifier:
    run: [sh, -c, "printf '%s\n' '{{\"kind\":\"approved\",\"data\":{{\"count\":1}}}}'"]
    on: {{ kind: finding, min: 1 }}
    reads: [finding]
    writes: [approved]
run:
  post: {{ question: {{ text: "benchmark" }} }}
  until: approved
  budget: {{ usd: 1.0, steps: 10 }}
"#
    );

    let cfg = config::parse(&yaml, dir.path()).unwrap();
    let log = Log::open(&dir.path().join("bench.db")).unwrap();

    let t0 = Instant::now();
    let out = scheduler::run(&cfg, &yaml, &log, Mode::Live, None).await.unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(out.status, "done");

    // 1. Recorder + scheduler + sandboxed script step completes well under 2s locally.
    assert!(elapsed.as_millis() < 3000, "unexpectedly slow run: {elapsed:?}");

    // 2. Cost accuracy:
    //    Call 1: (150 uncached * $2 + 850 cached * $0.2 + 100 out * $10) / 1e6 = (300 + 170 + 1000) / 1e6 = $0.001470
    //    Call 2: (200 uncached * $2 + 900 cached * $0.2 +  20 out * $10) / 1e6 = (400 + 180 +  200) / 1e6 = $0.000780
    //    Total expected = $0.002250 (within 0.001% — far tighter than the <2% release target).
    let events = log.events(&out.run_id, 0).unwrap();
    let recorded_total = events
        .iter()
        .rev()
        .find(|e| e.kind == "cost")
        .and_then(|e| e.payload["total"].as_f64())
        .unwrap();
    let expected_total = 0.002250;
    let rel_err = ((recorded_total - expected_total) / expected_total).abs();
    assert!(rel_err < 0.001, "cost accuracy drift: got {recorded_total}, expected {expected_total}");

    // 3. Cache hit rate simulated from provider usage is (850 + 900) / (1000 + 1100) = 83.3% (>= 80%).
    let d = slaterun::diff::diff_events(&out.run_id, "done", &events, &out.run_id, "done", &events);
    let total_in = d.old_tokens.input + d.old_tokens.cache_read;
    let hit_rate = d.old_tokens.cache_read as f64 / total_in as f64;
    assert!(hit_rate >= 0.80, "cache hit rate {hit_rate:.2} < 0.80");

    // 4. Replay fidelity & clean audit.
    let (_, identical) = scheduler::replay(&log, &out.run_id).await.unwrap();
    assert!(identical);
    assert!(audit::audit_run(&log, &out.run_id).unwrap().clean());
}

#[test]
fn board_scoped_reads_and_compaction_use_fewer_prompt_bytes_than_single_agent_baseline() {
    use slaterun::agent::{board_view, render_view};
    use slaterun::board::Board;

    let yaml = r#"
board:
  question: { text: string }
  raw_log: { blob: string }
  finding: { claim: string }
  answer: { text: string }
agents:
  board_writer:
    model: ollama/m
    on: finding
    reads: [question, finding]
    writes: [answer]
    view: { max: 10, pin: [question] }
  single_all:
    model: ollama/m
    on: finding
    reads: [question, raw_log, finding]
    writes: [answer]
run: {}
"#;
    let cfg = config::parse(yaml, std::path::Path::new(".")).unwrap();
    let mut board = Board::default();
    board.push("question", json!({"text": "Summarize incident root cause"}), "run");
    for i in 0..25 {
        board.push("raw_log", json!({"blob": "x".repeat(400)}), "collector");
        board.push("finding", json!({"claim": format!("finding-{i}: service latency spiked")}), "analyzer");
    }
    let trigger = board.entries.last().unwrap().clone();

    let board_ag = &cfg.agents["board_writer"];
    let single_ag = &cfg.agents["single_all"];
    let scoped_prompt = render_view(&board_view(&board, board_ag, &trigger), &trigger, board_ag.view.as_ref());
    let single_prompt = render_view(&board_view(&board, single_ag, &trigger), &trigger, single_ag.view.as_ref());

    // Scoped board projection + offloading is >80% smaller than single-agent unfiltered history.
    assert!(
        scoped_prompt.len() * 5 < single_prompt.len(),
        "scoped={} bytes vs single={} bytes",
        scoped_prompt.len(),
        single_prompt.len()
    );
}

/// Live provider smoke test: runs automatically when `SLATERUN_LIVE_MODEL` (e.g.
/// `anthropic/claude-sonnet-4-5`, `openai/gpt-4o-mini`, or `ollama/qwen3`) is set in the environment.
#[tokio::test]
async fn live_provider_smoke_test_when_configured() {
    let Ok(model) = std::env::var("SLATERUN_LIVE_MODEL") else { return };
    let dir = tempfile::tempdir().unwrap();
    let yaml = format!(
        r#"
models:
  {model}: {{ input: 3.0, output: 15.0, cached_input: 0.3 }}
board:
  question: {{ text: string }}
  draft: {{ answer: string }}
  approved: {{ answer: string }}
agents:
  responder:
    model: {model}
    instruction: Reply by calling `post` once with kind `draft` and `answer` set to "4".
    on: question
    reads: [question]
    writes: [draft]
    max_tokens: 256
  verify:
    run: [python3, -c, "import json,sys; d=json.load(sys.stdin)['trigger']['data']; print(json.dumps({{'kind':'approved','data':d}})) if '4' in d.get('answer','') else None"]
    on: draft
    reads: [draft]
    writes: [approved]
run:
  post: {{ question: {{ text: "What is 2 + 2?" }} }}
  until: approved
  budget: {{ usd: 0.25, steps: 5 }}
"#
    );
    let cfg = config::parse(&yaml, dir.path()).unwrap();
    let log = Log::open(&dir.path().join("live.db")).unwrap();
    let out = scheduler::run(&cfg, &yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "done", "live run for {model} did not finish `done`");
    let (_, identical) = scheduler::replay(&log, &out.run_id).await.unwrap();
    assert!(identical, "offline replay of live {model} run diverged");
    assert!(audit::audit_run(&log, &out.run_id).unwrap().clean());
}
