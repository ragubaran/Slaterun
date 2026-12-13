use super::*;

#[tokio::test]
async fn run_replay_resume_and_error_paths_work_in_unit_tests() {
    let dir = tempfile::tempdir().unwrap();
    let resp_path = dir.path().join("r.jsonl");
    let post_finding = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\",\"data\":{\"claim\":\"c1\"}}"}}
    ]}}]});
    let done = json!({"choices": [{"message": {"role": "assistant", "content": "done"}}]});
    let post_answer = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c2", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"a1\"}}"}}
    ]}}]});
    std::fs::write(&resp_path, format!("{post_finding}\n{done}\n{post_answer}\n{done}\n")).unwrap();

    let yaml_step1 = r#"
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
agents:
  researcher: { model: fake/m, on: question, writes: [finding] }
  writer: { model: fake/m, on: finding, writes: [answer] }
run:
  post: { question: { text: "q" } }
  until: answer
  budget: { steps: 1 }
"#;
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let cfg1 = config::parse(yaml_step1, dir.path()).unwrap();
    let stopped = run(&cfg1, yaml_step1, &log, Mode::Live, None).await.unwrap();
    assert_eq!(stopped.status, "budget");

    // Resume serves step 1 from SQLite without reading `r.jsonl`, then reads `r.jsonl` when step 2 goes live.
    std::fs::write(&resp_path, format!("{post_answer}\n{done}\n")).unwrap();
    let yaml_full = yaml_step1.replace("steps: 1", "steps: 5");
    let cfg_full = config::parse(&yaml_full, dir.path()).unwrap();
    assert!(resume(&log, "no-such-run", &cfg_full, &yaml_full).await.is_err());
    let finished = resume(&log, &stopped.run_id, &cfg_full, &yaml_full).await.unwrap();
    assert_eq!(finished.status, "done");

    // Replay of the resumed run is identical, and missing runs return an error.
    assert!(replay(&log, "no-such-run").await.is_err());
    let (replayed, identical) = replay(&log, &finished.run_id).await.unwrap();
    assert!(identical && replayed.status == "done");

    // Quiet run (no matching triggers) and error run (script provider out of responses).
    let quiet_yaml = "board: { q: {} }\nagents: {}\nrun: { post: { q: {} } }\n";
    let quiet_cfg = config::parse(quiet_yaml, dir.path()).unwrap();
    let quiet_out = run(&quiet_cfg, quiet_yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(quiet_out.status, "quiet");

    let err_yaml = r#"
providers:
  fake: { kind: script, responses: missing.jsonl }
board: { q: {} }
agents:
  a: { model: fake/m, on: q, writes: [q] }
run: { post: { q: {} } }
"#;
    let err_cfg = config::parse(err_yaml, dir.path()).unwrap();
    let err_out = run(&err_cfg, err_yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(err_out.status, "error");

    // Loop stop and USD budget stop inside `drive`, plus MCP toolset listing in `drive`.
    let srv = dir.path().join("mcp_srv.py");
    std::fs::write(
        &srv,
        r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {
            "protocolVersion": msg["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "s", "version": "1"}
        }}), flush=True)
    elif m == "tools/list":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": []}}), flush=True)
"#,
    )
    .unwrap();
    let loop_resp = dir.path().join("loop.jsonl");
    let call_think = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "think", "arguments": "{\"thought\":\"same\"}"}}
    ]}}]});
    std::fs::write(&loop_resp, format!("{call_think}\n{call_think}\n")).unwrap();
    let loop_yaml = format!(
        "models:\n  fake/m: {{ input: 1000.0, output: 1000.0 }}\n\
         providers:\n  fake: {{ kind: script, responses: loop.jsonl }}\n\
         board: {{ q: {{}} }}\n\
         agents:\n  a:\n    model: fake/m\n    on: q\n    writes: [q]\n    loop_threshold: 2\n\
         \x20   toolsets: [{{ type: think }}, {{ type: mcp, command: python3, args: [\"{}\"], approve: auto }}]\n\
         run: {{ post: {{ q: {{}} }} }}\n",
        srv.display()
    );
    let loop_cfg = config::parse(&loop_yaml, dir.path()).unwrap();
    let loop_out = run(&loop_cfg, &loop_yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(loop_out.status, "loop");

    let usd_yaml = format!("{loop_yaml}  budget: {{ usd: 0.0001 }}\n").replace("run: { post: { q: {} } }\n", "run:\n  post: { q: {} }\n");
    let usd_cfg = config::parse(&usd_yaml, dir.path()).unwrap();
    let usd_out = run(&usd_cfg, &usd_yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(usd_out.status, "budget");
}

#[tokio::test]
async fn fork_at_mid_run_event_replays_prefix_and_runs_modified_downstream_agent_live() {
    let dir = tempfile::tempdir().unwrap();
    let resp_path = dir.path().join("r.jsonl");
    let post_finding = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\",\"data\":{\"claim\":\"c1\"}}"}}
    ]}}]});
    let done = json!({"choices": [{"message": {"role": "assistant", "content": "done"}}]});
    let post_old = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c2", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"old\"}}"}}
    ]}}]});
    let post_new = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c2", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"forked-new\"}}"}}
    ]}}]});
    std::fs::write(&resp_path, format!("{post_finding}\n{done}\n{post_old}\n{done}\n")).unwrap();

    let yaml = r#"
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
agents:
  researcher: { model: fake/m, on: question, writes: [finding] }
  writer: { model: fake/m, on: finding, writes: [answer] }
run:
  post: { question: { text: "q" } }
  until: answer
"#;
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let cfg = config::parse(yaml, dir.path()).unwrap();
    let orig = run(&cfg, yaml, &log, Mode::Live, None).await.unwrap();
    assert_eq!(orig.status, "done");

    // Find the sequence number right after `researcher` finished (second `cost` event, before `writer` woke).
    let events = log.events(&orig.run_id, 0).unwrap();
    let writer_wake_seq = events.iter().find(|e| e.kind == "wake" && e.agent.as_deref() == Some("writer")).unwrap().seq;
    let fork_point = writer_wake_seq - 1;

    assert!(fork(&log, &orig.run_id, -1, &cfg, yaml).await.is_err());
    assert!(fork(&log, &orig.run_id, 9999, &cfg, yaml).await.is_err());

    // Edit `writer` instruction and provide only `writer`'s live responses in `r.jsonl`.
    std::fs::write(&resp_path, format!("{post_new}\n{done}\n")).unwrap();
    let edited_yaml = yaml.replace("writer: { model: fake/m", "writer: { model: fake/m, instruction: Be concise");
    let edited_cfg = config::parse(&edited_yaml, dir.path()).unwrap();
    let forked = fork(&log, &orig.run_id, fork_point, &edited_cfg, &edited_yaml).await.unwrap();
    assert_eq!(forked.status, "done");

    let (info, _) = log.run(&forked.run_id).unwrap().unwrap();
    assert_eq!(info.resumed_from.as_deref(), Some(orig.run_id.as_str()));
    assert_eq!(info.fork_seq, Some(fork_point));

    // Also exercise `run_tools_recorded`.
    std::fs::write(&resp_path, format!("{post_finding}\n{done}\n{post_new}\n{done}\n")).unwrap();
    let tr = run_tools_recorded(&log, &orig.run_id, &edited_cfg, &edited_yaml).await.unwrap();
    assert_eq!(tr.status, "done");
}
