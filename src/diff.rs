//! Per-run and per-event comparison (`slaterun diff <old> <new>`).
//!
//! Aligns two runs by their BLAKE3 event IDs first (giving the exact shared prefix in O(N) time),
//! then computes LCS diffs over board writes and external effects after the divergence point, plus
//! token, cost, and wall-clock deltas.

use crate::canon::canonical;
use crate::log::{Event, Log};
use anyhow::{Result, anyhow};
use serde::Serialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TokenTotals {
    pub model_calls: usize,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffReport {
    pub old_run_id: String,
    pub new_run_id: String,
    pub identical: bool,
    pub old_status: String,
    pub new_status: String,
    pub shared_prefix_events: usize,
    pub first_diverged_seq: Option<i64>,
    pub old_events: usize,
    pub new_events: usize,
    pub old_cost_usd: f64,
    pub new_cost_usd: f64,
    pub cost_delta_usd: f64,
    pub old_duration_ms: i64,
    pub new_duration_ms: i64,
    pub duration_delta_ms: i64,
    pub old_tokens: TokenTotals,
    pub new_tokens: TokenTotals,
    pub board_changes: Vec<String>,
    pub effect_changes: Vec<String>,
}

/// Loads two runs from `log` and computes their diff.
pub fn diff_runs(log: &Log, old_id: &str, new_id: &str) -> Result<DiffReport> {
    let (old_info, _) = log.run(old_id)?.ok_or_else(|| anyhow!("no run `{old_id}`"))?;
    let (new_info, _) = log.run(new_id)?.ok_or_else(|| anyhow!("no run `{new_id}`"))?;
    let old_events = log.events(old_id, 0)?;
    let new_events = log.events(new_id, 0)?;
    Ok(diff_events(old_id, &old_info.status, &old_events, new_id, &new_info.status, &new_events))
}

/// Pure diff over two runs' event chains.
pub fn diff_events(
    old_id: &str,
    old_status: &str,
    old: &[Event],
    new_id: &str,
    new_status: &str,
    new: &[Event],
) -> DiffReport {
    let shared = old.iter().zip(new.iter()).take_while(|(a, b)| !a.id.is_empty() && a.id == b.id).count();
    let identical = old.len() == new.len() && shared == old.len() && old_status == new_status;
    let first_diverged_seq = if identical { None } else { Some(shared as i64 + 1) };

    let old_cost = last_cost(old);
    let new_cost = last_cost(new);
    let old_dur = duration_ms(old);
    let new_dur = duration_ms(new);

    let old_board: Vec<String> = old[shared..].iter().filter_map(board_line).collect();
    let new_board: Vec<String> = new[shared..].iter().filter_map(board_line).collect();
    let board_changes = lcs_diff(&old_board, &new_board);

    let old_fx: Vec<String> = old[shared..].iter().filter_map(effect_line).collect();
    let new_fx: Vec<String> = new[shared..].iter().filter_map(effect_line).collect();
    let effect_changes = lcs_diff(&old_fx, &new_fx);

    DiffReport {
        old_run_id: old_id.to_string(),
        new_run_id: new_id.to_string(),
        identical,
        old_status: old_status.to_string(),
        new_status: new_status.to_string(),
        shared_prefix_events: shared,
        first_diverged_seq,
        old_events: old.len(),
        new_events: new.len(),
        old_cost_usd: old_cost,
        new_cost_usd: new_cost,
        cost_delta_usd: new_cost - old_cost,
        old_duration_ms: old_dur,
        new_duration_ms: new_dur,
        duration_delta_ms: new_dur - old_dur,
        old_tokens: tokens_of(old),
        new_tokens: tokens_of(new),
        board_changes,
        effect_changes,
    }
}

pub fn format_report(r: &DiffReport) -> String {
    let mut out = String::new();
    let verdict = match r.first_diverged_seq {
        None => "identical".to_string(),
        Some(seq) => format!("diverged at seq #{seq} (shared prefix: {} events)", r.shared_prefix_events),
    };
    out.push_str(&format!("diff {} -> {}: {verdict}\n", r.old_run_id, r.new_run_id));
    out.push_str(&format!(
        "status:   {} -> {} (events: {} -> {})\n",
        r.old_status, r.new_status, r.old_events, r.new_events
    ));
    out.push_str(&format!(
        "cost:     ${:.4} -> ${:.4} ({:+.4})\n",
        r.old_cost_usd, r.new_cost_usd, r.cost_delta_usd
    ));
    out.push_str(&format!(
        "tokens:   in {} -> {} ({:+}), out {} -> {} ({:+}), cached {} -> {}\n",
        r.old_tokens.input,
        r.new_tokens.input,
        r.new_tokens.input as i64 - r.old_tokens.input as i64,
        r.old_tokens.output,
        r.new_tokens.output,
        r.new_tokens.output as i64 - r.old_tokens.output as i64,
        r.old_tokens.cache_read,
        r.new_tokens.cache_read,
    ));
    out.push_str(&format!(
        "duration: {}ms -> {}ms ({:+}ms)\n",
        r.old_duration_ms, r.new_duration_ms, r.duration_delta_ms
    ));
    for (title, lines) in [("board changes", &r.board_changes), ("effect changes", &r.effect_changes)] {
        out.push_str(&format!("{title}\n"));
        if lines.is_empty() {
            out.push_str("  none\n");
        } else {
            for line in lines {
                out.push_str(&format!("  {line}\n"));
            }
        }
    }
    out
}

fn last_cost(events: &[Event]) -> f64 {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "cost")
        .and_then(|e| e.payload["total"].as_f64())
        .unwrap_or(0.0)
}

