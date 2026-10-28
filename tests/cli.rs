use std::process::Command;

#[test]
fn check_run_replay_and_show_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("agent.yaml");
    std::fs::write(
        &cfg,
        r#"
providers:
  fake: { kind: script, responses: responses.jsonl }
board:
  question: { text: string }
  answer: { text: string }
agents:
  solo:
    model: fake/m
    on: question
    writes: [answer]
run:
  post: { question: { text: "hi" } }
  until: answer
"#,
    )
    .unwrap();
    let post = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"hello\"}}"}}]}}]});
    let done = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": "done"}}]});
    std::fs::write(dir.path().join("responses.jsonl"), format!("{post}\n{done}\n")).unwrap();
    let bin = env!("CARGO_BIN_EXE_slaterun");
    let db = dir.path().join("t.db");

    let check = Command::new(bin).arg("check").arg(&cfg).output().unwrap();
    assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
    let check_out = String::from_utf8_lossy(&check.stdout);
    assert!(check_out.contains("answer") && check_out.contains("no sandbox"), "{check_out}");

    let run = Command::new(bin).arg("--db").arg(&db).arg("run").arg(&cfg).output().unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(run.status.success(), "{stdout}{}", String::from_utf8_lossy(&run.stderr));
    assert!(stdout.trim_end().ends_with(": done"), "{stdout}");
    let run_id = stdout.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();

    let replay = Command::new(bin).arg("--db").arg(&db).args(["replay", &run_id]).output().unwrap();
    let replay_out = String::from_utf8_lossy(&replay.stdout).to_string();
    assert!(replay.status.success() && replay_out.starts_with("identical"), "{replay_out}");

    let show = Command::new(bin).arg("--db").arg(&db).args(["show", &run_id]).output().unwrap();
    assert!(String::from_utf8_lossy(&show.stdout).contains("board.write"));

    let runs = Command::new(bin).arg("--db").arg(&db).arg("runs").output().unwrap();
    assert!(String::from_utf8_lossy(&runs.stdout).contains("replay of"));

    let bad = Command::new(bin).arg("check").arg(dir.path().join("missing.yaml")).output().unwrap();
    assert!(!bad.status.success());
}
