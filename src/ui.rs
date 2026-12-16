use crate::log::Log;
use anyhow::Result;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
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
        .route("/api/runs/{id}/diff/{other}", get(diff_runs))
        .route("/api/runs/{id}/stream", get(stream))
        .with_state(Arc::new(Mutex::new(log)))
        .layer(middleware::from_fn(local_host_only))
}

/// Refuses requests whose `Host` is not a loopback name. The server only binds 127.0.0.1, but a web page on another
/// origin can still reach it through DNS rebinding, and would then read every run; its requests carry its own host.
async fn local_host_only(req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host.as_str(),
    };
    if host.is_empty() || matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "slaterun ui only answers requests addressed to localhost").into_response()
    }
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

/// Diff report comparing `id` (old) against `other` (new).
async fn diff_runs(State(log): State<Shared>, Path((id, other)): Path<(String, String)>) -> Response {
    let guard = log.lock().expect("log lock");
    match (guard.run(&id), guard.run(&other)) {
        (Ok(Some(_)), Ok(Some(_))) => json_or_500(crate::diff::diff_runs(&guard, &id, &other)),
        (Ok(None), _) | (_, Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        (Err(e), _) | (_, Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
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
#[path = "tests/ui.rs"]
mod tests;
