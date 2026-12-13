use super::*;
use serde_json::json;

#[tokio::test]
async fn cli_commands_succeed_and_report_diverged_and_audit_states() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cli.db");
    let cfg = dir.path().join("agent.yaml");
    std::fs::write(
        &cfg,
        r#"
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  q: { text: string }
  draft: { text: string }
  done: { text: string }
agents:
  drafter: { model: fake/m, on: q, writes: [draft] }
  verify: { run: [sh, -c, "printf '%s\n' '{\"kind\":\"done\",\"data\":{\"text\":\"ok\"}}'"], on: draft, writes: [done] }
run:
  post: { q: { text: "hi" } }
  until: done
  budget: { steps: 1 }
"#,
    )
    .unwrap();
    let post_draft = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"draft\",\"data\":{\"text\":\"d\"}}"}}
    ]}}]});
    let finish = json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}]});
    std::fs::write(dir.path().join("r.jsonl"), format!("{post_draft}\n{finish}\n")).unwrap();

    let invoke = |args: &[&str]| {
        let mut full = vec!["slaterun", "--db", db.to_str().unwrap()];
        full.extend_from_slice(args);
        Cli::try_parse_from(full).unwrap()
    };

    // Check
    assert_eq!(real_main(invoke(&["check", cfg.to_str().unwrap()])).await.unwrap(), ExitCode::SUCCESS);
    // Run hits `steps: 1` budget -> FAILURE exit code
    assert_eq!(real_main(invoke(&["run", cfg.to_str().unwrap()])).await.unwrap(), ExitCode::FAILURE);

    let log = Log::open(&db).unwrap();
    let first_id = log.runs().unwrap()[0].run_id.clone();

    // Audit on incomplete run -> FAILURE
    assert_eq!(real_main(invoke(&["audit", &first_id])).await.unwrap(), ExitCode::FAILURE);

    // Resume with steps: 5 -> verified by script -> SUCCESS
    let full_yaml = std::fs::read_to_string(&cfg).unwrap().replace("steps: 1", "steps: 5");
    std::fs::write(&cfg, full_yaml).unwrap();
    assert_eq!(real_main(invoke(&["resume", &first_id, cfg.to_str().unwrap()])).await.unwrap(), ExitCode::SUCCESS);

    let resumed_id = log.runs().unwrap().into_iter().find(|r| r.resumed_from.is_some()).unwrap().run_id;
    // Clean audit, identical replay, runs, show
    assert_eq!(real_main(invoke(&["audit", &resumed_id])).await.unwrap(), ExitCode::SUCCESS);
    assert_eq!(real_main(invoke(&["replay", &resumed_id])).await.unwrap(), ExitCode::SUCCESS);
    assert_eq!(real_main(invoke(&["runs"])).await.unwrap(), ExitCode::SUCCESS);
    assert_eq!(real_main(invoke(&["show", &resumed_id])).await.unwrap(), ExitCode::SUCCESS);

    // Tamper head in DB so `replay` exercises the `diverged` branch -> FAILURE
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE runs SET head = 'deadbeef' WHERE run_id = ?1", [&resumed_id])
        .unwrap();
    assert_eq!(real_main(invoke(&["replay", &resumed_id])).await.unwrap(), ExitCode::FAILURE);
}
