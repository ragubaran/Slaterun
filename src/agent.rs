use crate::board::{self, Board, Entry, schema_for};
use crate::budget::Budget;
use crate::canon::canonical;
use crate::config::{AgentCfg, Config, ViewCfg};
use crate::effects::Effects;
use crate::log::Log;
use crate::loops::LoopDetector;
use crate::mcp::Mcp;
use crate::provider::{Msg, Providers, Request};
use crate::script::run_cmd;
use crate::tools::AgentTools;
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Everything one run needs. Refs are shared; owned fields are the run's mutable state.
pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub log: &'a Log,
    pub run_id: &'a str,
    pub providers: &'a Providers,
    pub client: &'a reqwest::Client,
    pub mcp: &'a Mcp,
    pub effects: Effects,
    pub budget: Budget,
    pub loops: LoopDetector,
    pub board: Board,
}

#[derive(Debug, PartialEq)]
pub enum StepEnd {
    Done,
    Budget(String),
    Loop(String),
}

pub fn system_prompt(cfg: &Config, agent: &AgentCfg) -> String {
    let mut s = agent.instruction.trim().to_string();
    if !s.is_empty() {
        s.push_str("\n\n");
    }
    s.push_str("You work on a shared board. The user message lists the board entries you can see. Add entries with the `post` tool.\nKinds you may post:\n");
    for k in &agent.writes {
        s.push_str(&format!("- {k}: {}\n", canonical(&schema_for(&cfg.board[k]))));
    }
    s.push_str("When you have nothing more to post, reply with a short final message and no tool calls.");
    s
}

/// Entries of the agent's `reads` kinds plus the trigger's kind, oldest first.
pub fn board_view(board: &Board, agent: &AgentCfg, trigger: &Entry) -> Vec<Entry> {
    let mut kinds = agent.reads.clone();
    if !kinds.contains(&trigger.kind) {
        kinds.push(trigger.kind.clone());
    }
    board.view(&kinds).into_iter().cloned().collect()
}

pub fn render_view(view: &[Entry], trigger: &Entry, limit: Option<&ViewCfg>) -> String {
    let mut s = String::from("Board (oldest first):\n");
    let collapse_count = match limit {
        Some(v) => {
            let unpinned = view.iter().filter(|e| !v.pin.contains(&e.kind)).count();
            if unpinned > v.max {
                let block = (v.max / 2).max(1);
                (unpinned - v.max).div_ceil(block) * block
            } else {
                0
            }
        }
        None => 0,
    };
    let mut remaining_to_collapse = collapse_count;
    let mut stretch: Vec<&Entry> = Vec::new();
    let flush_stretch = |s: &mut String, stretch: &mut Vec<&Entry>| {
        if stretch.is_empty() {
            return;
        }
        let first = stretch[0].n;
        let last = stretch[stretch.len() - 1].n;
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for e in stretch.iter() {
            *counts.entry(e.kind.as_str()).or_default() += 1;
        }
        let kinds = counts.into_iter().map(|(k, n)| format!("{n} {k}")).collect::<Vec<_>>().join(", ");
        let range = if first == last { format!("#{first}") } else { format!("#{first}-#{last}") };
        s.push_str(&format!("[{range} collapsed: {kinds}. Call read_entry to see one.]\n"));
        stretch.clear();
    };
    for e in view {
        let pinned = limit.is_some_and(|v| v.pin.contains(&e.kind));
        if !pinned && remaining_to_collapse > 0 {
            stretch.push(e);
            remaining_to_collapse -= 1;
        } else {
            flush_stretch(&mut s, &mut stretch);
            s.push_str(&format!("[#{} {} by {}] {}\n", e.n, e.kind, e.by, canonical(&e.data)));
        }
    }
    flush_stretch(&mut s, &mut stretch);
    s.push_str(&format!("\nYou were woken by entry #{}.", trigger.n));
    s
}

