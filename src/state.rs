//! Where slaterun keeps data that an agent's sandbox must not be able to write: the default run log and the
//! head-hash anchors that `slaterun verify` compares the log against.

use crate::canon::hash_hex;
use std::io::Write;
use std::path::{Path, PathBuf};

const ANCHORS: &str = "anchors";

/// `$XDG_STATE_HOME/slaterun`, else `~/.local/state/slaterun`. `None` when neither gives an absolute path.
pub fn state_dir() -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    let base = std::env::var_os("XDG_STATE_HOME")
        .and_then(absolute)
        .or_else(|| std::env::var_os("HOME").and_then(absolute).map(|home| home.join(".local/state")))?;
    Some(base.join("slaterun"))
}

/// The run log used when `--db` is not given: one file per working directory, named after it, so runs of different
/// projects do not mix. Without a state directory it falls back to `slaterun.db` in the working directory.
pub fn default_db(state: Option<&Path>, cwd: &Path) -> PathBuf {
    let Some(state) = state else { return PathBuf::from("slaterun.db") };
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let name: String = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let hash = hash_hex(&[cwd.as_os_str().as_encoded_bytes()]);
    state.join(format!("{}-{}.db", name.trim_start_matches('.'), &hash[..8]))
}

/// The anchor file inside `state`.
pub fn anchors_path(state: &Path) -> PathBuf {
    state.join(ANCHORS)
}

/// Appends `run_id head` to the anchor file. It is a copy of a finished run's head hash kept where agents cannot
/// write, so a log that was rewritten consistently (every hash recomputed) no longer matches it.
pub fn record_anchor(state: &Path, run_id: &str, head: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(state)?;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(anchors_path(state))?;
    writeln!(file, "{run_id} {head} {}", crate::log::now_ms())
}

/// Every head hash recorded for `run_id`, oldest first. A run is anchored once, so a second entry is not honest
/// bookkeeping: `verify` treats entries that disagree with the log as a failure, whichever one is the forgery.
pub fn anchored_heads(state: &Path, run_id: &str) -> Vec<String> {
    let text = std::fs::read_to_string(anchors_path(state)).unwrap_or_default();
    text.lines()
        .filter_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            [id, head, ..] if id == run_id => Some(head.to_string()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[path = "tests/state.rs"]
mod tests;
