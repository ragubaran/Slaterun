use crate::config::SandboxCfg;
use crate::provider::ToolDef;
use anyhow::{Context, Result, anyhow};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde_json::{Map, Value};
use std::path::Path;

/// MCP servers for one run. Slots are reserved in config order so indices match in replay,
/// where nothing connects.
#[derive(Default)]
pub struct Mcp {
    servers: Vec<Option<RunningService<RoleClient, ()>>>,
}

impl Mcp {
    pub fn reserve(&mut self) -> usize {
        self.servers.push(None);
        self.servers.len() - 1
    }

    /// Starts the server for `slot` under `sb` and returns its tools as a JSON array of `ToolDef`.
    pub async fn connect(&mut self, slot: usize, command: &str, args: &[String], cwd: &Path, sb: &SandboxCfg) -> Result<Value> {
        let cmd = crate::sandbox::command(command, args, cwd, sb)
            .with_context(|| format!("prepare sandbox for MCP server {command}"))?;
        let transport = TokioChildProcess::new(cmd).with_context(|| format!("start MCP server {command}"))?;
        let service = ().serve(transport).await.with_context(|| format!("initialize MCP server {command}"))?;
        let tools = service.list_all_tools().await.context("list MCP tools")?;
        let defs: Vec<ToolDef> = tools
            .into_iter()
            .map(|t| tool_def(&t.name, t.description.as_deref().unwrap_or_default(), (*t.input_schema).clone()))
            .collect();
        self.servers[slot] = Some(service);
        Ok(serde_json::to_value(defs)?)
    }

    pub async fn call(&self, slot: usize, name: &str, args: &Value) -> Result<(String, bool)> {
        let service = self
            .servers
            .get(slot)
            .and_then(Option::as_ref)
            .ok_or_else(|| anyhow!("MCP server {slot} is not connected"))?;
        let mut params = CallToolRequestParams::new(name.to_string());
        if let Some(args) = args.as_object() {
            params = params.with_arguments(args.clone());
        }
        let result = service.call_tool(params).await.with_context(|| format!("MCP call {name}"))?;
        Ok(content_text(&serde_json::to_value(&result.content)?, result.is_error.unwrap_or(false)))
    }
}

pub fn tool_def(name: &str, description: &str, schema: Map<String, Value>) -> ToolDef {
    ToolDef { name: name.to_string(), description: description.to_string(), schema: Value::Object(schema) }
}

/// Joins text parts; non-text parts are kept as JSON.
pub fn content_text(content: &Value, is_error: bool) -> (String, bool) {
    let parts: Vec<String> = content
        .as_array()
        .map(|items| items.iter().map(|c| c["text"].as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).collect())
        .unwrap_or_default();
    (parts.join("\n"), is_error)
}

#[cfg(test)]
mod tests {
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
        let (out, err) = m.call(slot, &echo.name, &json!({"message": "hi"})).await.unwrap();
        assert!(!err && out.contains("hi"), "{out}");
    }
}
