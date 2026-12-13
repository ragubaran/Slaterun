use crate::log::Log;
use anyhow::Result;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::get;
use futures::stream::{self, Stream};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Shared = Arc<Mutex<Log>>;

pub fn app(log: Log) -> Router {
    Router::new()
        .route("/", get(|| async { Html(include_str!("ui/index.html")) }))
        .route("/api/runs", get(runs))
        .route("/api/runs/{id}/events", get(events))
        .route("/api/runs/{id}/budget", get(budget))
        .route("/api/runs/{id}/audit", get(audit))
        .route("/api/runs/{id}/stream", get(stream))
        .with_state(Arc::new(Mutex::new(log)))
}

/// Serves the viewer on localhost only.
pub async fn serve(db: &std::path::Path, port: u16) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("slaterun ui: http://127.0.0.1:{port}");
    axum::serve(listener, app(Log::open(db)?)).await?;
    Ok(())
}

fn json_or_500<T: serde::Serialize>(r: Result<T>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

async fn runs(State(log): State<Shared>) -> Response {
    let result = log.lock().expect("log lock").runs();
    json_or_500(result)
}

async fn events(State(log): State<Shared>, Path(id): Path<String>) -> Response {
    let result = log.lock().expect("log lock").events(&id, 0);
    json_or_500(result)
}

/// The run's configured budget limits, parsed from its stored config text.
async fn budget(State(log): State<Shared>, Path(id): Path<String>) -> Response {
    let found = log.lock().expect("log lock").run(&id);
    match found {
        Ok(Some((_, text))) => {
            json_or_500(crate::config::parse(&text, std::path::Path::new(".")).map(|cfg| {
                serde_json::json!({"usd": cfg.run.budget.usd, "steps": cfg.run.budget.steps})
            }))
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

/// Read-only audit report for one run (`slaterun audit` over HTTP).
async fn audit(State(log): State<Shared>, Path(id): Path<String>) -> Response {
    let guard = log.lock().expect("log lock");
    match guard.run(&id) {
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Ok(Some(_)) => json_or_500(crate::audit::audit_run(&guard, &id).map(|r| {
            serde_json::json!({
                "clean": r.clean(),
                "repeated": r.repeated,
                "failures": r.failures,
                "completion": r.completion,
                "summary": r.summary,
            })
        })),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

/// Polls the log by `seq` and pushes each batch of new events as one SSE message.
async fn stream(State(log): State<Shared>, Path(id): Path<String>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let updates = stream::unfold((log, id, 0i64), |(log, id, last)| async move {
        loop {
            let batch = log.lock().expect("log lock").events(&id, last).unwrap_or_default();
            if let Some(newest) = batch.last().map(|e| e.seq) {
                let data = serde_json::to_string(&batch).unwrap_or_default();
                return Some((Ok(SseEvent::default().data(data)), (log, id, newest)));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    Sse::new(updates).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    fn seeded() -> (tempfile::TempDir, Log, String) {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let run = log.start_run("cfg", None).unwrap();
        log.append(&run, "board.write", Some("a"), json!({"kind": "q", "data": {"text": "<img src=x onerror=alert(1)>"}}))
            .unwrap();
        (dir, log, run)
    }

    async fn get_json(app: Router, uri: &str) -> Value {
        let resp = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
        assert!(resp.status().is_success(), "{uri}: {}", resp.status());
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn serves_runs_and_events_as_json() {
        let (_dir, log, run) = seeded();
        let app = app(log);
        let runs = get_json(app.clone(), "/api/runs").await;
        assert_eq!(runs[0]["run_id"], run);
        let events = get_json(app, &format!("/api/runs/{run}/events")).await;
        assert_eq!(events[0]["kind"], "board.write");
    }

    #[tokio::test]
    async fn serves_the_configured_budget_limits_for_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let with_budget = log.start_run("board: {}\nagents: {}\nrun: { budget: { usd: 1.5, steps: 10 } }\n", None).unwrap();
        let without_budget = log.start_run("board: {}\nagents: {}\nrun: {}\n", None).unwrap();
        let app = app(log);

        let budget = get_json(app.clone(), &format!("/api/runs/{with_budget}/budget")).await;
        assert_eq!(budget, json!({"usd": 1.5, "steps": 10}));

        let none = get_json(app.clone(), &format!("/api/runs/{without_budget}/budget")).await;
        assert_eq!(none, json!({"usd": null, "steps": null}));

        let resp = app
            .oneshot(Request::get("/api/runs/no-such-run/budget").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn serves_audit_report_for_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let cfg = "board: { q: { text: string }, a: { text: string } }\nagents: { w: { model: ollama/m, on: q, writes: [a] } }\nrun: { until: a }\n";
        let run = log.start_run(cfg, None).unwrap();
        log.append(&run, "board.write", Some("w"), json!({"n": 1, "kind": "a", "data": {"text": "hi"}, "by": "w"})).unwrap();
        log.append(&run, "run.end", None, json!({"status": "done", "error": null})).unwrap();
        let app = app(log);

        let report = get_json(app.clone(), &format!("/api/runs/{run}/audit")).await;
        assert_eq!(report["clean"], false);
        assert!(report["completion"].as_str().unwrap().contains("unverified"));
        assert!(report["summary"].as_str().unwrap().contains("rules:"));

        let resp = app
            .oneshot(Request::get("/api/runs/no-such-run/audit").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn page_never_injects_html() {
        let page = include_str!("ui/index.html");
        assert!(page.contains("textContent"));
        assert!(!page.contains("innerHTML") && !page.contains("insertAdjacentHTML") && !page.contains("document.write"));
    }
}
