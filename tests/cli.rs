use std::process::Command;

#[test]
fn check_run_replay_and_show_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("agent.yaml");
    std::fs::write(
        &cfg,
        r#"
providers:
  fake: { kind: script, responses: responses.jsonl }
board:
  question: { text: string }
  answer: { text: string }
agents:
  solo:
    model: fake/m
    on: question
    writes: [answer]
run:
  post: { question: { text: "hi" } }
  until: answer
"#,
    )
    .unwrap();
    let post = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"hello\"}}"}}]}}]});
    let done = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": "done"}}]});
    std::fs::write(dir.path().join("responses.jsonl"), format!("{post}\n{done}\n")).unwrap();
    let bin = env!("CARGO_BIN_EXE_slaterun");
    let db = dir.path().join("t.db");

    let check = Command::new(bin).arg("check").arg(&cfg).output().unwrap();
    assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
    let check_out = String::from_utf8_lossy(&check.stdout);
    assert!(check_out.contains("answer") && check_out.contains("sandbox: fs=workspace-write, net=deny"), "{check_out}");

    let run = Command::new(bin).arg("--db").arg(&db).arg("run").arg(&cfg).output().unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(run.status.success(), "{stdout}{}", String::from_utf8_lossy(&run.stderr));
    assert!(stdout.trim_end().ends_with(": done"), "{stdout}");
    let run_id = stdout.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();

    let replay = Command::new(bin).arg("--db").arg(&db).args(["replay", &run_id]).output().unwrap();
    let replay_out = String::from_utf8_lossy(&replay.stdout).to_string();
    assert!(replay.status.success() && replay_out.starts_with("identical"), "{replay_out}");

    let audit = Command::new(bin).arg("--db").arg(&db).args(["audit", &run_id]).output().unwrap();
    let audit_out = String::from_utf8_lossy(&audit.stdout);
    assert!(!audit.status.success() && audit_out.contains("model agent `solo` (unverified)"), "{audit_out}");

    let show = Command::new(bin).arg("--db").arg(&db).args(["show", &run_id]).output().unwrap();
    assert!(String::from_utf8_lossy(&show.stdout).contains("board.write"));

    let runs = Command::new(bin).arg("--db").arg(&db).arg("runs").output().unwrap();
    assert!(String::from_utf8_lossy(&runs.stdout).contains("replay of"));

    let bad = Command::new(bin).arg("check").arg(dir.path().join("missing.yaml")).output().unwrap();
    assert!(!bad.status.success());
}

#[test]
fn shipped_examples_pass_check_and_end_on_a_script_verdict() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "yaml") {
            let out = Command::new(env!("CARGO_BIN_EXE_slaterun")).arg("check").arg(&path).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
            assert!(!stdout.contains("can end the run"), "{}: {stdout}", path.display());
            checked += 1;
        }
    }
    assert!(checked > 0, "no examples in {}", dir.display());
}

#[test]
fn ctrl_c_interrupts_a_run_and_resume_finishes_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("slow.yaml");
    std::fs::write(
        &cfg,
        "board: {go: {}}\nagents:\n  slow: { run: [sleep, \"30\"], on: go, writes: [] }\nrun: { post: { go: {} } }\n",
    )
    .unwrap();
    let db = dir.path().join("t.db");
    let child = Command::new(env!("CARGO_BIN_EXE_slaterun"))
        .arg("--db")
        .arg(&db)
        .arg("run")
        .arg(&cfg)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the script participant is running, so the run is mid-step when the signal lands.
    let woke = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        rusqlite::Connection::open(&db)
            .and_then(|c| c.query_row("SELECT COUNT(*) FROM events WHERE kind = 'wake'", [], |r| r.get::<_, i64>(0)))
            .is_ok_and(|n| n > 0)
    });
    assert!(woke, "the run never woke its agent");
    // SAFETY: kill with the pid of a child we spawned and a valid signal number.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success() && stdout.trim_end().ends_with(": interrupted"), "{stdout}");
    let run_id = stdout.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();

    // Nothing was recorded before the interrupt, so the resumed run goes live at once.
    std::fs::write(&cfg, "board: {go: {}}\nagents:\n  slow: { run: [\"true\"], on: go, writes: [] }\nrun: { post: { go: {} } }\n")
        .unwrap();
    let bin = env!("CARGO_BIN_EXE_slaterun");
    let resumed = Command::new(bin).arg("--db").arg(&db).args(["resume", &run_id]).arg(&cfg).output().unwrap();
    let resumed_out = String::from_utf8_lossy(&resumed.stdout);
    assert!(resumed.status.success(), "{resumed_out}{}", String::from_utf8_lossy(&resumed.stderr));
    assert!(resumed_out.trim_end().ends_with(&format!(": quiet (resumed from {run_id})")), "{resumed_out}");
    let runs = Command::new(bin).arg("--db").arg(&db).arg("runs").output().unwrap();
    let runs_out = String::from_utf8_lossy(&runs.stdout);
    assert!(runs_out.contains("interrupted") && runs_out.contains(&format!("resumed from {run_id}")), "{runs_out}");
    let resumed_id = resumed_out.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();
    let audit = Command::new(bin).arg("--db").arg(&db).args(["audit", &resumed_id]).output().unwrap();
    assert!(audit.status.success(), "{}", String::from_utf8_lossy(&audit.stdout));
}
