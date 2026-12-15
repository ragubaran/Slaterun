use super::*;

#[tokio::test]
async fn live_records_and_replay_serves_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let r1 = log.start_run("c", None).unwrap();
    let mut live = Effects::new(Mode::Live);
    for n in [1, 2] {
        let (_, v) = live
            .run(&log, &r1, "tool.call", Some("a"), json!({"tool": "date"}), || async move {
                Ok::<Value, anyhow::Error>(json!({"n": n}))
            })
            .await
            .unwrap();
        assert_eq!(v, json!({"n": n}));
    }
    let rec = Recorded::from_events(&log.events(&r1, 0).unwrap());
    let r2 = log.start_run("c", Some(r1.as_str())).unwrap();
    let mut replay = Effects::new(Mode::Replay(rec));
    for n in [1, 2] {
        let (_, v) = replay
            .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
                Err::<Value, anyhow::Error>(anyhow!("replay must not run live effects"))
            })
            .await
            .unwrap();
        assert_eq!(v, json!({"n": n}));
    }
    let err = replay
        .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
            Ok::<Value, anyhow::Error>(json!(null))
        })
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("replay diverged"), "{err}");
    let head = |r: &str| log.run(r).unwrap().unwrap().0.head;
    assert_eq!(head(r1.as_str()), head(r2.as_str()));
}

async fn ok(v: Value) -> Result<Value> {
    Ok(v)
}

async fn never() -> Result<Value> {
    Err(anyhow!("this effect must be served from the record"))
}

/// A run with two recorded `tool.call` results, {"n": 1} and {"n": 2}, plus the log they live in.
async fn recorded_two() -> (tempfile::TempDir, Log, Recorded) {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let r = log.start_run("c", None).unwrap();
    let mut live = Effects::new(Mode::Live);
    for n in [1, 2] {
        live.run(&log, &r, "tool.call", None, json!({"n": n}), || ok(json!({"n": n}))).await.unwrap();
    }
    let rec = Recorded::from_events(&log.events(&r, 0).unwrap());
    (dir, log, rec)
}

#[tokio::test]
async fn resume_serves_every_recorded_result_then_runs_live() {
    let (_dir, log, rec) = recorded_two().await;
    let r = log.start_run("c", None).unwrap();
    let mut fx = Effects::new(Mode::Resume(rec));
    for n in [1, 2] {
        let (_, v) = fx.run(&log, &r, "tool.call", None, json!({"n": n}), never).await.unwrap();
        assert_eq!(v, json!({"n": n}));
    }
    let (_, v) = fx.run(&log, &r, "tool.call", None, json!({"n": 3}), || ok(json!("live"))).await.unwrap();
    assert_eq!(v, json!("live"));
}

#[tokio::test]
async fn resume_diverges_on_an_unrecorded_request_before_the_switch() {
    let (_dir, log, rec) = recorded_two().await;
    let r = log.start_run("c", None).unwrap();
    let mut fx = Effects::new(Mode::Resume(rec));
    let err = fx.run(&log, &r, "tool.call", None, json!({"n": 9}), || ok(json!("live"))).await.unwrap_err();
    assert!(err.to_string().starts_with("replay diverged"), "{err}");
}

#[tokio::test]
async fn resume_runs_mcp_list_live_and_checks_it_against_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let r1 = log.start_run("c", None).unwrap();
    let mut live = Effects::new(Mode::Live);
    live.run(&log, &r1, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo"]))).await.unwrap();
    live.run(&log, &r1, "tool.call", None, json!({"n": 1}), || ok(json!(1))).await.unwrap();
    let events = log.events(&r1, 0).unwrap();

    let r2 = log.start_run("c", None).unwrap();
    let mut same = Effects::new(Mode::Resume(Recorded::from_events(&events)));
    let (_, v) = same.run(&log, &r2, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo"]))).await.unwrap();
    assert_eq!(v, json!(["echo"]));
    let (_, v) = same.run(&log, &r2, "tool.call", None, json!({"n": 1}), never).await.unwrap();
    assert_eq!(v, json!(1), "the mcp.list check must use up its recorded result");

    let r3 = log.start_run("c", None).unwrap();
    let mut changed = Effects::new(Mode::Resume(Recorded::from_events(&events)));
    let err = changed
        .run(&log, &r3, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo", "new"])))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("MCP server changed"), "{err}");
}

#[tokio::test]
async fn tools_recorded_runs_models_live_and_serves_recorded_tools() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let r1 = log.start_run("c", None).unwrap();
    let mut live = Effects::new(Mode::Live);
    live.run(&log, &r1, "tool.call", Some("a"), json!({"tool": "search"}), || ok(json!({"output": "cached"}))).await.unwrap();
    live.run(&log, &r1, "script.run", Some("v"), json!({"in": 1}), || ok(json!({"output": "s-cached"}))).await.unwrap();
    let rec = Recorded::from_events(&log.events(&r1, 0).unwrap());

    let r2 = log.start_run("c", None).unwrap();
    let mut tr = Effects::new(Mode::ToolsRecorded(rec));
    let (_, m) = tr.run(&log, &r2, "model.call", Some("a"), json!({"m": 1}), || ok(json!({"live": true}))).await.unwrap();
    assert_eq!(m, json!({"live": true}));
    let (_, t) = tr.run(&log, &r2, "tool.call", Some("a"), json!({"tool": "search"}), never).await.unwrap();
    assert_eq!(t, json!({"output": "cached"}));
    // Matching script input uses recorded result; changed script input runs live.
    let (_, s1) = tr.run(&log, &r2, "script.run", Some("v"), json!({"in": 1}), never).await.unwrap();
    assert_eq!(s1, json!({"output": "s-cached"}));
    let (_, s2) = tr.run(&log, &r2, "script.run", Some("v"), json!({"in": 2}), || ok(json!({"output": "s-live"}))).await.unwrap();
    assert_eq!(s2, json!({"output": "s-live"}));
}

#[tokio::test]
async fn identical_requests_by_different_agents_keep_their_own_results() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    let r1 = log.start_run("c", None).unwrap();
    let mut live = Effects::new(Mode::Live);
    for (agent, n) in [("a", 1), ("b", 2)] {
        live.run(&log, &r1, "tool.call", Some(agent), json!({"tool": "date"}), || async move {
            Ok::<Value, anyhow::Error>(json!({"n": n}))
        })
        .await
        .unwrap();
    }
    let rec = Recorded::from_events(&log.events(&r1, 0).unwrap());
    let r2 = log.start_run("c", Some(r1.as_str())).unwrap();
    let mut replay = Effects::new(Mode::Replay(rec));
    // Replayed in the opposite order: each agent still gets the result it recorded.
    for (agent, n) in [("b", 2), ("a", 1)] {
        let (_, v) = replay
            .run(&log, &r2, "tool.call", Some(agent), json!({"tool": "date"}), || async {
                Err::<Value, anyhow::Error>(anyhow!("must not run live"))
            })
            .await
            .unwrap();
        assert_eq!(v, json!({"n": n}));
    }
    let err = replay
        .run(&log, &r2, "tool.call", Some("c"), json!({"tool": "date"}), || async { Ok::<Value, anyhow::Error>(json!(0)) })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("replay diverged"), "{err}");
}
