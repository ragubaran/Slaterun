use super::*;

const GOOD: &str = r#"
models:
  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }
board:
  question: { text: string }
  finding: { claim: string, source: string }
  answer: { text: string }
functions:
  lookup: { description: Look up., input: { email: string }, run: [./lookup] }
agents:
  researcher:
    model: anthropic/claude-sonnet-5-5
    on: question
    reads: [question, finding]
    writes: [finding]
    toolsets: [{ type: think }, { type: shell, approve: auto }, { type: mcp, command: npx, args: [srv] }]
    functions: [lookup]
  writer:
    model: anthropic/claude-sonnet-5-5
    on: { kind: finding, min: 3 }
    writes: [answer]
  validator:
    run: [python3, v.py]
    on: answer
    writes: [question]
run:
  post: { question: { text: "why?" } }
  until: answer
  budget: { usd: 1.5, steps: 10 }
"#;

fn errors_of(yaml: &str) -> String {
    format!("{:#}", parse(yaml, Path::new(".")).unwrap_err())
}

#[test]
fn parses_a_full_config_with_defaults() {
    let cfg = parse(GOOD, Path::new("/proj")).unwrap();
    let r = &cfg.agents["researcher"];
    assert_eq!(r.on, Trigger::Kind("question".into()));
    assert_eq!((r.max_tokens, r.max_turns, r.loop_threshold, r.timeout_secs), (16_000, 20, 3, 30));
    assert_eq!(r.toolsets[1], Toolset::Shell { approve: Approve::Auto });
    assert_eq!(r.toolsets[2], Toolset::Mcp { command: "npx".into(), args: vec!["srv".into()], approve: Approve::Ask });
    let w = &cfg.agents["writer"];
    assert_eq!((w.on.kind(), w.on.min()), ("finding", 3));
    assert_eq!(cfg.functions["lookup"].approve, Approve::Auto);
    assert_eq!(cfg.run.budget.usd, Some(1.5));
    assert_eq!(cfg.base_dir, PathBuf::from("/proj"));
}

#[test]
fn rejects_unknown_keys() {
    assert!(errors_of(&GOOD.replace("reads: [question, finding]", "raeds: [question]")).contains("unknown field `raeds`"));
    assert!(errors_of(&GOOD.replace("{ type: shell, approve: auto }", "{ type: shell, aprove: auto }")).contains("unknown field `aprove`"));
    let e = errors_of(&GOOD.replace("on: { kind: finding, min: 3 }", "on: { kind: finding, min: 3, typo: 1 }"));
    assert!(e.contains("did not match any variant of untagged enum Trigger"), "{e}");
}

#[test]
fn reports_semantic_errors_together() {
    let bad = GOOD
        .replace("    run: [python3, v.py]\n", "    run: [python3, v.py]\n    model: anthropic/claude-sonnet-5-5\n")
        .replace("writes: [answer]", "writes: [answr]")
        .replace("model: anthropic/claude-sonnet-5-5\n    on: question", "model: nope-model\n    on: question");
    let e = errors_of(&bad);
    assert!(e.contains("agent `validator`: set exactly one of `model` and `run`"), "{e}");
    assert!(e.contains("agent `writer`: unknown kind `answr`"), "{e}");
    assert!(e.contains("model `nope-model` must look like provider/model-id"), "{e}");
}

#[test]
fn budget_needs_prices_and_post_must_match_its_kind() {
    let no_prices = GOOD.replace(
        "models:\n  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }\n",
        "models: {}\n",
    );
    assert!(errors_of(&no_prices).contains("no price for `anthropic/claude-sonnet-5-5`"));
    let bad_post = GOOD.replace("question: { text: \"why?\" }", "question: { txt: \"why?\" }");
    assert!(errors_of(&bad_post).contains("run.post `question`"));
}

