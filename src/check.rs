use crate::config::{Config, SandboxFs, SandboxNet, Toolset};
use crate::tools::BUILTIN_TOOL_NAMES;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub table: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn check(cfg: &Config) -> Report {
    let mut report = Report::default();
    for name in cfg.functions.keys() {
        if BUILTIN_TOOL_NAMES.contains(&name.as_str()) {
            report.warnings.push(format!("function `{name}` collides with the built-in tool of the same name"));
        }
    }
    if cfg.sandbox.fs == SandboxFs::Off {
        report.warnings.push("sandbox.fs is `off`; shell, functions, scripts and MCP servers can write anywhere".into());
    } else {
        for (name, a) in &cfg.agents {
            if a.sandbox.as_ref().is_some_and(|s| s.fs == SandboxFs::Off) {
                report.warnings.push(format!("agent `{name}` sets sandbox.fs to `off`; its commands can write anywhere"));
            }
        }
    }
    for (name, a) in &cfg.agents {
        let sb = cfg.sandbox_for(a);
        let risky_tool = a.toolsets.iter().any(|t| matches!(t, Toolset::Shell { .. } | Toolset::Mcp { .. }));
        if sb.net == SandboxNet::Allow && risky_tool {
            report.warnings.push(format!(
                "agent `{name}` has sandbox.net: allow with a shell or MCP tool: unrestricted egress, no allowlist (consider net: proxy)"
            ));
        }
        if sb.net == SandboxNet::Proxy && sb.net_allow.is_empty() {
            report
                .warnings
                .push(format!("agent `{name}` has sandbox.net: proxy with no net_allow hosts: every connection will be refused"));
        }
    }
    for kind in cfg.board.keys() {
        let mut writers: Vec<&str> =
            cfg.agents.iter().filter(|(_, a)| a.writes.contains(kind)).map(|(n, _)| n.as_str()).collect();
        if cfg.run.post.contains_key(kind) {
            writers.insert(0, "run");
        }
        let woken: Vec<&str> =
            cfg.agents.iter().filter(|(_, a)| a.on.kind() == kind).map(|(n, _)| n.as_str()).collect();
        report.table.push(format!("{kind:<16} <- [{}]  -> [{}]", writers.join(", "), woken.join(", ")));
        let needed = !woken.is_empty() || cfg.run.until.as_deref() == Some(kind.as_str());
        if needed && writers.is_empty() {
            report.warnings.push(format!("kind `{kind}` is needed but nothing writes it"));
        }
    }
    if let Some(until) = &cfg.run.until {
        for (name, _) in cfg.agents.iter().filter(|(_, a)| a.model.is_some() && a.writes.contains(until)) {
            report.warnings.push(format!(
                "model agent `{name}` can end the run by writing `{until}`; let a script participant write it to verify completion"
            ));
        }
    }
    let graph: BTreeMap<String, Vec<String>> = cfg
        .agents
        .iter()
        .map(|(a, ac)| {
            let next = cfg
                .agents
                .iter()
                .filter(|(_, bc)| ac.writes.iter().any(|k| k == bc.on.kind()))
                .map(|(b, _)| b.clone())
                .collect();
            (a.clone(), next)
        })
        .collect();
    let mut seen_cycles = BTreeSet::new();
    for start in graph.keys() {
        if let Some(path) = cycle_from(start, &graph) {
            let members: BTreeSet<String> = path.iter().cloned().collect();
            if seen_cycles.insert(members) {
                report
                    .warnings
                    .push(format!("cycle: {} (bounded only by budget and loop detection)", path.join(" -> ")));
            }
        }
    }
    report
}

/// Shortest path from `start` back to itself, if any.
fn cycle_from(start: &str, graph: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    let mut prev: BTreeMap<String, String> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::from([start.to_string()]);
    let mut queue = VecDeque::from([start.to_string()]);
    while let Some(node) = queue.pop_front() {
        for next in &graph[&node] {
            if next == start {
                let mut path = vec![node.clone()];
                let mut cur = node.clone();
                while cur != start {
                    cur = prev[&cur].clone();
                    path.push(cur.clone());
                }
                path.reverse();
                path.push(start.to_string());
                return Some(path);
            }
            if seen.insert(next.clone()) {
                prev.insert(next.clone(), node.clone());
                queue.push_back(next.clone());
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "tests/check.rs"]
mod tests;
