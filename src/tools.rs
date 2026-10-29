use crate::board::{Fields, schema_for};
use crate::canon::canonical;
use crate::config::{AgentCfg, Approve, Config, FunctionCfg, Toolset};
use crate::mcp::Mcp;
use crate::provider::ToolDef;
use crate::script::run_cmd;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

const SHELL_TIMEOUT_SECS: u64 = 120;

/// Tool names every agent may get from `post` or a built-in toolset; a function sharing one of
/// these names collides with it as soon as both land on the same agent.
pub const BUILTIN_TOOL_NAMES: [&str; 5] = ["post", "think", "read_file", "write_file", "shell"];

#[derive(Debug, Clone)]
enum ToolImpl {
    Think,
    ReadFile,
    WriteFile(Approve),
    Shell(Approve),
    Function(FunctionCfg),
    Mcp { slot: usize, approve: Approve },
}

impl ToolImpl {
    fn approve(&self) -> Approve {
        match self {
            ToolImpl::Think | ToolImpl::ReadFile => Approve::Auto,
            ToolImpl::WriteFile(a) | ToolImpl::Shell(a) | ToolImpl::Mcp { approve: a, .. } => *a,
            ToolImpl::Function(f) => f.approve,
        }
    }
}

/// One MCP toolset already listed: its slot, approval policy and tools.
pub struct ListedMcp {
    pub slot: usize,
    pub approve: Approve,
    pub tools: Vec<ToolDef>,
}

#[derive(Debug, Default)]
pub struct AgentTools {
    pub defs: Vec<ToolDef>,
    impls: BTreeMap<String, ToolImpl>,
}

pub fn post_def(writes: &[String]) -> ToolDef {
    ToolDef {
        name: "post".into(),
        description: format!(
            "Add an entry to the shared board. `kind` must be one of: {}. `data` must have exactly that kind's fields.",
            writes.join(", ")
        ),
        schema: json!({
            "type": "object",
            "properties": {"kind": {"type": "string", "enum": writes}, "data": {"type": "object"}},
            "required": ["kind", "data"],
        }),
    }
}

fn def(name: &str, description: &str, fields: Value) -> ToolDef {
    let fields: Fields = serde_json::from_value(fields).expect("built-in tool fields");
    ToolDef { name: name.into(), description: description.into(), schema: schema_for(&fields) }
}

/// Tool list for one model agent: `post`, then toolsets in config order, then functions.
pub fn build(cfg: &Config, agent: &AgentCfg, mcp: &[ListedMcp]) -> Result<AgentTools> {
    let mut t = AgentTools::default();
    t.add(post_def(&agent.writes), None)?;
    let mut listed = mcp.iter();
    for ts in &agent.toolsets {
        match ts {
            Toolset::Think => t.add(
                def("think", "Think step by step. Returns ok.", json!({"thought": "string"})),
                Some(ToolImpl::Think),
            )?,
            Toolset::Fs { approve } => {
                t.add(def("read_file", "Read a text file inside the project.", json!({"path": "string"})), Some(ToolImpl::ReadFile))?;
                t.add(
                    def("write_file", "Write a text file inside the project.", json!({"path": "string", "content": "string"})),
                    Some(ToolImpl::WriteFile(*approve)),
                )?;
            }
            Toolset::Shell { approve } => t.add(
                def("shell", "Run a shell command in the project directory.", json!({"command": "string"})),
                Some(ToolImpl::Shell(*approve)),
            )?,
            Toolset::Mcp { .. } => {
                let Some(server) = listed.next() else { bail!("MCP toolset was not listed") };
                for d in &server.tools {
                    t.add(d.clone(), Some(ToolImpl::Mcp { slot: server.slot, approve: server.approve }))?;
                }
            }
        }
    }
    for name in &agent.functions {
        let f = &cfg.functions[name];
        t.add(
            ToolDef { name: name.clone(), description: f.description.clone(), schema: schema_for(&f.input) },
            Some(ToolImpl::Function(f.clone())),
        )?;
    }
    Ok(t)
}

impl AgentTools {
    fn add(&mut self, d: ToolDef, imp: Option<ToolImpl>) -> Result<()> {
        if self.defs.iter().any(|x| x.name == d.name) {
            bail!("duplicate tool name `{}`", d.name);
        }
        if let Some(i) = imp {
            self.impls.insert(d.name.clone(), i);
        }
        self.defs.push(d);
        Ok(())
    }

