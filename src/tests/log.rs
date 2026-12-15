use super::*;
use serde_json::json;

fn temp_log() -> (tempfile::TempDir, Log) {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    (dir, log)
}

#[test]
fn identical_runs_have_identical_ids_and_heads() {
    let (_dir, log) = temp_log();
    let r1 = log.start_run("cfg", None).unwrap();
    let r2 = log.start_run("cfg", Some(r1.as_str())).unwrap();
    assert_ne!(r1, r2);
    for r in [r1.as_str(), r2.as_str()] {
        log.append(r, "run.start", None, json!({})).unwrap();
        log.append(r, "board.write", Some("a"), json!({"kind": "q", "data": {"text": "hi"}})).unwrap();
    }
    let ids = |r: &str| log.events(r, 0).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(r1.as_str()), ids(r2.as_str()));
    let (i1, _) = log.run(&r1).unwrap().unwrap();
    let (i2, _) = log.run(&r2).unwrap().unwrap();
    assert_eq!(i1.head, i2.head);
    assert_eq!(i2.replay_of.as_deref(), Some(r1.as_str()));
}

#[test]
fn events_chain_and_filter_by_seq() {
    let (_dir, log) = temp_log();
    let r = log.start_run("cfg", None).unwrap();
    let a = log.append(&r, "x", None, json!({"n": 1})).unwrap();
    let b = log.append(&r, "y", Some("ag"), json!({"n": 2})).unwrap();
    assert_eq!(a.parent, None);
    assert_eq!(b.parent.as_deref(), Some(a.id.as_str()));
    assert_eq!((a.seq, b.seq), (1, 2));
    let after = log.events(&r, 1).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].payload, json!({"n": 2}));
    assert_eq!(after[0].agent.as_deref(), Some("ag"));
}

#[test]
fn payload_and_agent_change_the_id() {
    assert_ne!(event_id(None, "k", None, &json!({"a": 1})), event_id(None, "k", None, &json!({"a": 2})));
    assert_ne!(event_id(None, "k", Some("x"), &json!({})), event_id(None, "k", Some("y"), &json!({})));
}

#[test]
fn resumed_runs_record_where_they_came_from() {
    let (_dir, log) = temp_log();
    let r1 = log.start_run("cfg", None).unwrap();
    let r2 = log.start_resumed_run("cfg", &r1).unwrap();
    let (info, _) = log.run(&r2).unwrap().unwrap();
    assert_eq!((info.resumed_from.as_deref(), info.replay_of), (Some(r1.as_str()), None));
}

#[test]
fn opening_a_v0_database_adds_the_resumed_from_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    Connection::open(&path).unwrap().execute_batch(SCHEMA).unwrap();
    let log = Log::open(&path).unwrap();
    let r = log.start_resumed_run("cfg", "older").unwrap();
    assert_eq!(log.run(&r).unwrap().unwrap().0.resumed_from.as_deref(), Some("older"));
}

#[test]
fn finish_and_list_runs() {
    let (_dir, log) = temp_log();
    let r = log.start_run("cfg text", None).unwrap();
    log.finish(&r, "done").unwrap();
    let runs = log.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "done");
    let (_, cfg) = log.run(&r).unwrap().unwrap();
    assert_eq!(cfg, "cfg text");
    assert!(log.run("missing").unwrap().is_none());
}

#[test]
fn a_corrupt_payload_is_an_error_not_a_null_event() {
    let (_dir, log) = temp_log();
    let r = log.start_run("cfg", None).unwrap();
    log.append(&r, "k", None, json!({"n": 1})).unwrap();
    log.conn.execute("UPDATE events SET payload = 'not json'", []).unwrap();
    assert!(log.events(&r, 0).is_err());
}
