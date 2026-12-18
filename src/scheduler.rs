use crate::agent::{Ctx, StepEnd, model_step, script_step};
use crate::board::Board;
use crate::budget::Budget;
use crate::config::{self, Config, Toolset};
use crate::effects::{Effects, Mode, Recorded};
use crate::log::Log;
use crate::loops::LoopDetector;
use crate::mcp::Mcp;
use crate::provider::{Providers, ToolDef};
use crate::tools::{self, AgentTools, ListedMcp};
use anyhow::{Result, anyhow, bail};
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub run_id: String,
    pub status: String,
    pub head: Option<String>,
}

/// Runs a config to completion. Errors inside the run end it with status `error`.
pub async fn run(cfg: &Config, config_text: &str, log: &Log, mode: Mode, replay_of: Option<&str>) -> Result<Outcome> {
    let run_id = log.start_run(config_text, replay_of)?;
    finish(cfg, log, run_id, mode).await
}

/// Continues a stopped or crashed run in a new run: serves the original's recorded effects in
/// order, then goes live. `cfg` must make the same requests up to that point (a higher budget is
/// fine); otherwise the new run ends with a `replay diverged` error.
pub async fn resume(log: &Log, run_id: &str, cfg: &Config, config_text: &str) -> Result<Outcome> {
    log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let recorded = Recorded::from_events(&log.events(run_id, 0)?);
    let new_id = log.start_resumed_run(config_text, run_id)?;
    finish(cfg, log, new_id, Mode::Resume(recorded)).await
}

/// Branches a run from event `at_seq` (`0..=last_seq`): replays recorded effects up to `at_seq`,
/// then switches to live execution with `cfg`.
pub async fn fork(log: &Log, run_id: &str, at_seq: i64, cfg: &Config, config_text: &str) -> Result<Outcome> {
    log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let events = log.events(run_id, 0)?;
    let max_seq = events.last().map(|e| e.seq).unwrap_or(0);
    if at_seq < 0 || at_seq > max_seq {
        bail!("fork seq {at_seq} is out of range for run `{run_id}` (0..={max_seq})");
    }
    let prefix: Vec<_> = events.into_iter().filter(|e| e.seq <= at_seq).collect();
    let recorded = Recorded::from_events(&prefix);
    let new_id = log.start_forked_run(config_text, run_id, at_seq)?;
    finish(cfg, log, new_id, Mode::Resume(recorded)).await
}

/// Runs `cfg` live for `model.call`s while serving tool and MCP results recorded in `from_run_id`.
pub async fn run_tools_recorded(log: &Log, from_run_id: &str, cfg: &Config, config_text: &str) -> Result<Outcome> {
    log.run(from_run_id)?.ok_or_else(|| anyhow!("no run `{from_run_id}`"))?;
    let recorded = Recorded::from_events(&log.events(from_run_id, 0)?);
    run(cfg, config_text, log, Mode::ToolsRecorded(recorded), None).await
}

async fn finish(cfg: &Config, log: &Log, run_id: String, mode: Mode) -> Result<Outcome> {
    // `ctrl_c` installs its handler on first poll, so it must be polled before `drive` starts.
    let ended = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => {
            log.append(&run_id, "run.stop", None, json!({"reason": "interrupted"})).map(|_| "interrupted".to_string())
        }
        ended = drive(cfg, log, &run_id, mode) => ended,
    };
    let (status, error) = match ended {
        Ok(status) => (status, None),
        Err(e) => ("error".to_string(), Some(format!("{e:#}"))),
    };
    log.append(&run_id, "run.end", None, json!({"status": status, "error": error}))?;
    log.finish(&run_id, &status)?;
    let head = log.run(&run_id)?.and_then(|(info, _)| info.head);
    Ok(Outcome { run_id, status, head })
}

/// Re-runs a recorded run from its own events. Identical means the same head ID.
pub async fn replay(log: &Log, run_id: &str) -> Result<(Outcome, bool)> {
    let (original, text) = log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let cfg = config::parse(&text, Path::new("."))?;
    let recorded = Recorded::from_events(&log.events(run_id, 0)?);
    let outcome = run(&cfg, &text, log, Mode::Replay(recorded), Some(run_id)).await?;
    let identical = outcome.head.is_some() && outcome.head == original.head;
    Ok((outcome, identical))
}

async fn drive(cfg: &Config, log: &Log, run_id: &str, mode: Mode) -> Result<String> {
    log.append(run_id, "run.start", None, json!({}))?;
    let providers = Providers::new(cfg);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(600)).build()?;
    let mut effects = Effects::new(mode);
    let mut mcp = Mcp::default();
    let mut agent_tools: BTreeMap<String, AgentTools> = BTreeMap::new();
    for (name, agent) in cfg.agents.iter().filter(|(_, a)| a.model.is_some()) {
        let mut listed = Vec::new();
        for ts in &agent.toolsets {
            if let Toolset::Mcp { command, args, approve } = ts {
                let slot = mcp.reserve();
                let base = cfg.base_dir.as_path();
                let sb = cfg.sandbox_for(agent);
                let m = &mut mcp;
                let request = json!({"command": command, "args": args});
                let (_, value) = effects
                    .run(log, run_id, "mcp.list", Some(name.as_str()), request, move || {
                        Mcp::connect(m, slot, command, args, base, sb)
                    })
                    .await?;
                let tools: Vec<ToolDef> = serde_json::from_value(value)?;
                listed.push(ListedMcp { slot, approve: *approve, tools });
            }
        }
        agent_tools.insert(name.clone(), tools::build(cfg, agent, &listed)?);
    }
    let mut ctx = Ctx {
        cfg,
        log,
        run_id,
        providers: &providers,
        client: &client,
        mcp: &mut mcp,
        effects,
        budget: Budget::new(&cfg.run.budget),
        loops: LoopDetector::default(),
        board: Board::default(),
    };
    for (kind, data) in &cfg.run.post {
        let entry = ctx.board.push(kind, data.clone(), "run");
        log.append(run_id, "board.write", None, json!(entry))?;
    }
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut scanned = 0;
    loop {
        while scanned < ctx.board.entries.len() {
            let kind = ctx.board.entries[scanned].kind.clone();
            if cfg.run.until.as_deref() == Some(kind.as_str()) {
                return Ok("done".into());
            }
            for (name, agent) in &cfg.agents {
                if agent.on.kind() == kind && ctx.board.count_upto(&kind, scanned) >= agent.on.min() {
                    queue.push_back((name.clone(), scanned));
                }
            }
            scanned += 1;
        }
        let Some((name, idx)) = queue.pop_front() else { return Ok("quiet".into()) };
        if let Err(why) = ctx.budget.step() {
            log.append(run_id, "run.stop", None, json!({"reason": why}))?;
            return Ok("budget".into());
        }
        let trigger = ctx.board.entries[idx].clone();
        log.append(run_id, "wake", Some(name.as_str()), json!({"entry": trigger.n}))?;
        let agent = &cfg.agents[&name];
        let end = match agent.model {
            Some(_) => model_step(&mut ctx, &name, agent, &agent_tools[&name], &trigger).await?,
            None => script_step(&mut ctx, &name, agent, &trigger).await?,
        };
        let (status, why) = match end {
            StepEnd::Done => continue,
            StepEnd::Budget(why) => ("budget", why),
            StepEnd::Loop(why) => ("loop", why),
        };
        log.append(run_id, "run.stop", None, json!({"reason": why}))?;
        return Ok(status.into());
    }
}

#[cfg(test)]
#[path = "tests/scheduler.rs"]
mod tests;
