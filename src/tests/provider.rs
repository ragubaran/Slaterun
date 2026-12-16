use super::*;

fn req<'a>(msgs: &'a [Msg], tools: &'a [ToolDef], extra: &'a Map<String, Value>) -> Request<'a> {
    Request { model: "m-1", system: "sys", msgs, tools, max_tokens: 100, extra, cache_key: "researcher" }
}
fn tool() -> ToolDef {
    ToolDef { name: "think".into(), description: "Think.".into(), schema: json!({"type": "object"}) }
}
fn openai(cache_key: bool, field: &'static str) -> Provider {
    Provider::OpenAi { base_url: "http://x/v1/".into(), api_key_env: None, cache_key, max_tokens_field: field }
}

#[test]
fn openai_render_orders_messages_and_merges_extra() {
    let msgs = vec![
        Msg::User("board".into()),
        Msg::Assistant { raw: json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1"}]}) },
        Msg::ToolResult { id: "c1".into(), output: "ok".into(), is_error: false },
    ];
    let extra = Map::from_iter([("temperature".to_string(), json!(0.2))]);
    let (url, body) = openai(true, "max_completion_tokens").render(&req(&msgs, &[tool()], &extra));
    assert_eq!(url, "http://x/v1/chat/completions");
    assert_eq!(body["messages"][0], json!({"role": "system", "content": "sys"}));
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "c1");
    assert_eq!(body["messages"][3], json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}));
    assert_eq!(body["tools"][0]["function"]["name"], "think");
    assert_eq!(body["max_completion_tokens"], 100);
    assert_eq!(body["prompt_cache_key"], "researcher");
    assert_eq!(body["temperature"], 0.2);
    let (_, plain) = openai(false, "max_tokens").render(&req(&msgs, &[], &Map::new()));
    assert!(plain.get("prompt_cache_key").is_none() && plain.get("tools").is_none());
    assert_eq!(plain["max_tokens"], 100);
}

#[test]
fn openai_parse_normalises_usage_and_bad_arguments() {
    let raw = json!({"choices": [{"message": {"role": "assistant", "content": null, "refusal": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\"}"}},
        {"id": "c2", "type": "function", "function": {"name": "think", "arguments": "not json"}}]}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 40}}});
    let r = openai(false, "max_tokens").parse(&raw).unwrap();
    assert_eq!(r.calls[0].args, json!({"kind": "finding"}));
    assert_eq!(r.calls[1].args, json!({"_invalid_json": "not json"}));
    assert_eq!(r.usage, Usage { input: 60, output: 7, cache_read: 40, cache_write: 0 });
    assert!(r.raw_assistant.get("refusal").is_none());
    assert!(openai(false, "max_tokens").parse(&json!({"error": "x"})).is_err());
}

#[test]
fn openai_parse_accepts_object_arguments_and_rejects_non_object_json() {
    let raw = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": {"kind": "finding"}}},
        {"id": "c2", "type": "function", "function": {"name": "think", "arguments": "[1,2,3]"}}]}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 1}});
    let r = openai(false, "max_tokens").parse(&raw).unwrap();
    assert_eq!(r.calls[0].args, json!({"kind": "finding"}));
    assert_eq!(r.calls[1].args, json!({"_invalid_json": "[1,2,3]"}));
}

#[test]
fn anthropic_render_echoes_content_and_merges_tool_results() {
    let content = json!([
        {"type": "thinking", "thinking": "", "signature": "sig"},
        {"type": "tool_use", "id": "t1", "name": "think", "input": {}},
        {"type": "tool_use", "id": "t2", "name": "think", "input": {}}]);
    let msgs = vec![
        Msg::User("board".into()),
        Msg::Assistant { raw: content.clone() },
        Msg::ToolResult { id: "t1".into(), output: "ok".into(), is_error: false },
        Msg::ToolResult { id: "t2".into(), output: "bad".into(), is_error: true },
    ];
    let p = Provider::Anthropic { base_url: "https://a.test".into(), api_key_env: "K".into() };
    let (url, body) = p.render(&req(&msgs, &[tool()], &Map::new()));
    assert_eq!(url, "https://a.test/v1/messages");
    assert_eq!(body["messages"][1]["content"], content);
    assert_eq!(body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(
        body["messages"][2]["content"][1],
        json!({"type": "tool_result", "tool_use_id": "t2", "content": "bad", "is_error": true})
    );
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["cache_control"]["type"], "ephemeral");
    assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));
    assert!(body.get("temperature").is_none() && body.get("tool_choice").is_none());
}

#[test]
fn anthropic_parse_reads_blocks_and_cache_usage() {
    let raw = json!({"id": "msg_1", "content": [
        {"type": "thinking", "thinking": "", "signature": "s"},
        {"type": "text", "text": "hi"},
        {"type": "tool_use", "id": "t1", "name": "post", "input": {"kind": "a"}}],
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 50}});
    let p = Provider::Anthropic { base_url: "x".into(), api_key_env: "K".into() };
    let r = p.parse(&raw).unwrap();
    assert_eq!(r.text, "hi");
    assert_eq!(r.calls[0].args, json!({"kind": "a"}));
    assert_eq!(r.usage, Usage { input: 10, output: 5, cache_read: 900, cache_write: 50 });
    assert_eq!(r.raw_assistant, raw["content"]);
}