#[test]
fn rejects_negative_prices_and_zero_numeric_bounds() {
    let bad_price = GOOD.replace(
        "anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }",
        "anthropic/claude-sonnet-5-5: { input: -2.0, output: 10.0, cached_input: 0.2 }",
    );
    let e = errors_of(&bad_price);
    assert!(e.contains("model `anthropic/claude-sonnet-5-5`: `input` price must be a finite, non-negative number"), "{e}");

    let zero_timeout = GOOD.replace("run: [python3, v.py]", "run: [python3, v.py]\n    timeout_secs: 0");
    let e = errors_of(&zero_timeout);
    assert!(e.contains("agent `validator`: `timeout_secs` must be at least 1"), "{e}");

    let zero_turns = GOOD.replace("run: [python3, v.py]", "run: [python3, v.py]\n    max_turns: 0");
    let e = errors_of(&zero_turns);
    assert!(e.contains("agent `validator`: `max_turns` must be at least 1"), "{e}");
}

#[test]
fn configured_providers_need_their_fields() {
    let yaml = format!("providers:\n  local: {{ kind: openai }}\n  fake: {{ kind: script }}\n{GOOD}");
    let e = errors_of(&yaml);
    assert!(e.contains("provider `local`: kind openai needs base_url"), "{e}");
    assert!(e.contains("provider `fake`: kind script needs responses"), "{e}");
}

#[test]
fn load_file_and_validate_sandbox_view_and_remaining_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slaterun.yaml");
    std::fs::write(&path, GOOD).unwrap();
    let (cfg, raw) = load(&path).unwrap();
    assert_eq!(cfg.base_dir, dir.path());
    assert_eq!(raw, GOOD);
    assert!(load(&dir.path().join("missing.yaml")).is_err());

    assert_eq!(SandboxFs::WorkspaceWrite.to_string(), "workspace-write");
    assert_eq!(SandboxFs::ReadOnly.to_string(), "read-only");
    assert_eq!(SandboxFs::Off.to_string(), "off");
    assert_eq!(SandboxNet::Deny.to_string(), "deny");
    assert_eq!(SandboxNet::Allow.to_string(), "allow");

    let bad = r#"
models:
  ollama/m: { input: 1.0, output: 1.0, cached_input: -0.1, cache_write: -0.2 }
sandbox:
  env: ["BAD=1"]
  writable: [""]
board: { q: {} }
functions:
  empty_fn: { description: x, run: [] }
agents:
  a:
    run: []
    on: { kind: q, min: 0 }
    max_tokens: 0
    loop_threshold: 0
    functions: [no_such_fn]
    view: { max: 0, pin: [no_such_kind] }
    sandbox: { env: [""] }
  b:
    model: unknownprov/m
    on: q
run:
  until: ghost_kind
"#;
    let e = errors_of(bad);
    for expected in [
        "`cached_input` price must be a finite, non-negative number",
        "`cache_write` price must be a finite, non-negative number",
        "sandbox: invalid env variable name `BAD=1`",
        "sandbox: `writable` path must not be empty",
        "function `empty_fn`: `run` is empty",
        "agent `a`: `run` is empty",
        "`on.min` must be at least 1",
        "`max_tokens` must be at least 1",
        "`loop_threshold` must be at least 1",
        "unknown function `no_such_fn`",
        "`view.max` must be at least 1",
        "unknown kind `no_such_kind`",
        "agent `a` sandbox: invalid env variable name",
        "unknown provider `unknownprov`",
        "run.until: unknown kind `ghost_kind`",
    ] {
        assert!(e.contains(expected), "missing `{expected}` in:\n{e}");
    }
}

#[test]
fn rejects_non_finite_money_and_extra_overrides_of_max_tokens() {
    let nan_price = GOOD.replace("input: 2.0, output: 10.0", "input: .nan, output: 10.0");
    assert!(errors_of(&nan_price).contains("`input` price must be a finite, non-negative number"));

    let nan_budget = GOOD.replace("budget: { usd: 1.5, steps: 10 }", "budget: { usd: .nan, steps: 10 }");
    let e = errors_of(&nan_budget);
    assert!(e.contains("`run.budget.usd` must be a finite, non-negative number"), "{e}");

    let extra = GOOD.replace("    on: question\n    reads: [question, finding]\n    writes: [finding]\n", "    on: question\n    reads: [question, finding]\n    writes: [finding]\n    extra: { max_tokens: 999999 }\n");
    let e = errors_of(&extra);
    assert!(e.contains("set `max_tokens` on the agent, not `max_tokens` under `extra`"), "{e}");
}
