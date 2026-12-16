use super::*;
use crate::config::parse;
use serde_json::{Value, json};
use std::path::Path;

const CFG: &str = r#"
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
agents:
  researcher: { model: ollama/m, on: question, writes: [finding] }
  writer: { model: ollama/m, on: finding, writes: [answer] }
  verify: { run: [./v], on: answer, writes: [answer] }
run:
  until: answer
"#;

fn ev(kind: &str, agent: Option<&str>, payload: Value) -> Event {
    let agent = agent.map(str::to_string);
    Event { seq: 0, id: String::new(), parent: None, kind: kind.into(), agent, payload, ts_ms: 0 }
}

fn tool(agent: &str, key: &str, name: &str, is_error: bool, output: &str) -> Event {
    let result = json!({"output": output, "is_error": is_error, "approved_by": "policy"});
    ev("tool.call", Some(agent), json!({"effect_key": key, "request": {"tool": name, "args": {"path": "a"}}, "result": result}))
}

fn write(by: &str, n: u64, kind: &str) -> Event {
    ev("board.write", Some(by), json!({"n": n, "kind": kind, "data": {}, "by": by}))
}

fn end(status: &str) -> Event {
    ev("run.end", None, json!({"status": status, "error": null}))
}

/// Gives events their 1-based seq, as the log does.
fn numbered(mut events: Vec<Event>) -> Vec<Event> {
    for (i, e) in events.iter_mut().enumerate() {
        e.seq = i as i64 + 1;
    }
    events
}

fn cfg() -> Config {
    parse(CFG, Path::new(".")).unwrap()
}

#[test]
fn flags_repeated_work_an_unresolved_reject_and_a_model_written_finish() {
    let events = numbered(vec![
        tool("researcher", "k1", "read_file", false, "text"),
        tool("researcher", "k1", "read_file", false, "text"),
        ev("board.reject", Some("researcher"), json!({"kind": "finding", "data": {}, "why": "field `claim` missing"})),
        write("writer", 1, "answer"),
        end("done"),
    ]);
    let r = audit(&cfg(), &events, None);
    assert_eq!(r.repeated, [r#"tool.call read_file {"path":"a"} x2 by researcher"#]);
    assert_eq!(r.failures, ["seq 3: board.reject `finding` by researcher: field `claim` missing"]);
    assert_eq!(r.completion.as_deref(), Some("done, but `answer` was written by model agent `writer` (unverified)"));
    assert_eq!(r.summary, "rules: 0 entries from scripts, 0 denials | agent: 1 rejects, 0 tool errors, 0 max_turns, 0 loops");
}

#[test]
fn fixed_failures_and_a_script_verdict_audit_clean() {
    let events = numbered(vec![
        ev("board.reject", Some("researcher"), json!({"kind": "finding", "data": {}, "why": "x"})),
        tool("researcher", "k1", "read_file", true, "read failed"),
        tool("researcher", "k2", "read_file", false, "text"),
        tool("researcher", "k3", "shell", true, "denied by policy"),
        write("researcher", 1, "finding"),
        ev("script.error", Some("verify"), json!({"output": "boom"})),
        ev("script.run", Some("verify"), json!({"effect_key": "k4", "request": {}, "result": {"output": "", "is_error": false}})),
        write("verify", 2, "answer"),
        end("done"),
    ]);
    let r = audit(&cfg(), &events, None);
    assert_eq!((r.failures.len(), r.completion.clone()), (0, None), "{r:?}");
    assert_eq!(r.summary, "rules: 1 entries from scripts, 1 denials | agent: 1 rejects, 1 tool errors, 0 max_turns, 0 loops");
}

#[test]
fn marks_work_redone_after_a_resume_and_reports_why_a_run_stopped() {
    let events = numbered(vec![
        tool("researcher", "k1", "read_file", false, "text"),
        tool("researcher", "k1", "read_file", false, "text"),
        ev("step.max_turns", Some("researcher"), json!({"max_turns": 20})),
        ev("run.stop", None, json!({"reason": "steps 1 reached"})),
        end("budget"),
    ]);
    let r = audit(&cfg(), &events, Some(1));
    assert_eq!(r.repeated, [r#"tool.call read_file {"path":"a"} x2 by researcher (1 after resume)"#]);
    assert_eq!(r.failures, ["seq 3: step.max_turns: researcher stopped after 20 turns"]);
    assert_eq!(r.completion.as_deref(), Some("incomplete: budget (steps 1 reached)"));
    let crashed = audit(&cfg(), &numbered(vec![write("researcher", 1, "finding")]), None);
    assert_eq!(crashed.completion.as_deref(), Some("incomplete: no run.end (crashed, or still running)"));
}
