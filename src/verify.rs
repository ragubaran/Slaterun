//! `slaterun verify`: recompute a run's hash chain and compare its head with the copy kept outside the log.
//!
//! The chain catches an edit that did not recompute the hashes that follow it. It cannot catch a log rewritten
//! consistently, because the hash is not keyed; the anchor (see `state::record_anchor`) does.

use crate::log::{Event, Log, event_id};
use anyhow::{Result, anyhow};

#[derive(Debug, PartialEq)]
pub enum Anchor {
    /// No head hash was recorded for this run (it never finished, or ran elsewhere).
    Missing,
    Matches,
    /// The head hash recorded outside the log.
    Differs(String),
}

#[derive(Debug)]
pub struct Report {
    pub events: usize,
    pub head: Option<String>,
    pub problems: Vec<String>,
    pub anchor: Anchor,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && !matches!(self.anchor, Anchor::Differs(_))
    }
}

/// What is wrong with one run's events: numbering, parent links, content against its hash, and the stored head.
pub fn chain_problems(events: &[Event], recorded_head: Option<&str>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut previous: Option<&str> = None;
    for (i, e) in events.iter().enumerate() {
        let expected_seq = i as i64 + 1;
        if e.seq != expected_seq {
            problems.push(format!("#{}: expected event number {expected_seq} (an event is missing or moved)", e.seq));
        }
        if e.parent.as_deref() != previous {
            problems.push(format!("#{}: parent {:?} is not the previous event {:?}", e.seq, e.parent, previous));
        }
        if event_id(e.parent.as_deref(), &e.kind, e.agent.as_deref(), &e.payload) != e.id {
            problems.push(format!("#{}: content does not match its hash (changed after it was recorded)", e.seq));
        }
        previous = Some(&e.id);
    }
    if recorded_head != previous {
        problems.push(format!("run head {recorded_head:?} is not the last event {previous:?}"));
    }
    problems
}

/// Verifies `run_id` in `log`. `anchored` holds the head hashes recorded outside the log for it (normally one).
pub fn verify_run(log: &Log, run_id: &str, anchored: &[String]) -> Result<Report> {
    let (info, _) = log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let events = log.events(run_id, 0)?;
    let problems = chain_problems(&events, info.head.as_deref());
    let head = events.last().map(|e| e.id.clone());
    let anchor = match anchored.iter().find(|a| Some(*a) != head.as_ref()) {
        _ if anchored.is_empty() => Anchor::Missing,
        None => Anchor::Matches,
        Some(other) => Anchor::Differs(other.clone()),
    };
    Ok(Report { events: events.len(), head, problems, anchor })
}

#[cfg(test)]
#[path = "tests/verify.rs"]
mod tests;