/// Deterministic `read_entry {n}` tool for agents with `view.max`: returns one readable entry.
pub fn read_entry(board: &Board, agent: &AgentCfg, trigger: &Entry, args: &Value) -> (String, bool) {
    let Some(n) = args["n"].as_u64().filter(|&n| n > 0) else {
        return ("invalid entry number `n`".into(), true);
    };
    let Some(entry) = board.get(n) else {
        return (format!("entry #{n} not found"), true);
    };
    if !agent.reads.contains(&entry.kind) && entry.kind != trigger.kind {
        return (format!("you may not read kind `{}`", entry.kind), true);
    }
    (format!("[#{} {} by {}] {}", entry.n, entry.kind, entry.by, canonical(&entry.data)), false)
}

/// Validates and writes one entry; a rejection is recorded and returned as an error result.
pub fn post(ctx: &mut Ctx<'_>, writer: &str, agent: &AgentCfg, args: &Value) -> Result<(String, bool)> {
    let kind = args["kind"].as_str().unwrap_or_default();
    let check = if agent.writes.iter().any(|k| k == kind) {
        board::validate(&ctx.cfg.board, kind, &args["data"])
    } else {
        Err(format!("you may only post: {}", agent.writes.join(", ")))
    };
    if let Err(why) = check {
        ctx.log.append(ctx.run_id, "board.reject", Some(writer), json!({"kind": kind, "data": args["data"], "why": why}))?;
        return Ok((format!("rejected: {why}"), true));
    }
    let entry = ctx.board.push(kind, args["data"].clone(), writer);
    ctx.log.append(ctx.run_id, "board.write", Some(writer), json!(entry))?;
    Ok((format!("posted #{}", entry.n), false))
}

pub async fn model_step(
    ctx: &mut Ctx<'_>,
    name: &str,
    agent: &AgentCfg,
    tools: &AgentTools,
    trigger: &Entry,
) -> Result<StepEnd> {
    let (cfg, log, run_id, client, providers, mcp) = (ctx.cfg, ctx.log, ctx.run_id, ctx.client, ctx.providers, ctx.mcp);
    let model = agent.model.as_deref().unwrap_or_default();
    let (provider, model_id) = providers.get(model)?;
    let price = cfg.models.get(model);
    let system = system_prompt(cfg, agent);
    let mut msgs = vec![Msg::User(render_view(&board_view(&ctx.board, agent, trigger), trigger, agent.view.as_ref()))];
    for _ in 0..agent.max_turns {
        let req = Request {
            model: model_id,
            system: &system,
            msgs: &msgs,
            tools: &tools.defs,
            max_tokens: agent.max_tokens,
            extra: &agent.extra,
            cache_key: name,
        };
        let (url, body) = provider.render(&req);
        if let Err(why) = ctx.budget.reserve(price, canonical(&body).len(), agent.max_tokens) {
            return Ok(StepEnd::Budget(why));
        }
        let request = json!({"url": url, "body": body});
        let (u, b) = (&url, &body);
        let (key, raw) =
            ctx.effects.run(log, run_id, "model.call", Some(name), request, move || provider.send(client, u, b)).await?;
        let reply = provider.parse(&raw)?;
        let cost = ctx.budget.settle(price, &reply.usage);
        log.append(run_id, "cost", Some(name), json!({"usd": cost, "total": ctx.budget.spent()}))?;
        if let Err(why) = ctx.loops.observe(name, &key, &raw, agent.loop_threshold) {
            return Ok(StepEnd::Loop(why));
        }
        msgs.push(Msg::Assistant { raw: reply.raw_assistant });
        if reply.calls.is_empty() {
            return Ok(StepEnd::Done);
        }
        for call in &reply.calls {
            let (output, is_error) = if call.name == "post" {
                post(ctx, name, agent, &call.args)?
            } else if call.name == "read_entry" && agent.view.is_some() {
                read_entry(&ctx.board, agent, trigger, &call.args)
            } else {
                let base = cfg.base_dir.as_path();
                let (n, a) = (&call.name, &call.args);
                let request = json!({"tool": call.name, "args": call.args});
                let (key, res) = ctx
                    .effects
                    .run(log, run_id, "tool.call", Some(name), request, move || tools.exec(mcp, base, n, a))
                    .await?;
                if let Err(why) = ctx.loops.observe(name, &key, &res, agent.loop_threshold) {
                    return Ok(StepEnd::Loop(why));
                }
                (res["output"].as_str().unwrap_or_default().to_string(), res["is_error"].as_bool().unwrap_or(true))
            };
            msgs.push(Msg::ToolResult { id: call.id.clone(), output, is_error });
        }
    }
    log.append(run_id, "step.max_turns", Some(name), json!({"max_turns": agent.max_turns}))?;
    Ok(StepEnd::Done)
}

