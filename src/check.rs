use crate::config::{Config, SandboxFs};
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
mod tests {
    use super::*;
    use crate::config::parse;
    use std::path::Path;

    const CFG: &str = r#"
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
  orphan: { x: string }
agents:
  researcher: { model: ollama/m, on: question, writes: [finding] }
  critic: { model: ollama/m, on: finding, writes: [question] }
  writer: { model: ollama/m, on: { kind: finding, min: 2 }, writes: [answer] }
  lonely: { model: ollama/m, on: orphan, writes: [] }
run:
  post: { question: { text: "q" } }
  until: answer
"#;

    #[test]
    fn finds_each_cycle_once_and_unwritten_kinds() {
        let r = check(&parse(CFG, Path::new(".")).unwrap());
        let cycles: Vec<_> = r.warnings.iter().filter(|w| w.starts_with("cycle:")).collect();
        assert_eq!(cycles.len(), 1, "{:?}", r.warnings);
        assert!(cycles[0].contains("critic -> researcher -> critic"), "{}", cycles[0]);
        assert!(r.warnings.contains(&"kind `orphan` is needed but nothing writes it".to_string()));
        assert!(!r.warnings.contains(&"kind `answer` is needed but nothing writes it".to_string()));
    }

    #[test]
    fn table_shows_writers_and_woken_agents() {
        let r = check(&parse(CFG, Path::new(".")).unwrap());
        let finding = r.table.iter().find(|l| l.starts_with("finding")).unwrap();
        assert!(finding.contains("<- [researcher]") && finding.contains("-> [critic, writer]"), "{finding}");
        let question = r.table.iter().find(|l| l.starts_with("question")).unwrap();
        assert!(question.contains("<- [run, critic]"), "{question}");
    }

    #[test]
    fn self_loop_is_a_cycle() {
        let yaml = "board: {a: {}}\nagents:\n  echo: { model: ollama/m, on: a, writes: [a] }\nrun: {}\n";
        let r = check(&parse(yaml, Path::new(".")).unwrap());
        assert!(r.warnings.iter().any(|w| w.contains("echo -> echo")), "{:?}", r.warnings);
    }

    #[test]
    fn model_agent_that_writes_the_until_kind_is_a_warning() {
        let yaml = "board: {q: {}, done: {}}\nagents:\n  writer: { model: ollama/m, on: q, writes: [done] }\n  verify: { run: [./v], on: q, writes: [done] }\nrun: { until: done }\n";
        let r = check(&parse(yaml, Path::new(".")).unwrap());
        let gate: Vec<&str> = r.warnings.iter().map(String::as_str).filter(|w| w.contains("can end the run")).collect();
        assert_eq!(
            gate,
            ["model agent `writer` can end the run by writing `done`; let a script participant write it to verify completion"],
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn function_named_after_a_builtin_tool_is_a_warning() {
        let yaml = "board: {a: {}}\nfunctions:\n  think: { description: x, run: [./x] }\nagents:\n  echo: { model: ollama/m, on: a, writes: [] }\nrun: {}\n";
        let r = check(&parse(yaml, Path::new(".")).unwrap());
        assert!(r.warnings.contains(&"function `think` collides with the built-in tool of the same name".to_string()), "{:?}", r.warnings);
    }

    #[test]
    fn sandbox_off_is_a_warning_globally_or_per_agent() {
        let global = "sandbox: { fs: off }\nboard: {a: {}}\nagents:\n  echo: { model: ollama/m, on: a, writes: [] }\nrun: {}\n";
        let r = check(&parse(global, Path::new(".")).unwrap());
        assert!(r.warnings.iter().any(|w| w.contains("sandbox.fs is `off`")), "{:?}", r.warnings);

        let per_agent = "board: {a: {}}\nagents:\n  echo: { model: ollama/m, on: a, writes: [], sandbox: { fs: off } }\nrun: {}\n";
        let r = check(&parse(per_agent, Path::new(".")).unwrap());
        assert!(r.warnings.iter().any(|w| w.contains("agent `echo` sets sandbox.fs to `off`")), "{:?}", r.warnings);
    }
}
