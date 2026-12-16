use super::*;
use serde_json::json;

#[test]
fn identical_and_diverged_runs_report_shared_prefix_tokens_cost_and_lcs_changes() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();

    let r1 = log.start_run("cfg", None).unwrap();
    let r2 = log.start_run("cfg", None).unwrap();

    for r in [&r1, &r2] {
        log.append(r, "run.start", None, json!({})).unwrap();
        log.append(r, "board.write", None, json!({"n": 1, "kind": "q", "data": {"text": "hi"}, "by": "run"})).unwrap();
    }
    log.finish(&r1, "done").unwrap();
    log.finish(&r2, "done").unwrap();

    let same = diff_runs(&log, &r1, &r2).unwrap();
    assert!(same.identical);
    assert_eq!(same.first_diverged_seq, None);
    assert_eq!(same.shared_prefix_events, 2);
    let txt = format_report(&same);
    assert!(txt.contains("identical") && txt.contains("none"), "{txt}");

    // Diverge after seq 2: r1 uses OpenAI-style usage, r2 uses Anthropic-style usage + extra tool/script/mcp effects.
    log.append(
        &r1,
        "model.call",
        Some("a"),
        json!({
            "effect_key": "k1",
            "request": {"body": {"model": "gpt-5"}},
            "result": {"usage": {"prompt_tokens": 120, "completion_tokens": 30, "prompt_tokens_details": {"cached_tokens": 20}}},
        }),
    )
    .unwrap();
    log.append(
        &r1,
        "tool.call",
        Some("a"),
        json!({"effect_key": "t1", "request": {"tool": "read_file", "args": {"path": "old.txt"}}, "result": {"is_error": false}}),
    )
    .unwrap();
    log.append(&r1, "cost", Some("a"), json!({"usd": 0.005, "total": 0.005})).unwrap();
    log.append(&r1, "board.write", Some("a"), json!({"n": 2, "kind": "ans", "data": {"text": "v1"}, "by": "a"})).unwrap();

    log.append(&r2, "mcp.list", Some("a"), json!({"effect_key": "m1", "request": {"command": "npx"}, "result": []})).unwrap();
    log.append(
        &r2,
        "model.call",
        Some("a"),
        json!({
            "effect_key": "k2",
            "request": {"body": {"model": "claude-sonnet"}},
            "result": {"usage": {"input_tokens": 80, "output_tokens": 50, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 10}},
        }),
    )
    .unwrap();
    log.append(
        &r2,
        "tool.call",
        Some("a"),
        json!({"effect_key": "t2", "request": {"tool": "read_file", "args": {"path": "new.txt"}}, "result": {"is_error": true}}),
    )
    .unwrap();
    log.append(&r2, "script.run", Some("verify"), json!({"effect_key": "s1", "result": {"is_error": false}})).unwrap();
    log.append(&r2, "cost", Some("a"), json!({"usd": 0.012, "total": 0.012})).unwrap();
    log.append(&r2, "board.write", Some("a"), json!({"n": 2, "kind": "ans", "data": {"text": "v2"}, "by": "a"})).unwrap();
    log.finish(&r2, "budget").unwrap();

    let d = diff_runs(&log, &r1, &r2).unwrap();
    assert!(!d.identical);
    assert_eq!(d.shared_prefix_events, 2);
    assert_eq!(d.first_diverged_seq, Some(3));
    assert_eq!((d.old_tokens.input, d.old_tokens.output, d.old_tokens.cache_read), (100, 30, 20));
    assert_eq!((d.new_tokens.input, d.new_tokens.output, d.new_tokens.cache_read, d.new_tokens.cache_write), (80, 50, 200, 10));
    assert!((d.cost_delta_usd - 0.007).abs() < 1e-9);
    assert!(d.board_changes.iter().any(|c| c.starts_with("- ans by a")) && d.board_changes.iter().any(|c| c.starts_with("+ ans by a")));
    assert!(d.effect_changes.iter().any(|c| c.contains("mcp.list a (npx)")));
    assert!(d.effect_changes.iter().any(|c| c.contains("[err]")));
    assert!(d.effect_changes.iter().any(|c| c.contains("script.run verify")));
    let formatted = format_report(&d);
    assert!(formatted.contains("diverged at seq #3") && formatted.contains("board changes"), "{formatted}");

    assert!(diff_runs(&log, "missing", &r2).is_err());
    assert!(diff_runs(&log, &r1, "missing").is_err());
}

#[test]
fn lcs_diff_trims_shared_ends_and_bounds_its_table() {
    let v = |r: std::ops::Range<usize>, tag: &str| r.map(|i| format!("{tag}{i}")).collect::<Vec<_>>();
    // A long shared prefix and suffix cost nothing: only the changed middle is aligned.
    let mut old = v(0..5000, "same");
    old.push("old".into());
    old.extend(v(0..5000, "tail"));
    let mut new = v(0..5000, "same");
    new.push("new".into());
    new.extend(v(0..5000, "tail"));
    assert_eq!(lcs_diff(&old, &new), ["- old", "+ new"]);
    // Two entirely different 3000-entry sequences exceed the cap and fall back to one replaced block.
    let out = lcs_diff(&v(0..3000, "a"), &v(0..3000, "b"));
    assert!(out[0].starts_with("~ 3000 x 3000 entries differ"), "{}", out[0]);
    assert_eq!(out.len(), 1 + 3000 + 3000);
}
