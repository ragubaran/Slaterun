use super::*;
use crate::effects::Mode;
use serde_json::json;

#[tokio::test]
async fn fixtures_freeze_replay_audit_and_run_with_recorded_tools() {
    let dir = tempfile::tempdir().unwrap();
    let fix_dir = dir.path().join("fixtures");
    let log = Log::open(&dir.path().join("t.db")).unwrap();

    // Empty run cannot be frozen.
    let empty_id = log.start_run("board: {q: {}}\nagents: {}\nrun: {}\n", None).unwrap();
    assert!(add_fixture(&log, &empty_id, &fix_dir, None).is_err());
    assert!(add_fixture(&log, "no-such-run", &fix_dir, None).is_err());

    // Build a verified run that calls `read_file` and finishes via a script participant.
    std::fs::write(dir.path().join("note.txt"), "cached-note").unwrap();
    let call_read = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"note.txt\"}"}}
    ]}}], "usage": {"prompt_tokens": 20, "completion_tokens": 5}});
    let post_draft = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c2", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"draft\",\"data\":{\"text\":\"v1\"}}"}}
    ]}}], "usage": {"prompt_tokens": 30, "completion_tokens": 10}});
    let done = json!({"choices": [{"message": {"role": "assistant", "content": "done"}}], "usage": {"prompt_tokens": 35, "completion_tokens": 2}});
    let resp_path = dir.path().join("r.jsonl");
    std::fs::write(&resp_path, format!("{call_read}\n{post_draft}\n{done}\n")).unwrap();

    let yaml = r#"
models:
  fake/m: { input: 1.0, output: 2.0 }
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  q: { text: string }
  draft: { text: string }
  approved: { text: string }
agents:
  writer:
    model: fake/m
    on: q
    writes: [draft]
    toolsets: [{ type: fs, approve: auto }]
  verify:
    run: [sh, -c, "printf '%s\n' '{\"kind\":\"approved\",\"data\":{\"text\":\"verified\"}}'"]
    on: draft
    writes: [approved]
run:
  post: { q: { text: "go" } }
  until: approved
  budget: { usd: 1.0 }
"#;
    let cfg = config::parse(yaml, dir.path()).unwrap();
    let out = scheduler::run(&cfg, yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "done");

    // Delete `note.txt` and `r.jsonl` to prove offline replay needs neither!
    std::fs::remove_file(dir.path().join("note.txt")).unwrap();
    std::fs::remove_file(&resp_path).unwrap();

    assert!(add_fixture(&log, &out.run_id, &fix_dir, Some("../bad")).is_err());
    let saved = add_fixture(&log, &out.run_id, &fix_dir, Some("verified_case.json")).unwrap();
    assert!(saved.ends_with("verified_case.json"));

    // 1. Offline suite passes with zero external files and clean audit.
    let res = run_suite(&fix_dir, None, false).await.unwrap();
    assert_eq!(res.len(), 1);
    assert!(res[0].passed, "{res:?}");

    // 2. `--tools-recorded` runs live model calls (posting a NEW draft `v2`) while serving `read_file("note.txt")`
    //    from the fixture even though `note.txt` was deleted from disk!
    let post_draft_v2 = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c2", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"draft\",\"data\":{\"text\":\"v2\"}}"}}
    ]}}], "usage": {"prompt_tokens": 30, "completion_tokens": 12}});
    std::fs::write(&resp_path, format!("{call_read}\n{post_draft_v2}\n{done}\n")).unwrap();
    let cfg_path = dir.path().join("upgraded.yaml");
    std::fs::write(&cfg_path, yaml.replace("writes: [draft]", "instruction: Improved prompt.\n    writes: [draft]")).unwrap();
    let res = run_suite(&fix_dir, Some(&cfg_path), false).await.unwrap();
    assert!(res[0].passed && res[0].detail.contains("tools-recorded"), "{res:?}");

    // 3. Unverified model-written `until` run fails `run_suite` by default, and passes with `allow_unverified: true`.
    let unverified_dir = dir.path().join("unverified");
    std::fs::write(&resp_path, format!("{post_draft}\n{done}\n")).unwrap();
    let unv_yaml = r#"
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  q: { text: string }
  draft: { text: string }
