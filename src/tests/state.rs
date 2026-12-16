use super::*;

#[test]
fn default_db_is_per_directory_and_sits_under_the_state_dir() {
    let state = Path::new("/state/slaterun");
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (da, db) = (default_db(Some(state), a.path()), default_db(Some(state), b.path()));
    assert!(da.starts_with(state) && da.extension().is_some_and(|e| e == "db"), "{da:?}");
    assert_ne!(da, db, "two directories must not share a log");
    assert_eq!(da, default_db(Some(state), a.path()), "stable for one directory");
}

#[test]
fn default_db_names_are_filesystem_safe() {
    let dir = tempfile::tempdir().unwrap();
    let odd = dir.path().join(".my project/é");
    std::fs::create_dir_all(&odd).unwrap();
    let name = default_db(Some(Path::new("/s")), &odd).file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')), "{name}");
    assert!(!name.starts_with('.'), "{name}");
}

#[test]
fn default_db_falls_back_to_the_working_directory_without_a_state_dir() {
    assert_eq!(default_db(None, Path::new("/anywhere")), PathBuf::from("slaterun.db"));
}

#[test]
fn anchors_are_appended_and_every_entry_for_a_run_is_returned() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("nested/slaterun");
    assert!(anchored_heads(&state, "r1").is_empty(), "no file yet");
    record_anchor(&state, "r1", "aaa").unwrap();
    record_anchor(&state, "r2", "bbb").unwrap();
    record_anchor(&state, "r1", "ccc").unwrap();
    assert_eq!(anchored_heads(&state, "r1"), ["aaa", "ccc"], "every entry, oldest first");
    assert_eq!(anchored_heads(&state, "r2"), ["bbb"]);
    assert!(anchored_heads(&state, "r3").is_empty());
}
