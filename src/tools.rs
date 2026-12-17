use crate::board::{Fields, schema_for};
use crate::canon::canonical;
use crate::config::{AgentCfg, Approve, Config, FunctionCfg, SandboxCfg, SandboxFs, Toolset};
use crate::mcp::Mcp;
use crate::netproxy::NetEvent;
use crate::provider::ToolDef;
use crate::script::run_cmd;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

const SHELL_TIMEOUT_SECS: u64 = 120;

/// Tool names every agent may get from `post`, `read_entry`, or a built-in toolset; a function sharing one of
/// these names collides with it as soon as both land on the same agent.
pub const BUILTIN_TOOL_NAMES: [&str; 6] = ["post", "read_entry", "think", "read_file", "write_file", "shell"];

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
    sandbox: SandboxCfg,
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

pub fn read_entry_def() -> ToolDef {
    ToolDef {
        name: "read_entry".into(),
        description: "Read one board entry by its entry number `n`.".into(),
        schema: json!({
            "type": "object",
            "properties": {"n": {"type": "integer"}},
            "required": ["n"],
        }),
    }
}

fn def(name: &str, description: &str, fields: Value) -> ToolDef {
    let fields: Fields = serde_json::from_value(fields).expect("built-in tool fields");
    ToolDef { name: name.into(), description: description.into(), schema: schema_for(&fields) }
}

/// Tool list for one model agent: `post`, optional `read_entry`, then toolsets in config order, then functions.
pub fn build(cfg: &Config, agent: &AgentCfg, mcp: &[ListedMcp]) -> Result<AgentTools> {
    let mut t = AgentTools { sandbox: cfg.sandbox_for(agent).clone(), ..Default::default() };
    t.add(post_def(&agent.writes), None)?;
    if agent.view.is_some() {
        t.add(read_entry_def(), None)?;
    }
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

    /// Runs a tool after its approval check. Returns `{output, is_error, approved_by, net_events}`.
    pub async fn exec(&self, mcp: &mut Mcp, base: &Path, name: &str, args: &Value) -> Result<Value> {
        let Some(imp) = self.impls.get(name) else {
            return Ok(result(format!("unknown tool `{name}`"), true, "none", &[]));
        };
        if args.get("_invalid_json").is_some() {
            return Ok(result("arguments were not valid JSON".into(), true, "none", &[]));
        }
        let approved_by = match imp.approve() {
            Approve::Deny => return Ok(result("denied by policy".into(), true, "policy", &[])),
            Approve::Auto => "policy",
            Approve::Ask => {
                if !ask_user(name, args).await {
                    return Ok(result("denied by user".into(), true, "user", &[]));
                }
                "user"
            }
        };
        let s = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let (output, is_error, net_events) = match imp {
            ToolImpl::Think => ("ok".to_string(), false, Vec::new()),
            ToolImpl::ReadFile => match scoped(base, &s("path")) {
                Err(e) => (e, true, Vec::new()),
                Ok(p) => match read_text(&p).await {
                    Ok(text) => (text, false, Vec::new()),
                    Err(e) => (format!("read failed: {e}"), true, Vec::new()),
                },
            },
            ToolImpl::WriteFile(_) if self.sandbox.fs == SandboxFs::ReadOnly => {
                ("denied by sandbox (fs: read-only)".into(), true, Vec::new())
            }
            ToolImpl::WriteFile(_) => match scoped(base, &s("path")) {
                Err(e) => (e, true, Vec::new()),
                Ok(p) if crate::sandbox::is_run_log(&p) => {
                    ("denied: the run log is not writable by agents".into(), true, Vec::new())
                }
                Ok(p) => {
                    let (base, content) = (base.to_path_buf(), s("content"));
                    let wrote = tokio::task::spawn_blocking(move || {
                        let root = base.canonicalize()?;
                        let rel = p.strip_prefix(&root).map_err(std::io::Error::other)?;
                        write_beneath(&root, rel, content.as_bytes())
                    })
                    .await;
                    match wrote {
                        Ok(Ok(())) => ("written".to_string(), false, Vec::new()),
                        Ok(Err(e)) => (format!("write failed: {e}"), true, Vec::new()),
                        Err(e) => (format!("write failed: {e}"), true, Vec::new()),
                    }
                }
            },
            ToolImpl::Shell(_) => {
                run_cmd(&["sh".to_string(), "-c".to_string(), s("command")], base, None, SHELL_TIMEOUT_SECS, &self.sandbox).await
            }
            ToolImpl::Function(f) => run_cmd(&f.run, base, Some(canonical(args)), f.timeout_secs, &self.sandbox).await,
            ToolImpl::Mcp { slot, .. } => mcp
                .call(*slot, name, args)
                .await
                .unwrap_or_else(|e| (format!("{e:#}"), true, Vec::new())),
        };
        Ok(result(output, is_error, approved_by, &net_events))
    }
}