fn duration_ms(events: &[Event]) -> i64 {
    match (events.first(), events.last()) {
        (Some(first), Some(last)) => (last.ts_ms - first.ts_ms).max(0),
        _ => 0,
    }
}

fn tokens_of(events: &[Event]) -> TokenTotals {
    let mut t = TokenTotals::default();
    for e in events.iter().filter(|e| e.kind == "model.call") {
        t.model_calls += 1;
        let u = &e.payload["result"]["usage"];
        if let Some(prompt) = u["prompt_tokens"].as_u64() {
            let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
            t.input += prompt.saturating_sub(cached);
            t.cache_read += cached;
            t.output += u["completion_tokens"].as_u64().unwrap_or(0);
        } else {
            t.input += u["input_tokens"].as_u64().unwrap_or(0);
            t.output += u["output_tokens"].as_u64().unwrap_or(0);
            t.cache_read += u["cache_read_input_tokens"].as_u64().unwrap_or(0);
            t.cache_write += u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        }
    }
    t
}

fn board_line(e: &Event) -> Option<String> {
    if e.kind != "board.write" {
        return None;
    }
    let kind = e.payload["kind"].as_str().unwrap_or_default();
    let by = e.payload["by"].as_str().unwrap_or_default();
    Some(format!("{kind} by {by}: {}", canonical(&e.payload["data"])))
}

fn effect_line(e: &Event) -> Option<String> {
    let ag = e.agent.as_deref().unwrap_or("-");
    match e.kind.as_str() {
        "model.call" => {
            let model = e.payload["request"]["body"]["model"].as_str().unwrap_or_default();
            Some(format!("model.call {ag} ({model})"))
        }
        "tool.call" => {
            let tool = e.payload["request"]["tool"].as_str().unwrap_or_default();
            let err = if e.payload["result"]["is_error"].as_bool().unwrap_or(false) { " [err]" } else { "" };
            Some(format!("tool.call {ag} {tool} {}{err}", canonical(&e.payload["request"]["args"])))
        }
        "script.run" => {
            let err = if e.payload["result"]["is_error"].as_bool().unwrap_or(false) { " [err]" } else { "" };
            Some(format!("script.run {ag}{err}"))
        }
        "mcp.list" => {
            let cmd = e.payload["request"]["command"].as_str().unwrap_or_default();
            Some(format!("mcp.list {ag} ({cmd})"))
        }
        _ => None,
    }
}

/// Largest `old x new` table `lcs_diff` builds (about 32 MB at 8 bytes a cell).
const LCS_MAX_CELLS: usize = 4_000_000;

/// LCS line diff emitting only `- <old>` and `+ <new>` changes in order.
fn lcs_diff(old: &[String], new: &[String]) -> Vec<String> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    let (n, m) = (old.len(), new.len());
    if n * m > LCS_MAX_CELLS {
        // ponytail: past this size the table costs too much memory; show the middle as one replaced block.
        let mut all = vec![format!("~ {n} x {m} entries differ; too large to align, shown as one replaced block")];
        all.extend(old.iter().map(|o| format!("- {o}")));
        all.extend(new.iter().map(|x| format!("+ {x}")));
        return all;
    }
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old[i] == new[j] { 1 + dp[i + 1][j + 1] } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            changes.push(format!("- {}", old[i]));
            i += 1;
        } else {
            changes.push(format!("+ {}", new[j]));
            j += 1;
        }
    }
    while i < n {
        changes.push(format!("- {}", old[i]));
        i += 1;
    }
    while j < m {
        changes.push(format!("+ {}", new[j]));
        j += 1;
    }
    changes
}

#[cfg(test)]
#[path = "tests/diff.rs"]
mod tests;