    /// Runs a tool after its approval check. Returns `{output, is_error, approved_by}`.
    pub async fn exec(&self, mcp: &Mcp, base: &Path, name: &str, args: &Value) -> Result<Value> {
        let Some(imp) = self.impls.get(name) else {
            return Ok(result(format!("unknown tool `{name}`"), true, "none"));
        };
        if args.get("_invalid_json").is_some() {
            return Ok(result("arguments were not valid JSON".into(), true, "none"));
        }
        let approved_by = match imp.approve() {
            Approve::Deny => return Ok(result("denied by policy".into(), true, "policy")),
            Approve::Auto => "policy",
            Approve::Ask => {
                if !ask_user(name, args).await {
                    return Ok(result("denied by user".into(), true, "user"));
                }
                "user"
            }
        };
        let s = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let (output, is_error) = match imp {
            ToolImpl::Think => ("ok".to_string(), false),
            ToolImpl::ReadFile => match scoped(base, &s("path")) {
                Err(e) => (e, true),
                Ok(p) => match tokio::fs::read_to_string(&p).await {
                    Ok(text) => (text, false),
                    Err(e) => (format!("read failed: {e}"), true),
                },
            },
            ToolImpl::WriteFile(_) => match scoped(base, &s("path")) {
                Err(e) => (e, true),
                Ok(p) => {
                    if let Some(dir) = p.parent() {
                        let _ = tokio::fs::create_dir_all(dir).await;
                    }
                    match tokio::fs::write(&p, s("content")).await {
                        Ok(()) => ("written".to_string(), false),
                        Err(e) => (format!("write failed: {e}"), true),
                    }
                }
            },
            ToolImpl::Shell(_) => {
                run_cmd(&["sh".to_string(), "-c".to_string(), s("command")], base, None, SHELL_TIMEOUT_SECS).await
            }
            ToolImpl::Function(f) => run_cmd(&f.run, base, Some(canonical(args)), f.timeout_secs).await,
            ToolImpl::Mcp { slot, .. } => mcp.call(*slot, name, args).await.unwrap_or_else(|e| (format!("{e:#}"), true)),
        };
        Ok(result(output, is_error, approved_by))
    }
}

fn result(output: String, is_error: bool, approved_by: &str) -> Value {
    json!({"output": output, "is_error": is_error, "approved_by": approved_by})
}

/// Relative paths without `..` only. Symlinks are not resolved; the OS sandbox closes that in v2.
pub fn scoped(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if rel.is_empty() || p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("path `{rel}` must be relative and stay inside the project"));
    }
    Ok(base.join(p))
}

/// `ask` policy: prompt on stderr, read y/N from stdin. No terminal means deny.
async fn ask_user(name: &str, args: &Value) -> bool {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    let prompt = format!("allow `{name}` {}? [y/N] ", canonical(args));
    tokio::task::spawn_blocking(move || {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        matches!(line.trim(), "y" | "Y" | "yes")
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    const CFG: &str = r#"
board: { finding: { claim: string } }
functions:
  echo: { description: Echo args., input: { msg: string }, run: [sh, -c, cat] }
  blocked: { description: No., run: [sh, -c, "echo never"], approve: deny }
agents:
  a:
    model: ollama/m
    on: finding
    writes: [finding]
    toolsets: [{ type: think }, { type: fs, approve: auto }, { type: shell, approve: auto }]
    functions: [echo, blocked]
run: {}
"#;

    fn setup() -> (tempfile::TempDir, Config, AgentTools) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = parse(CFG, dir.path()).unwrap();
        let tools = build(&cfg, &cfg.agents["a"], &[]).unwrap();
        (dir, cfg, tools)
    }

    #[test]
    fn builds_defs_in_order() {
        let (_d, _c, t) = setup();
        let names: Vec<_> = t.defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["post", "think", "read_file", "write_file", "shell", "echo", "blocked"]);
        assert_eq!(t.defs[0].schema["properties"]["kind"]["enum"], json!(["finding"]));
        assert_eq!(t.defs[5].schema["required"], json!(["msg"]));
    }

    #[tokio::test]
    async fn runs_builtins_functions_and_policies() {
        let (dir, _c, t) = setup();
        let m = Mcp::default();
        let base = dir.path();
        let r = t.exec(&m, base, "think", &json!({"thought": "x"})).await.unwrap();
        assert_eq!(r, json!({"output": "ok", "is_error": false, "approved_by": "policy"}));
        let r = t.exec(&m, base, "write_file", &json!({"path": "out/a.txt", "content": "hello"})).await.unwrap();
        assert_eq!(r["is_error"], false);
        let r = t.exec(&m, base, "read_file", &json!({"path": "out/a.txt"})).await.unwrap();
        assert_eq!(r["output"], "hello");
        for bad in ["../etc/passwd", "/etc/passwd", ""] {
            let r = t.exec(&m, base, "read_file", &json!({"path": bad})).await.unwrap();
            assert_eq!(r["is_error"], true, "{bad}");
        }
        let r = t.exec(&m, base, "shell", &json!({"command": "printf hi"})).await.unwrap();
        assert_eq!(r["output"], "hi");
        let r = t.exec(&m, base, "echo", &json!({"msg": "yo"})).await.unwrap();
        assert_eq!(r["output"], "{\"msg\":\"yo\"}");
        let r = t.exec(&m, base, "blocked", &json!({})).await.unwrap();
        assert_eq!(r, json!({"output": "denied by policy", "is_error": true, "approved_by": "policy"}));
        let r = t.exec(&m, base, "nope", &json!({})).await.unwrap();
        assert_eq!(r["is_error"], true);
        let r = t.exec(&m, base, "think", &json!({"_invalid_json": "x"})).await.unwrap();
        assert_eq!(r["output"], "arguments were not valid JSON");
    }

    #[test]
    fn duplicate_tool_names_fail() {
        let (_d, cfg, _t) = setup();
        let dup = ListedMcp {
            slot: 0,
            approve: Approve::Auto,
            tools: vec![ToolDef { name: "think".into(), description: String::new(), schema: json!({}) }],
        };
        let mut agent = cfg.agents["a"].clone();
        agent.toolsets.push(Toolset::Mcp { command: "x".into(), args: vec![], approve: Approve::Auto });
        assert!(build(&cfg, &agent, &[dup]).unwrap_err().to_string().contains("duplicate tool name `think`"));
    }
}
