use super::*;
use serde_json::json;

#[test]
fn converts_tool_and_content() {
    let mut schema = Map::new();
    schema.insert("type".into(), json!("object"));
    let d = tool_def("search", "Search.", schema);
    assert_eq!(d.schema, json!({"type": "object"}));
    let c = json!([{"type": "text", "text": "a"}, {"type": "image", "data": "x"}]);
    let (text, err) = content_text(&c, true);
    assert!(err && text.starts_with("a\n{") && text.contains("image"), "{text}");
}

#[test]
fn slots_are_reserved_in_order() {
    let mut m = Mcp::default();
    let a = m.reserve();
    let b = m.reserve();
    assert_eq!((a, b), (0, 1));
}

#[tokio::test]
async fn connects_lists_and_calls_mock_stdio_mcp_server() {
    let dir = tempfile::tempdir().unwrap();
    let srv = dir.path().join("mock_mcp.py");
    std::fs::write(
        &srv,
        r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {
                "protocolVersion": msg["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock", "version": "0.1.0"},
            },
        }
        print(json.dumps(resp), flush=True)
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {
                "tools": [{
                    "name": "echo",
                    "description": "Echo input.",
                    "inputSchema": {"type": "object", "properties": {"msg": {"type": "string"}}},
                }]
            },
        }
        print(json.dumps(resp), flush=True)
    elif method == "tools/call":
        args = msg.get("params", {}).get("arguments") or {}
        resp = {
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {
                "content": [{"type": "text", "text": f"got:{args.get('msg', 'none')}"}],
                "isError": bool(args.get("fail", False)),
            },
        }
        print(json.dumps(resp), flush=True)
"#,
    )
    .unwrap();

    let mut m = Mcp::default();
    assert!(m.call(0, "echo", &json!({})).await.is_err());
    let slot = m.reserve();
    let args = vec![srv.to_string_lossy().into_owned()];
    let listed = m.connect(slot, "python3", &args, dir.path(), &SandboxCfg::default()).await.unwrap();
    let defs: Vec<ToolDef> = serde_json::from_value(listed).unwrap();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].name, "echo");
    assert_eq!(defs[0].description, "Echo input.");

    let (out, err, _) = m.call(slot, "echo", &json!({"msg": "hello"})).await.unwrap();
    assert!(!err && out == "got:hello", "{out}");

    let (out, err, _) = m.call(slot, "echo", &json!({"msg": "oops", "fail": true})).await.unwrap();
    assert!(err && out == "got:oops", "{out}");

    // Non-object arguments exercise the `None` branch of `args.as_object()`.
    let (out, err, _) = m.call(slot, "echo", &json!("raw")).await.unwrap();
    assert!(!err && out == "got:none", "{out}");
}

/// Runs only when SLATERUN_MCP_TEST_CMD is set, e.g. "npx -y @modelcontextprotocol/server-everything".
#[tokio::test]
async fn lists_and_calls_a_real_server_when_configured() {
    let Ok(cmd) = std::env::var("SLATERUN_MCP_TEST_CMD") else { return };
    let parts: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    let mut m = Mcp::default();
    let slot = m.reserve();
    let sb = SandboxCfg { net: crate::config::SandboxNet::Allow, ..Default::default() };
    let listed = m.connect(slot, &parts[0], &parts[1..], Path::new("."), &sb).await.unwrap();
    let defs: Vec<ToolDef> = serde_json::from_value(listed).unwrap();
    let echo = defs.iter().find(|d| d.name == "echo").expect("server-everything has an echo tool");
    let (out, err, _) = m.call(slot, &echo.name, &json!({"message": "hi"})).await.unwrap();
    assert!(!err && out.contains("hi"), "{out}");
}
