use super::*;
use crate::config::parse;
use std::path::Path;

#[test]
fn view_compaction_collapses_in_blocks_keeps_pinned_and_reads_entries() {
    let yaml = r#"
board:
  question: { text: string }
  finding: { claim: string }
  secret: { note: string }
  answer: { text: string }
agents:
  writer:
    model: ollama/m
    on: finding
    reads: [question, finding]
    writes: [answer]
    view: { max: 40, pin: [question] }
run: {}
"#;
    let cfg = parse(yaml, Path::new(".")).unwrap();
    let agent = &cfg.agents["writer"];
    let mut board = Board::default();
    board.push("question", json!({"text": "what?"}), "run");
    board.push("secret", json!({"note": "hidden"}), "run");
    let mut last = board.push("finding", json!({"claim": "f1"}), "r");
    for i in 2..=50 {
        last = board.push("finding", json!({"claim": format!("f{i}")}), "r");
    }

    // 50 unpinned findings + 1 pinned question with max: 40 -> collapse oldest 20 findings, keep 30 + pinned question.
    let view = board_view(&board, agent, &last);
    let rendered = render_view(&view, &last, agent.view.as_ref());
    assert!(rendered.contains("[#1 question by run]"), "{rendered}");
    assert!(rendered.contains("[#3-#22 collapsed: 20 finding. Call read_entry to see one.]"), "{rendered}");
    assert!(!rendered.contains("\"claim\":\"f20\""), "{rendered}");
    assert!(rendered.contains("[#23 finding by r]"), "{rendered}");
    assert!(rendered.contains("[#52 finding by r]"), "{rendered}");

    // read_entry returns a collapsed entry.
    let (out, err) = read_entry(&board, agent, &last, &json!({"n": 3}));
    assert!(!err);
    assert!(out.contains("[#3 finding by r]") && out.contains("f1"));

    // read_entry refuses a kind outside `reads`.
    let (out, err) = read_entry(&board, agent, &last, &json!({"n": 2}));
    assert!(err);
    assert!(out.contains("may not read kind `secret`"));

    // read_entry tool is offered only when `view` is configured.
    let tools = crate::tools::build(&cfg, agent, &[]).unwrap();
    assert!(tools.defs.iter().any(|d| d.name == "read_entry"));

    // Invalid and missing entry numbers return clear errors.
    let (out, err) = read_entry(&board, agent, &last, &json!({"n": 0}));
    assert!(err && out.contains("invalid entry number"));
    let (out, err) = read_entry(&board, agent, &last, &json!({"n": 999}));
    assert!(err && out.contains("not found"));
}

#[tokio::test]
async fn model_step_and_script_step_cover_turns_tools_rejects_budget_and_loops() {
    use crate::effects::Mode;

    let dir = tempfile::tempdir().unwrap();
    let resp_path = dir.path().join("r.jsonl");
    let call_think = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "think", "arguments": "{\"thought\":\"hmm\"}"}},
        {"id": "c2", "type": "function", "function": {"name": "read_entry", "arguments": "{\"n\":1}"}},
        {"id": "c3", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"secret\",\"data\":{\"note\":\"no\"}}"}},
        {"id": "c4", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\",\"data\":{}}"}},
        {"id": "c5", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\",\"data\":{\"claim\":\"ok\"}}"}}
    ]}}]});
    let finish_turn = json!({"choices": [{"message": {"role": "assistant", "content": "all done"}}]});
    let loop_turn = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "think", "arguments": "{\"thought\":\"loop\"}"}}
    ]}}]});
    std::fs::write(
        &resp_path,
        format!("{call_think}\n{finish_turn}\n{loop_turn}\n{loop_turn}\n"),
    )
    .unwrap();

    let yaml = r#"
models:
  fake/m: { input: 1.0, output: 1.0 }
providers:
  fake: { kind: script, responses: r.jsonl }
board:
  question: { text: string }
  finding: { claim: string }
  secret: { note: string }
