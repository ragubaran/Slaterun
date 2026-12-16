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
    let page = include_str!("../ui/index.html");
    assert!(page.contains("textContent"));
    assert!(!page.contains("innerHTML") && !page.contains("insertAdjacentHTML") && !page.contains("document.write"));
}

#[tokio::test]
async fn serves_index_sse_stream_and_500_on_corrupt_stored_config() {
    use futures::StreamExt;

    let (_dir, log, run) = seeded();
    let bad_run = log.start_run("not: valid: slaterun: config", None).unwrap();
    let app = app(log);

    // Index HTML route.
    let resp = app.clone().oneshot(Request::get("/").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // SSE stream pushes the seeded `board.write` batch.
    let resp = app
        .clone()
        .oneshot(Request::get(format!("/api/runs/{run}/stream")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut data_stream = resp.into_body().into_data_stream();
    let chunk = tokio::time::timeout(Duration::from_secs(2), data_stream.next())
        .await
        .expect("SSE timeout")
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&chunk).contains("board.write"));

    // Corrupt stored config produces 500 via `json_or_500` on `/budget` and `/audit`.
    for suffix in ["budget", "audit"] {
        let resp = app
            .clone()
            .oneshot(Request::get(format!("/api/runs/{bad_run}/{suffix}")).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[tokio::test]
async fn serves_diff_between_two_runs_and_404_when_missing() {
    let (_dir, log, r1) = seeded();
    let r2 = log.start_run("cfg", None).unwrap();
    log.append(&r2, "board.write", Some("a"), json!({"kind": "q", "data": {"text": "changed"}, "by": "a"})).unwrap();
    let app = app(log);

    let diff = get_json(app.clone(), &format!("/api/runs/{r1}/diff/{r2}")).await;
    assert_eq!(diff["identical"], false);
    assert_eq!(diff["first_diverged_seq"], 1);

    let resp = app
        .oneshot(Request::get(format!("/api/runs/{r1}/diff/nope")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_requests_addressed_to_a_foreign_host() {
    let (_dir, log, _run) = seeded();
    let app = app(log);
    let status = |host: &'static str| {
        let app = app.clone();
        async move {
            app.oneshot(Request::get("/api/runs").header("host", host).body(Body::empty()).unwrap()).await.unwrap().status()
        }
    };
    for ok in ["127.0.0.1:7878", "localhost:7878", "LOCALHOST", "[::1]:7878"] {
        assert_eq!(status(ok).await, StatusCode::OK, "{ok}");
    }
    for bad in ["evil.example", "evil.example:7878", "127.0.0.1.evil.example", "localhost.evil.example:7878"] {
        assert_eq!(status(bad).await, StatusCode::FORBIDDEN, "{bad}");
    }
}
