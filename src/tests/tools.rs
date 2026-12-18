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
    let mut m = Mcp::default();
    let base = dir.path();
    let r = t.exec(&mut m, base, "think", &json!({"thought": "x"})).await.unwrap();
    assert_eq!(r, json!({"output": "ok", "is_error": false, "approved_by": "policy", "net_events": []}));
    let r = t.exec(&mut m, base, "write_file", &json!({"path": "out/a.txt", "content": "hello"})).await.unwrap();
    assert_eq!(r["is_error"], false);
    let r = t.exec(&mut m, base, "read_file", &json!({"path": "out/a.txt"})).await.unwrap();
    assert_eq!(r["output"], "hello");
    for bad in ["../etc/passwd", "/etc/passwd", ""] {
        let r = t.exec(&mut m, base, "read_file", &json!({"path": bad})).await.unwrap();
        assert_eq!(r["is_error"], true, "{bad}");
    }
    let r = t.exec(&mut m, base, "shell", &json!({"command": "printf hi"})).await.unwrap();
    assert_eq!(r["output"], "hi");
    let r = t.exec(&mut m, base, "echo", &json!({"msg": "yo"})).await.unwrap();
    assert_eq!(r["output"], "{\"msg\":\"yo\"}");
    let r = t.exec(&mut m, base, "blocked", &json!({})).await.unwrap();
    assert_eq!(r, json!({"output": "denied by policy", "is_error": true, "approved_by": "policy", "net_events": []}));
    let r = t.exec(&mut m, base, "nope", &json!({})).await.unwrap();
    assert_eq!(r["is_error"], true);
    let r = t.exec(&mut m, base, "think", &json!({"_invalid_json": "x"})).await.unwrap();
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

#[test]
fn write_beneath_never_follows_a_symlink() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "keep").unwrap();

    write_beneath(&root, Path::new("a/b/c.txt"), b"hello").unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a/b/c.txt")).unwrap(), "hello");
    write_beneath(&root, Path::new("a/b/c.txt"), b"hi").unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a/b/c.txt")).unwrap(), "hi", "an overwrite truncates");

    // What a symlink swapped in after `scoped` checked the path looks like: a directory, or the file itself.
    symlink(outside.path(), root.join("swapped")).unwrap();
    assert!(write_beneath(&root, Path::new("swapped/pwn.txt"), b"x").is_err());
    symlink(outside.path().join("secret.txt"), root.join("link.txt")).unwrap();
    assert!(write_beneath(&root, Path::new("link.txt"), b"x").is_err());
    assert!(write_beneath(&root, Path::new("../escape.txt"), b"x").is_err());
    // A FIFO has no reader, so opening it for writing would block the run forever; it is refused at once.
    let fifo = std::ffi::CString::new(root.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(write_beneath(&root, Path::new("pipe"), b"x").is_err());
    assert!(!outside.path().join("pwn.txt").exists());
    assert_eq!(std::fs::read_to_string(outside.path().join("secret.txt")).unwrap(), "keep");
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_escaping_project_are_rejected() {
    use std::os::unix::fs::symlink;
    let (dir, _c, t) = setup();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "top-secret").unwrap();

    let base = dir.path();
    symlink(&secret, base.join("escape_file.txt")).unwrap();
    symlink(outside.path(), base.join("escape_dir")).unwrap();
    symlink(outside.path().join("nonexistent.txt"), base.join("dangling.txt")).unwrap();
    std::fs::write(base.join("inside.txt"), "ok").unwrap();
    symlink(base.join("inside.txt"), base.join("ok_link.txt")).unwrap();

    let mut m = Mcp::default();
    // Reading a symlink pointing outside must fail.
    let r = t.exec(&mut m, base, "read_file", &json!({"path": "escape_file.txt"})).await.unwrap();
    assert_eq!(r["is_error"], true);
    // Writing through a symlinked directory pointing outside must fail.
    let r = t
        .exec(&mut m, base, "write_file", &json!({"path": "escape_dir/sub/pwn.txt", "content": "x"}))
        .await
        .unwrap();
    assert_eq!(r["is_error"], true);
    assert!(!outside.path().join("sub/pwn.txt").exists());
    // Writing through a dangling symlink pointing outside must fail.
    let r = t.exec(&mut m, base, "write_file", &json!({"path": "dangling.txt", "content": "x"})).await.unwrap();
    assert_eq!(r["is_error"], true);
    assert!(!outside.path().join("nonexistent.txt").exists());
    // Symlink staying inside the project is allowed.
    let r = t.exec(&mut m, base, "read_file", &json!({"path": "ok_link.txt"})).await.unwrap();
    assert_eq!(r["is_error"], false);
    assert_eq!(r["output"], "ok");
}

#[tokio::test]
async fn read_only_sandbox_blocks_builtin_write_file() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = r#"
sandbox: { fs: read-only }
board: { q: {} }
agents:
  a:
    model: ollama/m
    on: q
    writes: [q]
    toolsets: [{ type: fs, approve: auto }]
run: {}
"#;
    let cfg = parse(yaml, dir.path()).unwrap();
    let tools = build(&cfg, &cfg.agents["a"], &[]).unwrap();
    let r = tools.exec(&mut Mcp::default(), dir.path(), "write_file", &json!({"path": "a.txt", "content": "x"})).await.unwrap();
    assert_eq!(r["is_error"], true);
    assert!(r["output"].as_str().unwrap().contains("read-only"));
    assert!(!dir.path().join("a.txt").exists());
}

