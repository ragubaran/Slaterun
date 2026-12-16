use super::*;
use crate::script::run_cmd;

fn sh(s: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), s.into()]
}

#[test]
fn sbpl_quote_escapes_quotes_and_rejects_control_chars() {
    assert_eq!(sbpl_quote(Path::new("/tmp/a \"b\"\\c")).unwrap(), "\"/tmp/a \\\"b\\\"\\\\c\"");
    assert!(sbpl_quote(Path::new("/tmp/bad\nline")).is_err());

    let dir = tempfile::tempdir().unwrap();
    let off = SandboxCfg { fs: SandboxFs::Off, net: SandboxNet::Allow, ..Default::default() };
    let prof_off = seatbelt_profile(dir.path(), &off).unwrap();
    assert!(prof_off.contains("(allow file-write*)") && prof_off.contains("(allow network*)"));

    let ws = SandboxCfg {
        fs: SandboxFs::WorkspaceWrite,
        net: SandboxNet::Deny,
        writable: vec![PathBuf::from("nonexistent_subdir/nested")],
        ..Default::default()
    };
    let prof_ws = seatbelt_profile(dir.path(), &ws).unwrap();
    assert!(prof_ws.contains("nonexistent_subdir/nested") && !prof_ws.contains("(allow network*)"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_apply_landlock_and_seccomp_in_subprocess() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if std::env::var_os("SLATERUN_SANDBOX_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sandbox::tests::linux_apply_landlock_and_seccomp_in_subprocess", "--nocapture"])
            .env("SLATERUN_SANDBOX_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "sandbox child failed: {status}");
        return;
    }

    let ws = tempfile::tempdir().unwrap();
    let target_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let _ = std::fs::create_dir_all(&target_dir);
    let root = CString::new("/").unwrap();
    let mut writable = vec![
        CString::new(ws.path().as_os_str().as_bytes()).unwrap(),
        CString::new(target_dir.as_os_str().as_bytes()).unwrap(),
    ];
    if Path::new("/dev/null").exists() {
        writable.push(CString::new("/dev/null").unwrap());
    }

    unsafe { linux::apply(&root, &writable, SandboxFs::WorkspaceWrite, SandboxNet::Deny) }.unwrap();
    let denied_file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open("/etc/slaterun_denied_test");
    assert!(denied_file.is_err(), "Landlock should block writing to /etc");
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert!(sock < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EACCES));
}

#[tokio::test]
async fn env_scrubbing_strips_unlisted_vars_and_forwards_allowlist() {
    // `CARGO_MANIFEST_DIR` is always set by `cargo test` and is not in `SAFE_ENV`.
    let expected = env!("CARGO_MANIFEST_DIR");
    let dir = tempfile::tempdir().unwrap();

    let default_sb = SandboxCfg::default();
    let (out, err) = run_cmd(&sh("printf '%s' \"${CARGO_MANIFEST_DIR:-}\""), dir.path(), None, 5, &default_sb).await;
    assert!(!err, "{out}");
    assert_eq!(out, "", "unlisted env var leaked into sandboxed child");

    let allowed_sb = SandboxCfg { env: vec!["CARGO_MANIFEST_DIR".into()], ..Default::default() };
    let (out, err) = run_cmd(&sh("printf '%s' \"${CARGO_MANIFEST_DIR:-}\""), dir.path(), None, 5, &allowed_sb).await;
    assert!(!err, "{out}");
    assert_eq!(out, expected);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn workspace_write_and_read_only_enforce_filesystem_boundaries() {
    // Place test dirs under `target/` rather than `$TMPDIR`, since `$TMPDIR` is writable in `workspace-write`.
    let target_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&target_dir).unwrap();
    let ws = tempfile::tempdir_in(&target_dir).unwrap();
    let outside = tempfile::tempdir_in(&target_dir).unwrap();

    let sb = SandboxCfg::default(); // fs: workspace-write, net: deny
    // Writing inside workspace succeeds.
    let (out, err) = run_cmd(&sh("echo ok > inside.txt"), ws.path(), None, 5, &sb).await;
    assert!(!err, "{out}");
    assert_eq!(std::fs::read_to_string(ws.path().join("inside.txt")).unwrap().trim(), "ok");

    // Writing outside workspace (and outside /tmp) is blocked by the OS sandbox.
    let victim = outside.path().join("pwned.txt");
    let cmd = format!("echo bad > '{}'", victim.display());
    let (_out, err) = run_cmd(&sh(&cmd), ws.path(), None, 5, &sb).await;
    assert!(err, "write outside workspace should have failed");
    assert!(!victim.exists(), "sandbox allowed creating {}", victim.display());

    // Adding `outside` to `sandbox.writable` allows writing there.
    let extra_sb = SandboxCfg { writable: vec![outside.path().to_path_buf()], ..Default::default() };
    let (out, err) = run_cmd(&sh(&cmd), ws.path(), None, 5, &extra_sb).await;
    assert!(!err, "{out}");
    assert!(victim.exists());

    // `fs: read-only` blocks writing even inside the workspace itself.
    let ro_sb = SandboxCfg { fs: SandboxFs::ReadOnly, ..Default::default() };
    let (_out, err) = run_cmd(&sh("echo nope > ro.txt"), ws.path(), None, 5, &ro_sb).await;
    assert!(err, "write in read-only sandbox should have failed");
    assert!(!ws.path().join("ro.txt").exists());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn network_deny_blocks_inet_sockets() {
    let dir = tempfile::tempdir().unwrap();
    // Python checks specifically for PermissionError (EPERM on macOS Seatbelt, EACCES on Linux seccomp).
    let py = vec![
        "python3".into(),
        "-c".into(),
        r#"
import errno, socket, sys
try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.5)
    s.connect(('127.0.0.1', 9))
except PermissionError:
    print('blocked-by-sandbox')
    sys.exit(0)
except OSError as e:
    if e.errno in (errno.EPERM, errno.EACCES):
        print('blocked-by-sandbox')
        sys.exit(0)
    print(f'unexpected-oserror:{e}')
    sys.exit(2)
print('connected')
sys.exit(3)
"#
        .into(),
    ];
    let (out, err) = run_cmd(&py, dir.path(), None, 5, &SandboxCfg::default()).await;
    assert!(!err && out.trim() == "blocked-by-sandbox", "net:deny did not block socket: {out}");
}

#[test]
fn seatbelt_denies_writes_to_the_run_log_after_the_allow_rules() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("slaterun.db");
    let profile = seatbelt_profile_for(dir.path(), &SandboxCfg::default(), std::slice::from_ref(&log)).unwrap();
    let allow = profile.find("(allow file-write* (subpath").expect("workspace allow rule");
    let deny = profile.find(&format!("(deny file-write* (literal {}))", sbpl_quote(&log).unwrap())).expect("run log deny rule");
    assert!(deny > allow, "later rules win in Seatbelt, so the deny must come last:\n{profile}");
}
