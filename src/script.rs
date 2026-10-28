use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const OUTPUT_CAP: usize = 50_000;

/// Runs `cmd` in `cwd` with `stdin`. Never fails: errors and timeouts return `(message, true)`.
/// The child is killed when the timeout drops it (`kill_on_drop`).
pub async fn run_cmd(cmd: &[String], cwd: &Path, stdin: Option<String>, timeout_secs: u64) -> (String, bool) {
    let Some((program, args)) = cmd.split_first() else { return ("empty command".into(), true) };
    let spawned = tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return (format!("cannot start {program}: {e}"), true),
    };
    let work = async move {
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(stdin.unwrap_or_default().as_bytes()).await;
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), work).await {
        Err(_) => (format!("timed out after {timeout_secs}s"), true),
        Ok(Err(e)) => (format!("wait failed: {e}"), true),
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if out.status.success() {
                (cap(&stdout), false)
            } else {
                (cap(&format!("{}\n{stdout}{}", out.status, String::from_utf8_lossy(&out.stderr))), true)
            }
        }
    }
}

fn cap(s: &str) -> String {
    if s.chars().count() <= OUTPUT_CAP {
        return s.to_string();
    }
    let head: String = s.chars().take(OUTPUT_CAP).collect();
    format!("{head}\n[truncated to {OUTPUT_CAP} characters]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(s: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), s.into()]
    }

    #[tokio::test]
    async fn echoes_stdin_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            run_cmd(&sh("cat"), dir.path(), Some("{\"a\":1}".into()), 5).await,
            ("{\"a\":1}".to_string(), false)
        );
        let (out, err) = run_cmd(&sh("echo boom >&2; exit 3"), dir.path(), None, 5).await;
        assert!(err && out.contains("boom") && out.contains('3'), "{out}");
        let (out, err) = run_cmd(&["/no/such/bin".to_string()], dir.path(), None, 5).await;
        assert!(err && out.contains("cannot start"), "{out}");
        let (out, err) = run_cmd(&[], dir.path(), None, 5).await;
        assert!(err && out == "empty command");
    }

    #[tokio::test]
    async fn hanging_command_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let (out, err) = run_cmd(&sh("sleep 5"), dir.path(), None, 1).await;
        assert!(err && out.contains("timed out"), "{out}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test]
    async fn caps_huge_output() {
        let dir = tempfile::tempdir().unwrap();
        let (out, err) = run_cmd(&sh("head -c 60000 /dev/zero | tr '\\0' a"), dir.path(), None, 5).await;
        assert!(!err && out.ends_with("[truncated to 50000 characters]"));
    }
}