fn result(output: String, is_error: bool, approved_by: &str, net_events: &[NetEvent]) -> Value {
    json!({"output": output, "is_error": is_error, "approved_by": approved_by, "net_events": net_events})
}

/// Reads a regular file, at most `OUTPUT_CAP` bytes. A FIFO or device would hang the run, and a huge file would flood
/// the context and the event log.
async fn read_text(p: &Path) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;
    if !tokio::fs::metadata(p).await?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let cap = crate::script::OUTPUT_CAP;
    let mut buf = Vec::new();
    tokio::fs::File::open(p).await?.take(cap as u64 + 1).read_to_end(&mut buf).await?;
    let truncated = buf.len() > cap;
    buf.truncate(cap);
    let mut text = String::from_utf8(buf).or_else(|e| {
        if truncated { Ok(String::from_utf8_lossy(e.as_bytes()).into_owned()) } else { Err(std::io::Error::other("not valid UTF-8")) }
    })?;
    if truncated {
        text.push_str(&format!("\n[truncated to {cap} bytes]"));
    }
    Ok(text)
}

/// Relative paths inside `base` only; rejects `..`, absolute paths and symlinks escaping `base`.
pub fn scoped(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if rel.is_empty()
        || p.is_absolute()
        || p.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(format!("path `{rel}` must be relative and stay inside the project"));
    }
    let root = base.canonicalize().map_err(|e| format!("cannot resolve project directory: {e}"))?;
    let target = root.join(p);
    let mut cur = target.as_path();
    loop {
        if std::fs::symlink_metadata(cur).is_ok() {
            let resolved = cur
                .canonicalize()
                .map_err(|_| format!("path `{rel}` must be relative and stay inside the project"))?;
            if !resolved.starts_with(&root) {
                return Err(format!("path `{rel}` escapes the project via symlink"));
            }
            let tail = target.strip_prefix(cur).expect("cur is an ancestor of target");
            return Ok(if tail.as_os_str().is_empty() { resolved } else { resolved.join(tail) });
        }
        cur = cur.parent().ok_or_else(|| format!("path `{rel}` must be relative and stay inside the project"))?;
    }
}

/// Writes `content` to `rel` under `root`, creating missing directories, without following a symlink at any step.
/// `scoped` checks a path and the write happens later, so a symlink swapped in between (for example by a background
/// process an earlier `shell` call left running) must not redirect the write outside `root`. Each component is opened
/// relative to the directory above it with `O_NOFOLLOW`, and the opened file is checked against the run log before it
/// is truncated.
fn write_beneath(root: &Path, rel: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::io::{Error, ErrorKind, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let cstr = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(Error::other);
    let open = |dir: libc::c_int, name: &CString, flags: libc::c_int, mode: libc::mode_t| {
        let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC, mode as libc::c_uint) };
        // SAFETY: `fd` was just returned by `openat` and nothing else owns it.
        if fd < 0 { Err(Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
    };
    let names = rel
        .components()
        .map(|c| match c {
            Component::Normal(n) => cstr(Path::new(n)),
            _ => Err(Error::new(ErrorKind::InvalidInput, "path must stay inside the project")),
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let (file_name, dirs) = names.split_last().ok_or_else(|| Error::new(ErrorKind::InvalidInput, "empty path"))?;
    let mut dir = open(libc::AT_FDCWD, &cstr(root)?, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    for name in dirs {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        dir = match open(dir.as_raw_fd(), name, flags, 0) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
                    let e = Error::last_os_error();
                    if e.kind() != ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
                open(dir.as_raw_fd(), name, flags, 0)?
            }
            other => other?,
        };
    }
    // No O_TRUNC yet: opening must not destroy the run log before it has been recognised. O_NONBLOCK stops a FIFO
    // from hanging the run on open; only regular files are written.
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_NONBLOCK;
    let mut file = std::fs::File::from(open(dir.as_raw_fd(), file_name, flags, 0o666)?);
    if !file.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    if crate::sandbox::is_run_log_file(&file) {
        return Err(Error::new(ErrorKind::PermissionDenied, "the run log is not writable by agents"));
    }
    file.set_len(0)?;
    file.write_all(content)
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
#[path = "tests/tools.rs"]
mod tests;
