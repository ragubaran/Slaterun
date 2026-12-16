use crate::canon::canonical;
use crate::config::{self, Config};
use crate::log::{Event, Log};
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// What `slaterun audit` prints. `repeated` is informational; `failures` and `completion` fail it.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub repeated: Vec<String>,
    pub failures: Vec<String>,
    pub completion: Option<String>,
    pub summary: String,
}

impl Report {
    pub fn clean(&self) -> bool {
        self.failures.is_empty() && self.completion.is_none()
    }
}

/// Loads a run and the config it ran with, then audits it. A resumed run is split at the number
/// of effects its original recorded.
pub fn audit_run(log: &Log, run_id: &str) -> Result<Report> {
    let (info, text) = log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let cfg = config::parse(&text, Path::new("."))?;
    let resume_at = match &info.resumed_from {
        Some(from) => {
            let cutoff = info.fork_seq.unwrap_or(i64::MAX);
            Some(
                log.events(from, 0)?
                    .iter()
                    .filter(|e| e.seq <= cutoff && e.payload.get("effect_key").is_some())
                    .count(),
            )
        }
        None => None,
    };
    Ok(audit(&cfg, &log.events(run_id, 0)?, resume_at))
}

struct Seen<'a> {
    label: String,
    agents: BTreeSet<&'a str>,
    count: usize,
    first_live: bool,
    redone: usize,
}

/// Checks one run's events for repeated work, unresolved failures and an unverified finish.
/// `resume_at` is how many effects a resumed run served from its original's record.
pub fn audit(cfg: &Config, events: &[Event], resume_at: Option<usize>) -> Report {
    let p = |e: &Event, k: &str| e.payload[k].as_str().unwrap_or_default().to_string();
    let is_script = |name: &str| cfg.agents.get(name).is_some_and(|a| a.run.is_some());
    let failed = |v: &Value| v["is_error"].as_bool().unwrap_or(true);
    let mut r = Report::default();
    let (mut script_entries, mut denials, mut rejects, mut tool_errors, mut max_turns) = (0, 0, 0, 0, 0);
    let mut order: Vec<&str> = Vec::new();
    let mut seen: HashMap<&str, Seen> = HashMap::new();
    let mut effects = 0;
    for (i, e) in events.iter().enumerate() {
        let later = &events[i + 1..];
        let request = &e.payload["request"];
        let result = &e.payload["result"];
        match e.kind.as_str() {
            "tool.call" | "script.run" => {
                let key = e.payload["effect_key"].as_str().unwrap_or_default();
                let live = resume_at.is_some_and(|at| effects >= at);
                let label = match e.kind.as_str() {
                    "tool.call" => format!("tool.call {} {}", request["tool"].as_str().unwrap_or_default(), canonical(&request["args"])),
                    _ => format!("script.run {}", agent(e)),
                };
                let s = seen.entry(key).or_insert_with(|| {
                    order.push(key);
                    Seen { label, agents: BTreeSet::new(), count: 0, first_live: live, redone: 0 }
                });
                s.count += 1;
                s.agents.insert(agent(e));
                if s.count > 1 && live && !s.first_live {
                    s.redone += 1;
                }
                if e.kind == "tool.call" && failed(result) {
                    let output = result["output"].as_str().unwrap_or_default();
                    if output.starts_with("denied by") {
                        denials += 1;
                    } else {
                        tool_errors += 1;
                        let tool = request["tool"].as_str().unwrap_or_default();
                        let fixed = later.iter().any(|l| {
                            l.kind == "tool.call" && agent(l) == agent(e) && l.payload["request"]["tool"] == tool && !failed(&l.payload["result"])
                        });
                        if !fixed {
                            r.failures.push(format!("seq {}: tool.call `{tool}` by {} failed: {}", e.seq, agent(e), short(output)));
                        }
                    }
                }
            }
            "board.reject" => {
                rejects += 1;
                let kind = p(e, "kind");
                let fixed = later.iter().any(|l| l.kind == "board.write" && agent(l) == agent(e) && (kind.is_empty() || p(l, "kind") == kind));
                if !fixed {
                    let what = if kind.is_empty() { "output line".to_string() } else { format!("`{kind}`") };
                    r.failures.push(format!("seq {}: board.reject {what} by {}: {}", e.seq, agent(e), p(e, "why")));
                }
            }
            "board.write" if is_script(&p(e, "by")) => script_entries += 1,
            "script.error" => {
                let fixed = later.iter().any(|l| l.kind == "script.run" && agent(l) == agent(e) && !failed(&l.payload["result"]));
                if !fixed {
                    r.failures.push(format!("seq {}: script.error by {}: {}", e.seq, agent(e), short(&p(e, "output"))));
                }
            }
            "step.max_turns" => {
                max_turns += 1;
                r.failures.push(format!("seq {}: step.max_turns: {} stopped after {} turns", e.seq, agent(e), e.payload["max_turns"]));
            }
            _ => {}
        }
        if e.payload.get("effect_key").is_some() {
            effects += 1;
        }
    }
    for key in order {
        let s = &seen[key];
        if s.count > 1 {
            let agents: Vec<&str> = s.agents.iter().copied().collect();
            let redone = if s.redone > 0 { format!(" ({} after resume)", s.redone) } else { String::new() };
            r.repeated.push(format!("{} x{} by {}{redone}", s.label, s.count, agents.join(", ")));
        }
    }
    let status = events.iter().rev().find(|e| e.kind == "run.end").map(|e| p(e, "status"));
    let until = cfg.run.until.as_deref();
    r.completion = match (status.as_deref(), until) {
        (None, _) => Some("incomplete: no run.end (crashed, or still running)".into()),
        (Some("done"), Some(until)) => {
            let last = events.iter().rev().find(|e| e.kind == "board.write" && p(e, "kind") == until);
            let by = last.map(|e| p(e, "by")).unwrap_or_default();
            let model = cfg.agents.get(&by).is_some_and(|a| a.model.is_some());
            model.then(|| format!("done, but `{until}` was written by model agent `{by}` (unverified)"))
        }
        (Some("done" | "quiet"), None) => None,
        (Some("quiet"), Some(until)) => Some(format!("quiet: `{until}` was never written")),
        (Some(status), _) => {
            let stop = events.iter().rev().find(|e| e.kind == "run.stop").map(|e| p(e, "reason"));
            let end = events.iter().rev().find(|e| e.kind == "run.end").map(|e| p(e, "error"));
            match stop.or(end).filter(|why| !why.is_empty()) {
                Some(why) => Some(format!("incomplete: {status} ({why})")),
                None => Some(format!("incomplete: {status}")),
            }
        }
    };
    let loops = usize::from(status.as_deref() == Some("loop"));
    r.summary = format!(
        "rules: {script_entries} entries from scripts, {denials} denials | agent: {rejects} rejects, {tool_errors} tool errors, {max_turns} max_turns, {loops} loops"
    );
    r
}

fn agent(e: &Event) -> &str {
    e.agent.as_deref().unwrap_or_default()
}

/// First line, at most 80 characters.
fn short(s: &str) -> String {
    s.lines().next().unwrap_or_default().chars().take(80).collect()
}

#[cfg(test)]
#[path = "tests/audit.rs"]
mod tests;
