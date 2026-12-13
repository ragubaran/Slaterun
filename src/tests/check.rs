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