pub async fn script_step(ctx: &mut Ctx<'_>, name: &str, agent: &AgentCfg, trigger: &Entry) -> Result<StepEnd> {
    let (cfg, log, run_id) = (ctx.cfg, ctx.log, ctx.run_id);
    let cmd: &[String] = agent.run.as_deref().unwrap_or_default();
    let input = json!({"trigger": trigger, "board": board_view(&ctx.board, agent, trigger)});
    let stdin = canonical(&input);
    let (base, timeout, sb) = (cfg.base_dir.as_path(), agent.timeout_secs, cfg.sandbox_for(agent).clone());
    let request = json!({"run": cmd, "input": input});
    let (key, res) = ctx
        .effects
        .run(log, run_id, "script.run", Some(name), request, move || async move {
            let (output, is_error) = run_cmd(cmd, base, Some(stdin), timeout, &sb).await;
            Ok::<Value, anyhow::Error>(json!({"output": output, "is_error": is_error}))
        })
        .await?;
    if let Err(why) = ctx.loops.observe(name, &key, &res, agent.loop_threshold) {
        return Ok(StepEnd::Loop(why));
    }
    if res["is_error"].as_bool().unwrap_or(true) {
        log.append(run_id, "script.error", Some(name), json!({"output": res["output"]}))?;
        return Ok(StepEnd::Done);
    }
    let output = res["output"].as_str().unwrap_or_default().to_string();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(args) => {
                post(ctx, name, agent, &args)?;
            }
            Err(e) => {
                log.append(run_id, "board.reject", Some(name), json!({"line": line, "why": e.to_string()}))?;
            }
        }
    }
    Ok(StepEnd::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;
    use std::path::Path;

    #[test]
    fn view_compaction_collapses_in_blocks_keeps_pinned_and_reads_entries() {
        let yaml = r#"
board:
  question: { text: string }
  finding: { claim: string }
  secret: { note: string }
  answer: { text: string }
agents:
  writer:
    model: ollama/m
    on: finding
    reads: [question, finding]
    writes: [answer]
    view: { max: 40, pin: [question] }
run: {}
"#;
        let cfg = parse(yaml, Path::new(".")).unwrap();
        let agent = &cfg.agents["writer"];
        let mut board = Board::default();
        board.push("question", json!({"text": "what?"}), "run");
        board.push("secret", json!({"note": "hidden"}), "run");
        let mut last = board.push("finding", json!({"claim": "f1"}), "r");
        for i in 2..=50 {
            last = board.push("finding", json!({"claim": format!("f{i}")}), "r");
        }

        // 50 unpinned findings + 1 pinned question with max: 40 -> collapse oldest 20 findings, keep 30 + pinned question.
        let view = board_view(&board, agent, &last);
        let rendered = render_view(&view, &last, agent.view.as_ref());
        assert!(rendered.contains("[#1 question by run]"), "{rendered}");
        assert!(rendered.contains("[#3-#22 collapsed: 20 finding. Call read_entry to see one.]"), "{rendered}");
        assert!(!rendered.contains("\"claim\":\"f20\""), "{rendered}");
        assert!(rendered.contains("[#23 finding by r]"), "{rendered}");
        assert!(rendered.contains("[#52 finding by r]"), "{rendered}");

        // read_entry returns a collapsed entry.
        let (out, err) = read_entry(&board, agent, &last, &json!({"n": 3}));
        assert!(!err);
        assert!(out.contains("[#3 finding by r]") && out.contains("f1"));

        // read_entry refuses a kind outside `reads`.
        let (out, err) = read_entry(&board, agent, &last, &json!({"n": 2}));
        assert!(err);
        assert!(out.contains("may not read kind `secret`"));

        // read_entry tool is offered only when `view` is configured.
        let tools = crate::tools::build(&cfg, agent, &[]).unwrap();
        assert!(tools.defs.iter().any(|d| d.name == "read_entry"));
    }
}
