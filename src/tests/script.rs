use super::*;

fn sh(s: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), s.into()]
}

#[tokio::test]
async fn echoes_stdin_and_reports_failures() {
    use crate::config::{SandboxFs, SandboxNet};
    let dir = tempfile::tempdir().unwrap();
    let sb = SandboxCfg::default();
    assert_eq!(
        run_cmd(&sh("cat"), dir.path(), Some("{\"a\":1}".into()), 5, &sb).await,
        ("{\"a\":1}".to_string(), false, Vec::new())
    );
    let (out, err, _) = run_cmd(&sh("echo boom >&2; exit 3"), dir.path(), None, 5, &sb).await;
    assert!(err && out.contains("boom") && out.contains('3'), "{out}");
    let unsandboxed = SandboxCfg { fs: SandboxFs::Off, net: SandboxNet::Allow, ..Default::default() };
    let (out, err, _) = run_cmd(&["/no/such/bin".to_string()], dir.path(), None, 5, &unsandboxed).await;
    assert!(err && out.contains("cannot start"), "{out}");
    let (out, err, _) = run_cmd(&[], dir.path(), None, 5, &sb).await;
    assert!(err && out == "empty command");
}

#[tokio::test]
async fn hanging_command_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let started = std::time::Instant::now();
    let (out, err, _) = run_cmd(&sh("sleep 5"), dir.path(), None, 1, &SandboxCfg::default()).await;
    assert!(err && out.contains("timed out"), "{out}");
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn caps_huge_output() {
    let dir = tempfile::tempdir().unwrap();
    let (out, err, _) = run_cmd(&sh("head -c 60000 /dev/zero | tr '\\0' a"), dir.path(), None, 5, &SandboxCfg::default()).await;
    assert!(!err && out.ends_with("[truncated to 50000 characters]"));
}

#[tokio::test]
async fn timeout_kills_the_whole_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("pid");
    let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
    let (out, err, _) = run_cmd(&sh(&script), dir.path(), None, 1, &SandboxCfg::default()).await;
    assert!(err && out.contains("timed out"), "{out}");
    let pid: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    // A killed process stays a zombie until its (also killed) parent's init reaps it, so poll and ignore zombies.
    let live = || {
        let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    };
    for _ in 0..40 {
        if !live() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("sleep pid {pid} is still alive after the timeout");
}

#[tokio::test]
async fn a_child_that_echoes_a_large_stdin_does_not_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    // 100 KB in, 100 KB out: both pipes fill unless stdin is written while stdout is read.
    let input = "a".repeat(100_000);
    let (out, err, _) = run_cmd(&["cat".to_string()], dir.path(), Some(input), 10, &SandboxCfg::default()).await;
    assert!(!err && out.ends_with("[truncated to 50000 characters]"), "{}", &out[out.len().saturating_sub(80)..]);
}
