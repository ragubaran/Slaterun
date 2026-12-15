//! Trace-to-test fixtures (`slaterun test add` / `slaterun test`) and `--tools-recorded` checks.
//!
//! Each fixture is a self-contained JSON file storing a run's config, expected status, expected
//! BLAKE3 head hash, and recorded events so CI can replay and audit it offline with zero API keys.

use crate::audit;
use crate::config;
use crate::diff;
use crate::effects::{Mode, Recorded};
use crate::log::{Event, Log};
use crate::scheduler;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fixture {
    pub name: String,
    pub source_run_id: String,
    pub expected_status: String,
    pub expected_head: Option<String>,
    pub config: String,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaseOutcome {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// Exports `run_id` from `log` into `<dir>/<name>.json`.
pub fn add_fixture(log: &Log, run_id: &str, dir: &Path, name: Option<&str>) -> Result<PathBuf> {
    let (info, cfg_text) = log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let events = log.events(run_id, 0)?;
    if events.is_empty() || info.head.is_none() {
        bail!("run `{run_id}` has no recorded head event to freeze");
    }
    let raw_name = name.unwrap_or(run_id).trim();
    if raw_name.is_empty() || raw_name.contains('/') || raw_name.contains('\\') || raw_name.contains("..") {
        bail!("invalid fixture name `{raw_name}`");
    }
    let stem = raw_name.strip_suffix(".json").unwrap_or(raw_name);
    // An empty or dotted stem writes `.json`, which `run_suite` would silently skip.
    if stem.is_empty() || stem.starts_with('.') {
        bail!("invalid fixture name `{raw_name}`");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(format!("{stem}.json"));
    let fixture = Fixture {
        name: stem.to_string(),
        source_run_id: run_id.to_string(),
        expected_status: info.status,
        expected_head: info.head,
        config: cfg_text,
        events,
    };
    let json = serde_json::to_string_pretty(&fixture)?;
    std::fs::write(&path, format!("{json}\n")).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Runs all `.json` fixtures in `dir`.
///
/// - When `tools_recorded_cfg` is `None`: offline exact replay asserting identical head hash,
///   matching status, and (unless `allow_unverified`) a clean `slaterun audit`.
/// - When `tools_recorded_cfg` is `Some(cfg_path)`: runs `cfg_path`'s models live while serving
///   recorded `tool.call` and `mcp.list` outputs from each fixture, asserting expected status and
///   clean `audit`, and reporting cost/event deltas.
pub async fn run_suite(
    dir: &Path,
    tools_recorded_cfg: Option<&Path>,
    allow_unverified: bool,
) -> Result<Vec<CaseOutcome>> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("read test directory {}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    if paths.is_empty() {
        bail!("no `.json` test fixtures found in {}", dir.display());
    }
    let override_cfg = match tools_recorded_cfg {
        Some(p) => Some(config::load(p)?),
        None => None,
    };
    let tmp_log = Log::open_in_memory()?;
    let mut results = Vec::with_capacity(paths.len());
    for path in paths {
        let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let fixture: Fixture = serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        results.push(run_one(&tmp_log, &fixture, override_cfg.as_ref(), allow_unverified).await?);
    }
    Ok(results)
}

async fn run_one(
    log: &Log,
    fixture: &Fixture,
    override_cfg: Option<&(config::Config, String)>,
    allow_unverified: bool,
) -> Result<CaseOutcome> {
    let recorded = Recorded::from_events(&fixture.events);
    let mut reasons = Vec::new();
    let detail = if let Some((cfg, cfg_text)) = override_cfg {
        let out = scheduler::run(cfg, cfg_text, log, Mode::ToolsRecorded(recorded), None).await?;
        let fresh_events = log.events(&out.run_id, 0)?;
        if out.status != fixture.expected_status {
            reasons.push(format!("status `{}` != expected `{}`", out.status, fixture.expected_status));
        }
        let report = audit::audit(cfg, &fresh_events, None);
        if !allow_unverified && !report.clean() {
            reasons.extend(audit_problems(&report));
        }
        let d = diff::diff_events(
            &fixture.source_run_id,
            &fixture.expected_status,
            &fixture.events,
            &out.run_id,
            &out.status,
            &fresh_events,
        );
        if reasons.is_empty() {
            format!("ok (tools-recorded: events {} -> {}, cost {:+.4})", d.old_events, d.new_events, d.cost_delta_usd)
        } else {
            reasons.join("; ")
        }
    } else {
        let cfg = config::parse(&fixture.config, Path::new("."))?;
        let out = scheduler::run(&cfg, &fixture.config, log, Mode::Replay(recorded), Some(&fixture.source_run_id)).await?;
        let fresh_events = log.events(&out.run_id, 0)?;
        if out.status != fixture.expected_status {
            reasons.push(format!("status `{}` != expected `{}`", out.status, fixture.expected_status));
        }
        if out.head != fixture.expected_head {
            reasons.push(format!(
                "head {:?} != expected {:?}",
                out.head.as_deref().unwrap_or_default(),
                fixture.expected_head.as_deref().unwrap_or_default()
            ));
        }
        let report = audit::audit(&cfg, &fresh_events, None);
        if !allow_unverified && !report.clean() {
            reasons.extend(audit_problems(&report));
        }
        if reasons.is_empty() {
            "ok (identical replay, audit clean)".to_string()
        } else {
            reasons.join("; ")
        }
    };
    Ok(CaseOutcome { name: fixture.name.clone(), passed: reasons.is_empty(), detail })
}

fn audit_problems(r: &audit::Report) -> Vec<String> {
    let mut out: Vec<String> = r.failures.iter().map(|f| format!("audit failure: {f}")).collect();
    if let Some(c) = &r.completion {
        out.push(format!("audit completion: {c}"));
    }
    out
}

#[cfg(test)]
#[path = "tests/testing.rs"]
mod tests;
