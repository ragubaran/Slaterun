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
}

impl Recorded {
    pub fn from_events(events: &[Event]) -> Self {
        let mut rec = Recorded::default();
        for e in events {
            let key = e.payload.get("effect_key").and_then(Value::as_str);
            if let (Some(key), Some(result)) = (key, e.payload.get("result")) {
                rec.by_key.entry(key.to_string()).or_default().push_back(result.clone());
            }
        }
        rec
    }
}

#[derive(Debug)]
pub enum Mode {
    Live,
    Replay(Recorded),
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
            Mode::Replay(rec) => rec
                .by_key
                .get_mut(&key)
                .and_then(VecDeque::pop_front)
                .ok_or_else(|| anyhow!("replay diverged: no recorded `{kind}` result for request {}", &key[..12]))?,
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
}