#[tokio::test]
async fn script_provider_pops_in_order_then_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.jsonl");
    std::fs::write(&path, "{\"n\":1}\n\n{\"n\":2}\n").unwrap();
    let p = Provider::Script { name: "fake".into(), path, queue: Default::default() };
    let c = reqwest::Client::new();
    assert_eq!(p.send(&c, "script://fake", &json!({})).await.unwrap(), json!({"n": 1}));
    assert_eq!(p.send(&c, "script://fake", &json!({})).await.unwrap(), json!({"n": 2}));
    assert!(p.send(&c, "script://fake", &json!({})).await.unwrap_err().to_string().contains("ran out"));
}

#[test]
fn providers_resolve_builtins_and_configured() {
    let cfg = crate::config::parse(
        "board: {a: {}}\nagents: {}\nrun: {}\nproviders:\n  fake: { kind: script, responses: r.jsonl }\n",
        std::path::Path::new("/p"),
    )
    .unwrap();
    let ps = Providers::new(&cfg);
    let (p, id) = ps.get("fireworks/accounts/f/models/m").unwrap();
    assert_eq!(id, "accounts/f/models/m");
    assert!(matches!(p, Provider::OpenAi { max_tokens_field: "max_tokens", cache_key: true, .. }));
    let (p, _) = ps.get("fake/m").unwrap();
    assert_eq!(p.render(&req(&[], &[], &Map::new())).0, "script://fake");
    assert!(ps.get("nope/m").is_err());
    assert!(ps.get("noslash").is_err());
}

#[tokio::test]
async fn http_send_retries_429_and_reports_client_errors_and_missing_keys() {
    use axum::{Router, http::StatusCode, response::IntoResponse, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move || {
                let h = Arc::clone(&hits_clone);
                async move {
                    if h.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "rate limited").into_response()
                    } else {
                        axum::Json(json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}]})).into_response()
                    }
                }
            }),
        )
        .route("/v1/messages", post(|| async { (StatusCode::BAD_REQUEST, "bad anthropic req") }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let yaml = format!(
        "board: {{a: {{}}}}\nagents: {{}}\nrun: {{}}\nproviders:\n  \
         oa: {{ kind: openai, base_url: \"http://{addr}/v1\", api_key_env: PATH }}\n  \
         an: {{ kind: anthropic, base_url: \"http://{addr}\", api_key_env: PATH }}\n  \
         nokey: {{ kind: anthropic, base_url: \"http://{addr}\", api_key_env: SLATERUN_DEFINITELY_UNSET_KEY }}\n"
    );
    let cfg = crate::config::parse(&yaml, Path::new(".")).unwrap();
    let ps = Providers::new(&cfg);
    let client = reqwest::Client::new();

    // OpenAI retries 429 (`retry-after: 0`) and succeeds on attempt 2.
    let (oa, _) = ps.get("oa/gpt").unwrap();
    let (url, body) = oa.render(&req(&[Msg::User("hi".into())], &[], &Map::new()));
    let res = oa.send(&client, &url, &body).await.unwrap();
    assert_eq!(res["choices"][0]["message"]["content"], "ok");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Anthropic returns 400 immediately without retrying, and mergers extra fields.
    let (an, _) = ps.get("an/claude").unwrap();
    let extra = Map::from_iter([("top_k".to_string(), json!(5))]);
    let (url, body) = an.render(&req(&[Msg::User("hi".into())], &[], &extra));
    assert_eq!(body["top_k"], 5);
    let err = an.send(&client, &url, &body).await.unwrap_err();
    assert!(err.to_string().contains("400") && err.to_string().contains("bad anthropic req"), "{err}");

    // Missing Anthropic API key fails before hitting the network.
    let (nokey, _) = ps.get("nokey/claude").unwrap();
    assert!(nokey.send(&client, &url, &body).await.unwrap_err().to_string().contains("SLATERUN_DEFINITELY_UNSET_KEY"));
}

#[test]
fn parse_edge_cases_cover_null_and_scalar_args_and_bad_anthropic_payload() {
    let raw = json!({"choices": [{"message": {"role": "assistant", "content": "yo", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "a", "arguments": null}},
        {"id": "c2", "type": "function", "function": {"name": "b", "arguments": 123}}
    ]}}], "usage": {}});
    let r = openai(false, "max_tokens").parse(&raw).unwrap();
    assert_eq!(r.calls[0].args, json!({}));
    assert_eq!(r.calls[1].args, json!({"_invalid_json": "123"}));

    let an = Provider::Anthropic { base_url: "x".into(), api_key_env: "K".into() };
    assert!(an.parse(&json!({"content": "not-an-array"})).is_err());
}
