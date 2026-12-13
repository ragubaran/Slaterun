use crate::canon::{canonical, hash_hex};
use crate::log::{Event, Log};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::future::Future;

/// Recorded effect results per request key, in original order.
#[derive(Debug, Default)]
pub struct Recorded {
    by_key: HashMap<String, VecDeque<Value>>,
    left: usize,
}

impl Recorded {
    pub fn from_events(events: &[Event]) -> Self {
        let mut rec = Recorded::default();
        for e in events {
            let key = e.payload.get("effect_key").and_then(Value::as_str);
            if let (Some(key), Some(result)) = (key, e.payload.get("result")) {
                rec.by_key.entry(key.to_string()).or_default().push_back(result.clone());
                rec.left += 1;
            }
        }
        rec
    }

    fn pop(&mut self, kind: &str, key: &str) -> Result<Value> {
        let result = self
            .by_key
            .get_mut(key)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| anyhow!("replay diverged: no recorded `{kind}` result for request {}", &key[..12]))?;
        self.left -= 1;
        Ok(result)
    }

    fn has(&self, key: &str) -> bool {
        self.by_key.get(key).is_some_and(|q| !q.is_empty())
    }
}

#[derive(Debug)]
pub enum Mode {
    Live,
    Replay(Recorded),
    /// Serve every recorded result, in order, then run live.
    Resume(Recorded),
    /// Run `model.call` live while serving recorded `tool.call` and `mcp.list` results (and
    /// recorded `script.run` results when inputs match, falling back to live script execution).
    ToolsRecorded(Recorded),
}

pub fn effect_key(kind: &str, request: &Value) -> String {
    hash_hex(&[kind.as_bytes(), canonical(request).as_bytes()])
}

/// The only place that decides whether an outside action happens.
#[derive(Debug)]
pub struct Effects {
    pub mode: Mode,
}

impl Effects {
    pub fn new(mode: Mode) -> Self {
        Self { mode }
    }

    /// Live: run `live`. Replay: serve the next recorded result for this request. Either way, record it.
    pub async fn run<F, Fut>(
        &mut self,
        log: &Log,
        run_id: &str,
        kind: &str,
        agent: Option<&str>,
        request: Value,
        live: F,
    ) -> Result<(String, Value)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value>>,
    {
        let key = effect_key(kind, &request);
        let result = match &mut self.mode {
            Mode::Live => live().await?,
            Mode::Replay(rec) => rec.pop(kind, &key)?,
            Mode::Resume(rec) if rec.left == 0 => live().await?,
            // Replay never starts MCP servers, but the live part of a resume needs them.
            Mode::Resume(rec) if kind == "mcp.list" => {
                let fresh = live().await?;
                if rec.pop(kind, &key)? != fresh {
                    return Err(anyhow!("MCP server changed since the original run: its tool list differs ({kind})"));
                }
                fresh
            }
            Mode::Resume(rec) => rec.pop(kind, &key)?,
            Mode::ToolsRecorded(_) if kind == "model.call" => live().await?,
            Mode::ToolsRecorded(rec) if kind == "script.run" && !rec.has(&key) => live().await?,
            Mode::ToolsRecorded(rec) => rec.pop(kind, &key)?,
        };
        log.append(run_id, kind, agent, json!({"effect_key": key, "request": request, "result": result}))?;
        Ok((key, result))
    }
}

#[cfg(test)]
#[path = "tests/effects.rs"]
mod tests;
