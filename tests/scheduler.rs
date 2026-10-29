use slaterun::config;
use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::scheduler::{replay, run};
use serde_json::{Value, json};

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": null,
        "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 10}})
}

fn say(text: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 3}})
}

struct Fixture {
    dir: tempfile::TempDir,
    log: Log,
}

fn fixture(yaml: &str, responses: &[Value]) -> (Fixture, config::Config, String) {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<String> = responses.iter().map(Value::to_string).collect();
    std::fs::write(dir.path().join("responses.jsonl"), lines.join("\n")).unwrap();
    std::fs::write(dir.path().join("agent.yaml"), yaml).unwrap();
    let (cfg, text) = config::load(&dir.path().join("agent.yaml")).unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    (Fixture { dir, log }, cfg, text)
}

const RESEARCH: &str = r#"
providers:
  fake: { kind: script, responses: responses.jsonl }
board:
  question: { text: string }
  finding: { claim: string, source: string }
  answer: { text: string }
agents:
  researcher:
    model: fake/m
    on: question
    reads: [question]
    writes: [finding]
  writer:
    model: fake/m
    on: { kind: finding, min: 1 }
    reads: [question, finding]
    writes: [answer]
run:
  post: { question: { text: "Is Rust fast?" } }
  until: answer
"#;

fn research_responses() -> Vec<Value> {
    vec![
        call("c1", "post", json!({"kind": "finding", "data": {"claim": "Rust is fast", "source": "bench"}})),
        say("done"),
        call("c2", "post", json!({"kind": "answer", "data": {"text": "Yes (bench)"}})),
        say("done"),
    ]
}

#[tokio::test]
async fn research_run_finishes_and_replays_identically_without_responses() {
    let (fx, cfg, text) = fixture(RESEARCH, &research_responses());
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "done");
    let events = fx.log.events(&out.run_id, 0).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "run.start", "board.write", "wake", "model.call", "cost", "board.write", "model.call", "cost",
            "wake", "model.call", "cost", "board.write", "model.call", "cost", "run.end"
        ]
    );
    let prompt = events[3].payload["request"]["body"]["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("[#1 question by run] {\"text\":\"Is Rust fast?\"}"), "{prompt}");
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains(fx.dir.path().to_str().unwrap()), "absolute paths leaked into events");
    std::fs::remove_file(fx.dir.path().join("responses.jsonl")).unwrap();
    let (rep, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical, "replay {:?} vs original {:?}", rep.head, out.head);
    assert_eq!(rep.status, "done");
}

#[tokio::test]
async fn replay_detects_divergence_when_a_recorded_result_is_tampered_with() {
    let (fx, cfg, text) = fixture(RESEARCH, &research_responses());
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "done");

    // Tamper with the final model.call's recorded reply text. Nothing downstream consumes it
    // (the agent is already done), so replay still completes - but with a different head.
    let raw = rusqlite::Connection::open(fx.dir.path().join("t.db")).unwrap();
    let (seq, payload): (i64, String) = raw
        .query_row(
            "SELECT seq, payload FROM events WHERE run_id = ?1 AND kind = 'model.call' ORDER BY seq DESC LIMIT 1",
            [&out.run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(payload.contains(r#""content":"done""#), "{payload}");
    let tampered = payload.replace(r#""content":"done""#, r#""content":"tampered""#);
    raw.execute("UPDATE events SET payload = ?1 WHERE run_id = ?2 AND seq = ?3", (tampered, &out.run_id, seq)).unwrap();

    let (rep, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert_eq!(rep.status, "done");
    assert!(!identical, "replay with a tampered result must not report identical heads");
}

#[tokio::test]
async fn malformed_tool_arguments_are_rejected_and_the_run_continues() {
    let mut bad = call("c1", "post", json!({}));
    bad["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] = json!("{not json");
    let (fx, cfg, text) = fixture(RESEARCH, &[bad, say("gave up")]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "quiet");
    let rejects = fx.log.events(&out.run_id, 0).unwrap().into_iter().filter(|e| e.kind == "board.reject").count();
    assert_eq!(rejects, 1);
}

#[tokio::test]
async fn budget_stops_before_an_unaffordable_call() {
    let yaml = RESEARCH
        .replace("providers:", "models:\n  fake/m: { input: 1000.0, output: 1000.0 }\nproviders:")
        .replace("  until: answer", "  until: answer\n  budget: { usd: 0.5 }");
    let (fx, cfg, text) = fixture(&yaml, &research_responses());
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "budget");
    assert!(!fx.log.events(&out.run_id, 0).unwrap().iter().any(|e| e.kind == "model.call"));
}

#[tokio::test]
async fn repeated_identical_tool_calls_stop_the_run() {
    let yaml = RESEARCH.replace("    reads: [question]\n", "    reads: [question]\n    toolsets: [{ type: think }]\n");
    let think = || call("c1", "think", json!({"thought": "hmm"}));
    let (fx, cfg, text) = fixture(&yaml, &[think(), think(), think(), think()]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "loop");
    let (_, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical);
}

#[tokio::test]
async fn script_participants_write_entries_and_survive_timeouts() {
    let yaml = r#"
board:
  ticket: { text: string }
  label: { name: string }
  done: { ok: boolean }
agents:
  labeler:
    run: [sh, -c, "echo '{\"kind\":\"label\",\"data\":{\"name\":\"bug\"}}'"]
    on: ticket
    writes: [label]
  slow:
    run: [sh, -c, "sleep 5"]
    on: label
    writes: [done]
    timeout_secs: 1
run:
  post: { ticket: { text: "crash on start" } }
  until: done
"#;
    let (fx, cfg, text) = fixture(yaml, &[]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "quiet");
    let events = fx.log.events(&out.run_id, 0).unwrap();
    assert!(events.iter().any(|e| e.kind == "board.write" && e.payload["data"] == json!({"name": "bug"})));
    assert!(events.iter().any(|e| e.kind == "script.error" && e.payload["output"].as_str().unwrap().contains("timed out")));
    let (_, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical);
}
