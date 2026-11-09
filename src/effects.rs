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
}

#[derive(Debug)]
pub enum Mode {
    Live,
    Replay(Recorded),
    /// Serve every recorded result, in order, then run live.
    Resume(Recorded),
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
        };
        log.append(run_id, kind, agent, json!({"effect_key": key, "request": request, "result": result}))?;
        Ok((key, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_records_and_replay_serves_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let r1 = log.start_run("c", None).unwrap();
        let mut live = Effects::new(Mode::Live);
        for n in [1, 2] {
            let (_, v) = live
                .run(&log, &r1, "tool.call", Some("a"), json!({"tool": "date"}), || async move {
                    Ok::<Value, anyhow::Error>(json!({"n": n}))
                })
                .await
                .unwrap();
            assert_eq!(v, json!({"n": n}));
        }
        let rec = Recorded::from_events(&log.events(&r1, 0).unwrap());
        let r2 = log.start_run("c", Some(r1.as_str())).unwrap();
        let mut replay = Effects::new(Mode::Replay(rec));
        for n in [1, 2] {
            let (_, v) = replay
                .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
                    Err::<Value, anyhow::Error>(anyhow!("replay must not run live effects"))
                })
                .await
                .unwrap();
            assert_eq!(v, json!({"n": n}));
        }
        let err = replay
            .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
                Ok::<Value, anyhow::Error>(json!(null))
            })
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("replay diverged"), "{err}");
        let head = |r: &str| log.run(r).unwrap().unwrap().0.head;
        assert_eq!(head(r1.as_str()), head(r2.as_str()));
    }

    async fn ok(v: Value) -> Result<Value> {
        Ok(v)
    }

    async fn never() -> Result<Value> {
        Err(anyhow!("this effect must be served from the record"))
    }

    /// A run with two recorded `tool.call` results, {"n": 1} and {"n": 2}, plus the log they live in.
    async fn recorded_two() -> (tempfile::TempDir, Log, Recorded) {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let r = log.start_run("c", None).unwrap();
        let mut live = Effects::new(Mode::Live);
        for n in [1, 2] {
            live.run(&log, &r, "tool.call", None, json!({"n": n}), || ok(json!({"n": n}))).await.unwrap();
        }
        let rec = Recorded::from_events(&log.events(&r, 0).unwrap());
        (dir, log, rec)
    }

    #[tokio::test]
    async fn resume_serves_every_recorded_result_then_runs_live() {
        let (_dir, log, rec) = recorded_two().await;
        let r = log.start_run("c", None).unwrap();
        let mut fx = Effects::new(Mode::Resume(rec));
        for n in [1, 2] {
            let (_, v) = fx.run(&log, &r, "tool.call", None, json!({"n": n}), never).await.unwrap();
            assert_eq!(v, json!({"n": n}));
        }
        let (_, v) = fx.run(&log, &r, "tool.call", None, json!({"n": 3}), || ok(json!("live"))).await.unwrap();
        assert_eq!(v, json!("live"));
    }

    #[tokio::test]
    async fn resume_diverges_on_an_unrecorded_request_before_the_switch() {
        let (_dir, log, rec) = recorded_two().await;
        let r = log.start_run("c", None).unwrap();
        let mut fx = Effects::new(Mode::Resume(rec));
        let err = fx.run(&log, &r, "tool.call", None, json!({"n": 9}), || ok(json!("live"))).await.unwrap_err();
        assert!(err.to_string().starts_with("replay diverged"), "{err}");
    }

    #[tokio::test]
    async fn resume_runs_mcp_list_live_and_checks_it_against_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let r1 = log.start_run("c", None).unwrap();
        let mut live = Effects::new(Mode::Live);
        live.run(&log, &r1, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo"]))).await.unwrap();
        live.run(&log, &r1, "tool.call", None, json!({"n": 1}), || ok(json!(1))).await.unwrap();
        let events = log.events(&r1, 0).unwrap();

        let r2 = log.start_run("c", None).unwrap();
        let mut same = Effects::new(Mode::Resume(Recorded::from_events(&events)));
        let (_, v) = same.run(&log, &r2, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo"]))).await.unwrap();
        assert_eq!(v, json!(["echo"]));
        let (_, v) = same.run(&log, &r2, "tool.call", None, json!({"n": 1}), never).await.unwrap();
        assert_eq!(v, json!(1), "the mcp.list check must use up its recorded result");

        let r3 = log.start_run("c", None).unwrap();
        let mut changed = Effects::new(Mode::Resume(Recorded::from_events(&events)));
        let err = changed
            .run(&log, &r3, "mcp.list", None, json!({"command": "srv"}), || ok(json!(["echo", "new"])))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("MCP server changed"), "{err}");
    }
}
