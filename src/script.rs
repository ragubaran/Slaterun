use crate::config::SandboxCfg;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

pub const OUTPUT_CAP: usize = 50_000;

/// Worst case 4 bytes per character, plus one so a stream exactly at the cap still reads clean.
const READ_CAP: usize = OUTPUT_CAP * 4 + 1;

/// Runs `cmd` in `cwd` with `stdin` under `sb`. Never fails: errors and timeouts return `(message, true)`.
/// The whole process group is killed on timeout, not just the direct child, so a pipeline or a
/// command that forks its own children doesn't leak them.
pub async fn run_cmd(cmd: &[String], cwd: &Path, stdin: Option<String>, timeout_secs: u64, sb: &SandboxCfg) -> (String, bool) {
    let Some((program, args)) = cmd.split_first() else { return ("empty command".into(), true) };
    let mut command = match crate::sandbox::command(program, args, cwd, sb) {
        Ok(c) => c,
        Err(e) => return (format!("cannot sandbox {program}: {e}"), true),
    };
    let spawned = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return (format!("cannot start {program}: {e}"), true),
    };
    let pid = child.id();
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let work = async move {
        if let Some(mut pipe) = stdin_pipe {
            let _ = pipe.write_all(stdin.unwrap_or_default().as_bytes()).await;
        }
        let (stdout_buf, stderr_buf) =
            tokio::join!(read_capped(stdout_pipe, READ_CAP), read_capped(stderr_pipe, READ_CAP));
        (child.wait().await, stdout_buf, stderr_buf)
    };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), work).await {
        Err(_) => {
            if let Some(pid) = pid {
                // SAFETY: killpg with a valid pgid (set via process_group(0) above) and a signal number.
                unsafe {
                    libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            (format!("timed out after {timeout_secs}s"), true)
        }
        Ok((Err(e), _, _)) => (format!("wait failed: {e}"), true),
        Ok((Ok(status), stdout_buf, stderr_buf)) => {
            let stdout = String::from_utf8_lossy(&stdout_buf);
            if status.success() {
                (cap(&stdout), false)
            } else {
                (cap(&format!("{}\n{stdout}{}", status, String::from_utf8_lossy(&stderr_buf))), true)
            }
        }
    }
}

/// Reads at most `limit` bytes. A command that keeps writing past that stalls on a full pipe
/// instead of growing memory without bound; the caller's overall timeout still applies.
async fn read_capped<R: AsyncRead + Unpin>(mut r: R, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while buf.len() < limit {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    buf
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
        use crate::config::{SandboxFs, SandboxNet};
        let dir = tempfile::tempdir().unwrap();
        let sb = SandboxCfg::default();
        assert_eq!(
            run_cmd(&sh("cat"), dir.path(), Some("{\"a\":1}".into()), 5, &sb).await,
            ("{\"a\":1}".to_string(), false)
        );
        let (out, err) = run_cmd(&sh("echo boom >&2; exit 3"), dir.path(), None, 5, &sb).await;
        assert!(err && out.contains("boom") && out.contains('3'), "{out}");
        let unsandboxed = SandboxCfg { fs: SandboxFs::Off, net: SandboxNet::Allow, ..Default::default() };
        let (out, err) = run_cmd(&["/no/such/bin".to_string()], dir.path(), None, 5, &unsandboxed).await;
        assert!(err && out.contains("cannot start"), "{out}");
        let (out, err) = run_cmd(&[], dir.path(), None, 5, &sb).await;
        assert!(err && out == "empty command");
    }

    #[tokio::test]
    async fn hanging_command_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let (out, err) = run_cmd(&sh("sleep 5"), dir.path(), None, 1, &SandboxCfg::default()).await;
        assert!(err && out.contains("timed out"), "{out}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test]
    async fn caps_huge_output() {
        let dir = tempfile::tempdir().unwrap();
        let (out, err) = run_cmd(&sh("head -c 60000 /dev/zero | tr '\\0' a"), dir.path(), None, 5, &SandboxCfg::default()).await;
        assert!(!err && out.ends_with("[truncated to 50000 characters]"));
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let (out, err) = run_cmd(&sh(&script), dir.path(), None, 1, &SandboxCfg::default()).await;
        assert!(err && out.contains("timed out"), "{out}");
        let pid: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
        assert!(!alive, "sleep pid {pid} is still alive after the timeout");
    }
}
