use crate::config::SandboxCfg;
use crate::netproxy::NetEvent;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

pub const OUTPUT_CAP: usize = 50_000;

/// Worst case 4 bytes per character, plus one so a stream exactly at the cap still reads clean.
const READ_CAP: usize = OUTPUT_CAP * 4 + 1;

/// Runs `cmd` in `cwd` with `stdin` under `sb`. Never fails: errors and timeouts return `(message, true)`.
/// The whole process group is killed on timeout, not just the direct child, so a pipeline or a
/// command that forks its own children doesn't leak them. `net.request` events (`sandbox.net: proxy` only)
/// come back alongside the result so the caller can log them next to it.
pub async fn run_cmd(
    cmd: &[String],
    cwd: &Path,
    stdin: Option<String>,
    timeout_secs: u64,
    sb: &SandboxCfg,
) -> (String, bool, Vec<NetEvent>) {
    let Some((program, args)) = cmd.split_first() else { return ("empty command".into(), true, Vec::new()) };
    let (mut command, mut proxy) = match crate::sandbox::command(program, args, cwd, sb).await {
        Ok(c) => c,
        Err(e) => return (format!("cannot sandbox {program}: {e}"), true, Vec::new()),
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
        Err(e) => return (format!("cannot start {program}: {e}"), true, Vec::new()),
    };
    let pid = child.id();
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let work = async move {
        // Write while reading: a child that fills its output pipe before it drains stdin would otherwise deadlock.
        let write = async {
            if let Some(mut pipe) = stdin_pipe {
                let _ = pipe.write_all(stdin.unwrap_or_default().as_bytes()).await;
            }
        };
        let ((), stdout_buf, stderr_buf) =
            tokio::join!(write, read_capped(stdout_pipe, READ_CAP), read_capped(stderr_pipe, READ_CAP));
        (child.wait().await, stdout_buf, stderr_buf)
    };
    let (output, is_error) = match tokio::time::timeout(Duration::from_secs(timeout_secs), work).await {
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
    };
    // Drain after the child has exited: every connection it could have made through the proxy is finished by
    // then, so this sees the complete, final set of `net.request` events for this one command.
    let events = if sb.net_log { proxy.as_mut().map(crate::netproxy::NetProxy::drain_events).unwrap_or_default() } else { Vec::new() };
    (output, is_error, events)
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
#[path = "tests/script.rs"]
mod tests;