agents:
  writer: { model: fake/m, on: q, writes: [draft] }
run:
  post: { q: { text: "go" } }
  until: draft
"#;
    let unv_cfg = config::parse(unv_yaml, dir.path()).unwrap();
    let unv_out = scheduler::run(&unv_cfg, unv_yaml, &log, Mode::Live, None).await.unwrap();
    add_fixture(&log, &unv_out.run_id, &unverified_dir, Some("unv")).unwrap();
    let strict = run_suite(&unverified_dir, None, false).await.unwrap();
    assert!(!strict[0].passed && strict[0].detail.contains("unverified"), "{strict:?}");
    let relaxed = run_suite(&unverified_dir, None, true).await.unwrap();
    assert!(relaxed[0].passed, "{relaxed:?}");

    // Tampered expected_status / expected_head / audit failure branches in both offline and tools-recorded modes.
    let unv_path = unverified_dir.join("unv.json");
    let mut tampered: Fixture = serde_json::from_str(&std::fs::read_to_string(&unv_path).unwrap()).unwrap();
    tampered.expected_status = "quiet".into();
    tampered.expected_head = Some("0000".into());
    std::fs::write(&unv_path, serde_json::to_string(&tampered).unwrap()).unwrap();
    let bad_offline = run_suite(&unverified_dir, None, false).await.unwrap();
    assert!(!bad_offline[0].passed && bad_offline[0].detail.contains("status") && bad_offline[0].detail.contains("head"));

    std::fs::write(&resp_path, format!("{post_draft}\n{done}\n")).unwrap();
    let unv_cfg_path = dir.path().join("unv.yaml");
    std::fs::write(&unv_cfg_path, unv_yaml).unwrap();
    let bad_tr = run_suite(&unverified_dir, Some(&unv_cfg_path), false).await.unwrap();
    assert!(!bad_tr[0].passed && bad_tr[0].detail.contains("status") && bad_tr[0].detail.contains("unverified"));

    // Fixture with an unresolved `board.reject` exercises `audit_problems` failure mapping; missing dir & bad JSON error cleanly.
    assert!(run_suite(&dir.path().join("no_such_dir"), None, false).await.is_err());
    let bad_json_dir = dir.path().join("bad_json");
    std::fs::create_dir_all(&bad_json_dir).unwrap();
    std::fs::write(bad_json_dir.join("broken.json"), "{not-json").unwrap();
    assert!(run_suite(&bad_json_dir, None, false).await.is_err());

    let rep = audit::Report {
        failures: vec!["seq 3: board.reject".into()],
        completion: Some("incomplete".into()),
        ..Default::default()
    };
    assert_eq!(audit_problems(&rep).len(), 2);

    let empty_dir = dir.path().join("empty_suite");
    std::fs::create_dir_all(&empty_dir).unwrap();
    assert!(run_suite(&empty_dir, None, false).await.is_err());
}

#[test]
fn fixture_names_that_would_write_a_hidden_or_empty_file_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let fix_dir = dir.path().join("fixtures");
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let run = log.start_run("board: {q: {}}\nagents: {}\nrun: {}\n", None).unwrap();
    log.append(&run, "run.start", None, json!({})).unwrap();
    for bad in [".json", ".", ".hidden", "a/b", "..", " "] {
        assert!(add_fixture(&log, &run, &fix_dir, Some(bad)).is_err(), "{bad}");
    }
    assert!(!fix_dir.exists(), "a rejected name must not create anything");
    assert!(add_fixture(&log, &run, &fix_dir, Some("ok")).unwrap().ends_with("ok.json"));
}