#[tokio::test]
async fn mcp_toolset_ask_policy_and_read_errors_are_handled() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = r#"
board: { q: {} }
agents:
  a:
    model: ollama/m
    on: q
    writes: [q]
    toolsets:
      - { type: fs, approve: ask }
      - { type: mcp, command: mock, approve: auto }
run: {}
"#;
    let cfg = parse(yaml, dir.path()).unwrap();
    // Missing ListedMcp entry fails cleanly.
    assert!(build(&cfg, &cfg.agents["a"], &[]).unwrap_err().to_string().contains("MCP toolset was not listed"));

    let listed = ListedMcp {
        slot: 0,
        approve: Approve::Auto,
        tools: vec![ToolDef { name: "remote".into(), description: "Remote.".into(), schema: json!({"type": "object"}) }],
    };
    let tools = build(&cfg, &cfg.agents["a"], &[listed]).unwrap();
    let mut m = Mcp::default();

    // Unconnected MCP slot surfaces error as tool result without panicking.
    let r = tools.exec(&mut m, dir.path(), "remote", &json!({})).await.unwrap();
    assert_eq!(r["is_error"], true);
    assert!(r["output"].as_str().unwrap().contains("not connected"));

    // `read_file` on a missing inside-project file returns `read failed`.
    let r = tools.exec(&mut m, dir.path(), "read_file", &json!({"path": "missing.txt"})).await.unwrap();
    assert_eq!(r["is_error"], true);
    assert!(r["output"].as_str().unwrap().contains("read failed"));

    // In non-interactive test runners (stdin is not a terminal) or closed stdin, `Approve::Ask` denies safely.
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let r = tools.exec(&mut m, dir.path(), "write_file", &json!({"path": "x.txt", "content": "hi"})).await.unwrap();
        assert_eq!(r, json!({"output": "denied by user", "is_error": true, "approved_by": "user", "net_events": []}));
    }
}

#[tokio::test]
async fn read_file_refuses_non_regular_files_and_caps_size() {
    let (dir, _c, t) = setup();
    let (mut m, base) = (Mcp::default(), dir.path());
    std::fs::write(base.join("big.txt"), "x".repeat(60_000)).unwrap();
    let r = t.exec(&mut m, base, "read_file", &json!({"path": "big.txt"})).await.unwrap();
    let out = r["output"].as_str().unwrap();
    assert_eq!(r["is_error"], false);
    assert!(out.ends_with("[truncated to 50000 bytes]") && out.len() < 50_100, "{}", out.len());

    // A FIFO would block `open` forever; it must be refused without opening it.
    assert!(std::process::Command::new("mkfifo").arg(base.join("pipe")).status().unwrap().success());
    let args = json!({"path": "pipe"});
    let read = t.exec(&mut m, base, "read_file", &args);
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), read).await.expect("read_file hung on a FIFO").unwrap();
    assert_eq!(r["is_error"], true);
    assert!(r["output"].as_str().unwrap().contains("not a regular file"), "{r}");
}

#[tokio::test]
async fn write_file_cannot_overwrite_the_run_log() {
    let (dir, _c, t) = setup();
    let (mut m, base) = (Mcp::default(), dir.path());
    std::fs::write(base.join("slaterun.db"), "log").unwrap();
    crate::sandbox::protect_run_log(&base.join("slaterun.db"), Some(&base.join("state")));
    for name in ["slaterun.db", "slaterun.db-wal", "slaterun.db-shm"] {
        let r = t.exec(&mut m, base, "write_file", &json!({"path": name, "content": "forged"})).await.unwrap();
        assert_eq!(r["is_error"], true, "{name}");
        assert!(r["output"].as_str().unwrap().contains("run log"), "{r}");
    }
    // The head-hash anchors are protected like the log: a forged entry would defeat `slaterun verify`.
    std::fs::create_dir(base.join("state")).unwrap();
    let r = t.exec(&mut m, base, "write_file", &json!({"path": "state/anchors", "content": "forged"})).await.unwrap();
    assert_eq!(r["is_error"], true, "{r}");
    assert!(!base.join("state/anchors").exists());
    // Other names for the same file are refused too: a different case (macOS volumes are case-insensitive) and a hard link.
    std::fs::hard_link(base.join("slaterun.db"), base.join("alias.txt")).unwrap();
    for name in ["SLATERUN.DB", "alias.txt"] {
        let r = t.exec(&mut m, base, "write_file", &json!({"path": name, "content": "forged"})).await.unwrap();
        assert_eq!(r["is_error"], true, "{name}");
    }
    // The path check can be raced, so the file that was actually opened is checked too; a hard link is the same inode.
    let err = write_beneath(&base.canonicalize().unwrap(), Path::new("alias.txt"), b"forged").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read_to_string(base.join("slaterun.db")).unwrap(), "log");
    // An unrelated file is still writable.
    let r = t.exec(&mut m, base, "write_file", &json!({"path": "notes.txt", "content": "ok"})).await.unwrap();
    assert_eq!(r["is_error"], false);
}