agents:
  model_ag:
    model: fake/m
    instruction: Research carefully.
    on: question
    reads: [question, finding]
    writes: [finding]
    view: { max: 2, pin: [] }
    toolsets: [{ type: think }]
    max_turns: 2
    loop_threshold: 2
  max_turns_ag:
    model: fake/m
    on: question
    writes: [finding]
    toolsets: [{ type: think }]
    max_turns: 1
    loop_threshold: 5
  script_ok:
    run: [sh, -c, "printf '%s\n' 'not-json' '{\"kind\":\"finding\",\"data\":{\"claim\":\"from-script\"}}'"]
    on: question
    writes: [finding]
    loop_threshold: 2
  script_fail:
    run: [sh, -c, "echo boom >&2; exit 2"]
    on: question
    writes: [finding]
run:
  budget: { usd: 10.0 }
"#;
    let cfg = parse(yaml, dir.path()).unwrap();
    assert!(system_prompt(&cfg, &cfg.agents["model_ag"]).starts_with("Research carefully.\n\nYou work on a shared board."));
    assert!(system_prompt(&cfg, &cfg.agents["max_turns_ag"]).starts_with("You work on a shared board."));

    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let run_id = log.start_run(yaml, None).unwrap();
    let providers = Providers::new(&cfg);
    let client = reqwest::Client::new();
    let mut mcp = Mcp::default();
    let mut ctx = Ctx {
        cfg: &cfg,
        log: &log,
        run_id: &run_id,
        providers: &providers,
        client: &client,
        mcp: &mut mcp,
        effects: Effects::new(Mode::Live),
        budget: Budget::new(&cfg.run.budget),
        loops: LoopDetector::default(),
        board: Board::default(),
    };
    let trigger = ctx.board.push("question", json!({"text": "q1"}), "run");
    let tools = crate::tools::build(&cfg, &cfg.agents["model_ag"], &[]).unwrap();

    // 1. Model step runs think, read_entry, rejected posts, accepted post, then finishes on turn 2.
    let end = model_step(&mut ctx, "model_ag", &cfg.agents["model_ag"], &tools, &trigger).await.unwrap();
    assert_eq!(end, StepEnd::Done);
    assert_eq!(ctx.board.entries.len(), 2);

    // 2. Max-turns stop appends `step.max_turns` when `max_turns: 1` runs out with tool calls remaining.
    let tools_mt = crate::tools::build(&cfg, &cfg.agents["max_turns_ag"], &[]).unwrap();
    let end = model_step(&mut ctx, "max_turns_ag", &cfg.agents["max_turns_ag"], &tools_mt, &trigger).await.unwrap();
    assert_eq!(end, StepEnd::Done);
    assert!(log.events(&run_id, 0).unwrap().iter().any(|e| e.kind == "step.max_turns"));

    // 3. Budget exhaustion returns `StepEnd::Budget`.
    ctx.budget = Budget::new(&crate::config::BudgetCfg { usd: Some(0.0), steps: None });
    let end = model_step(&mut ctx, "model_ag", &cfg.agents["model_ag"], &tools, &trigger).await.unwrap();
    assert!(matches!(end, StepEnd::Budget(_)));
    ctx.budget = Budget::new(&cfg.run.budget);

    // 4. Script step records `board.reject` for invalid JSON lines, posts valid lines, and triggers `StepEnd::Loop` on repeat.
    let end = script_step(&mut ctx, "script_ok", &cfg.agents["script_ok"], &trigger).await.unwrap();
    assert_eq!(end, StepEnd::Done);
    let end = script_step(&mut ctx, "script_ok", &cfg.agents["script_ok"], &trigger).await.unwrap();
    assert!(matches!(end, StepEnd::Loop(_)));

    // 5. Failing script records `script.error` and returns `StepEnd::Done`.
    let end = script_step(&mut ctx, "script_fail", &cfg.agents["script_fail"], &trigger).await.unwrap();
    assert_eq!(end, StepEnd::Done);
    assert!(log.events(&run_id, 0).unwrap().iter().any(|e| e.kind == "script.error"));
}
