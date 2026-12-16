use super::*;
use crate::log::event_id;
use rusqlite::params;
use serde_json::json;

/// A log on disk with one run of four events, so a test can edit it behind `Log`'s back.
fn recorded() -> (tempfile::TempDir, std::path::PathBuf, Log, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let log = Log::open(&path).unwrap();
    let run = log.start_run("cfg", None).unwrap();
    for (kind, agent, n) in [("run.start", None, 0), ("step.start", Some("a"), 1), ("model.call", Some("a"), 2), ("run.stop", None, 3)] {
        log.append(&run, kind, agent, json!({"n": n})).unwrap();
    }
    (dir, path, log, run)
}

#[test]
fn an_untouched_run_verifies_and_matches_its_anchor() {
    let (_d, _p, log, run) = recorded();
    let head = log.run(&run).unwrap().unwrap().0.head.unwrap();
    let report = verify_run(&log, &run, std::slice::from_ref(&head)).unwrap();
    assert!(report.ok() && report.events == 4 && report.anchor == Anchor::Matches, "{report:?}");
    let report = verify_run(&log, &run, &[]).unwrap();
    assert!(report.ok() && report.anchor == Anchor::Missing, "no anchor is not a failure: {report:?}");
}

#[test]
fn an_edited_payload_fails_the_chain() {
    let (_d, path, log, run) = recorded();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("UPDATE events SET payload = ?1 WHERE run_id = ?2 AND seq = 3", params![r#"{"n":99}"#, run]).unwrap();
    let report = verify_run(&log, &run, &[]).unwrap();
    assert!(!report.ok());
    assert!(report.problems.iter().any(|p| p.starts_with("#3") && p.contains("hash")), "{:?}", report.problems);
}

#[test]
fn a_deleted_event_fails_the_chain() {
    let (_d, path, log, run) = recorded();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("DELETE FROM events WHERE run_id = ?1 AND seq = 2", [&run]).unwrap();
    let report = verify_run(&log, &run, &[]).unwrap();
    assert!(!report.ok() && !report.problems.is_empty(), "{report:?}");
}

#[test]
fn a_moved_head_fails_the_chain() {
    let (_d, path, log, run) = recorded();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("UPDATE runs SET head = 'deadbeef' WHERE run_id = ?1", [&run]).unwrap();
    assert!(verify_run(&log, &run, &[]).unwrap().problems.iter().any(|p| p.contains("run head")));
}

/// Rewrites event 3 and then recomputes every hash after it, the way a careful attacker would.
#[test]
fn a_consistent_rewrite_passes_the_chain_but_not_the_anchor() {
    let (_d, path, log, run) = recorded();
    let anchored = log.run(&run).unwrap().unwrap().0.head.unwrap();
    let mut events = log.events(&run, 0).unwrap();
    events[2].payload = json!({"n": 99});
    let mut previous: Option<String> = events[1].id.clone().into();
    let conn = rusqlite::Connection::open(&path).unwrap();
    for e in &mut events[2..] {
        e.parent = previous.clone();
        e.id = event_id(e.parent.as_deref(), &e.kind, e.agent.as_deref(), &e.payload);
        conn.execute(
            "UPDATE events SET id = ?1, parent = ?2, payload = ?3 WHERE run_id = ?4 AND seq = ?5",
            params![e.id, e.parent, crate::canon::canonical(&e.payload), run, e.seq],
        )
        .unwrap();
        previous = Some(e.id.clone());
    }
    conn.execute("UPDATE runs SET head = ?1 WHERE run_id = ?2", params![previous, run]).unwrap();

    let report = verify_run(&log, &run, &[anchored]).unwrap();
    assert!(report.problems.is_empty(), "the chain alone cannot see a consistent rewrite: {:?}", report.problems);
    assert!(matches!(report.anchor, Anchor::Differs(_)) && !report.ok(), "{report:?}");
}

#[test]
fn an_unknown_run_is_an_error() {
    let (_d, _p, log, _run) = recorded();
    assert!(verify_run(&log, "nope", &[]).is_err());
}

/// An agent that can append to the anchor file could add a forged entry before or after the real one; either way
/// the entries disagree with each other, so the run fails.
#[test]
fn a_second_anchor_that_disagrees_fails_the_run() {
    let (_d, _p, log, run) = recorded();
    let head = log.run(&run).unwrap().unwrap().0.head.unwrap();
    let forged = "f".repeat(head.len());
    for entries in [vec![head.clone(), forged.clone()], vec![forged.clone(), head.clone()]] {
        let report = verify_run(&log, &run, &entries).unwrap();
        assert!(!report.ok() && report.anchor == Anchor::Differs(forged.clone()), "{entries:?}: {report:?}");
    }
    assert!(verify_run(&log, &run, &[head.clone(), head]).unwrap().ok(), "repeating the true head is harmless");
}
