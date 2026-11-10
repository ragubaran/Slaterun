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
        Some(from) => Some(log.events(from, 0)?.iter().filter(|e| e.payload.get("effect_key").is_some()).count()),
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
mod tests {
    use super::*;
    use crate::config::parse;
    use serde_json::{Value, json};
    use std::path::Path;

    const CFG: &str = r#"
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
agents:
  researcher: { model: ollama/m, on: question, writes: [finding] }
  writer: { model: ollama/m, on: finding, writes: [answer] }
  verify: { run: [./v], on: answer, writes: [answer] }
run:
  until: answer
"#;

    fn ev(kind: &str, agent: Option<&str>, payload: Value) -> Event {
        let agent = agent.map(str::to_string);
        Event { seq: 0, id: String::new(), parent: None, kind: kind.into(), agent, payload, ts_ms: 0 }
    }

    fn tool(agent: &str, key: &str, name: &str, is_error: bool, output: &str) -> Event {
        let result = json!({"output": output, "is_error": is_error, "approved_by": "policy"});
        ev("tool.call", Some(agent), json!({"effect_key": key, "request": {"tool": name, "args": {"path": "a"}}, "result": result}))
    }

    fn write(by: &str, n: u64, kind: &str) -> Event {
        ev("board.write", Some(by), json!({"n": n, "kind": kind, "data": {}, "by": by}))
    }

    fn end(status: &str) -> Event {
        ev("run.end", None, json!({"status": status, "error": null}))
    }

    /// Gives events their 1-based seq, as the log does.
    fn numbered(mut events: Vec<Event>) -> Vec<Event> {
        for (i, e) in events.iter_mut().enumerate() {
            e.seq = i as i64 + 1;
        }
        events
    }

    fn cfg() -> Config {
        parse(CFG, Path::new(".")).unwrap()
    }

    #[test]
    fn flags_repeated_work_an_unresolved_reject_and_a_model_written_finish() {
        let events = numbered(vec![
            tool("researcher", "k1", "read_file", false, "text"),
            tool("researcher", "k1", "read_file", false, "text"),
            ev("board.reject", Some("researcher"), json!({"kind": "finding", "data": {}, "why": "field `claim` missing"})),
            write("writer", 1, "answer"),
            end("done"),
        ]);
        let r = audit(&cfg(), &events, None);
        assert_eq!(r.repeated, [r#"tool.call read_file {"path":"a"} x2 by researcher"#]);
        assert_eq!(r.failures, ["seq 3: board.reject `finding` by researcher: field `claim` missing"]);
        assert_eq!(r.completion.as_deref(), Some("done, but `answer` was written by model agent `writer` (unverified)"));
        assert_eq!(r.summary, "rules: 0 entries from scripts, 0 denials | agent: 1 rejects, 0 tool errors, 0 max_turns, 0 loops");
    }

    #[test]
    fn fixed_failures_and_a_script_verdict_audit_clean() {
        let events = numbered(vec![
            ev("board.reject", Some("researcher"), json!({"kind": "finding", "data": {}, "why": "x"})),
            tool("researcher", "k1", "read_file", true, "read failed"),
            tool("researcher", "k2", "read_file", false, "text"),
            tool("researcher", "k3", "shell", true, "denied by policy"),
            write("researcher", 1, "finding"),
            ev("script.error", Some("verify"), json!({"output": "boom"})),
            ev("script.run", Some("verify"), json!({"effect_key": "k4", "request": {}, "result": {"output": "", "is_error": false}})),
            write("verify", 2, "answer"),
            end("done"),
        ]);
        let r = audit(&cfg(), &events, None);
        assert_eq!((r.failures.len(), r.completion.clone()), (0, None), "{r:?}");
        assert_eq!(r.summary, "rules: 1 entries from scripts, 1 denials | agent: 1 rejects, 1 tool errors, 0 max_turns, 0 loops");
    }

    #[test]
    fn marks_work_redone_after_a_resume_and_reports_why_a_run_stopped() {
        let events = numbered(vec![
            tool("researcher", "k1", "read_file", false, "text"),
            tool("researcher", "k1", "read_file", false, "text"),
            ev("step.max_turns", Some("researcher"), json!({"max_turns": 20})),
            ev("run.stop", None, json!({"reason": "steps 1 reached"})),
            end("budget"),
        ]);
        let r = audit(&cfg(), &events, Some(1));
        assert_eq!(r.repeated, [r#"tool.call read_file {"path":"a"} x2 by researcher (1 after resume)"#]);
        assert_eq!(r.failures, ["seq 3: step.max_turns: researcher stopped after 20 turns"]);
        assert_eq!(r.completion.as_deref(), Some("incomplete: budget (steps 1 reached)"));
        let crashed = audit(&cfg(), &numbered(vec![write("researcher", 1, "finding")]), None);
        assert_eq!(crashed.completion.as_deref(), Some("incomplete: no run.end (crashed, or still running)"));
    }
}
