//! The session id this process first read of each local session log.
//!
//! A replace leaves another session's log at the same path: the successor
//! takes the source's name and directory. A process that read the source and
//! then writes would append into the successor. So the first id read of each
//! log is kept ([`note_id`]), and a local write checks under its lock that the
//! log still holds it ([`check_id`], [`check_id_log`]), refusing with
//! `session_changed` when it doesn't. A session this process creates or
//! removes itself resets the record ([`created_id`], [`forget_id`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The key a log is recorded under: its canonical path. A log that is gone
/// (a session removed) is keyed by its nearest directory that still exists,
/// canonical, with the rest of the path after it, so forgetting a removed
/// session's id finds the record made while its log was there, even under
/// a symlinked directory such as macOS's `/var`.
fn key(state_path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = state_path;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return state_path.to_path_buf(),
        }
    }
}

/// The first session id read of each log, by its canonical path.
fn ids() -> &'static Mutex<HashMap<PathBuf, String>> {
    static IDS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record `session_id` as the one this process first read of the log at
/// `state_path`, unless it already read one. An empty id (a header from
/// before ids) records nothing.
pub fn note_id(state_path: &Path, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    ids()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key(state_path))
        .or_insert_with(|| session_id.to_string());
}

/// Record `session_id` as the session this process created at
/// `state_path`, replacing any id it read there before: a process that
/// removed a session and made a new one of the name writes to the new one.
pub fn created_id(state_path: &Path, session_id: &str) {
    let mut ids = ids().lock().unwrap_or_else(|e| e.into_inner());
    ids.remove(state_path);
    if session_id.is_empty() {
        ids.remove(&key(state_path));
    } else {
        ids.insert(key(state_path), session_id.to_string());
    }
}

/// The id this process first read of the log at `state_path`, if it read one.
pub fn noted_id(state_path: &Path) -> Option<String> {
    ids()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key(state_path))
        .cloned()
}

/// Forget the id this process read of the log at `state_path`, as it
/// removes that session itself.
pub fn forget_id(state_path: &Path) {
    let mut ids = ids().lock().unwrap_or_else(|e| e.into_inner());
    ids.remove(&key(state_path));
    ids.remove(state_path);
}

/// A write refused because the log under the writer's lock is another
/// session's than the one the writer read: something replaced it in
/// between, so appending would write into the successor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdChanged {
    pub name: String,
    /// The id the process read first.
    pub read: String,
    /// The id the header carries now.
    pub found: String,
}

impl std::fmt::Display for SessionIdChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session_changed: session '{}' is another session now (it was {} when this command \
             read it, and is {}); nothing was written. Run the command again",
            self.name, self.read, self.found
        )
    }
}

impl std::error::Error for SessionIdChanged {}

/// Refuse a write of session `name` to the log at `state_path`, whose
/// header line is `line`, when the header's session id isn't the one this
/// process first read of that log. A log this process never read, or a
/// header with no id, passes, and so does a header line that doesn't parse:
/// the write's own checks report that.
pub fn check_id(name: &str, state_path: &Path, line: &str) -> Result<(), SessionIdChanged> {
    let Some(read) = ids()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key(state_path))
        .cloned()
    else {
        return Ok(());
    };
    let found = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v.get("session_id")?.as_str().map(str::to_string))
        .unwrap_or_default();
    if found.is_empty() || found == read {
        return Ok(());
    }
    Err(SessionIdChanged {
        name: name.to_string(),
        read,
        found,
    })
}

/// [`check_id`] with the header line read from `state_path`; a session with
/// no log there passes.
pub fn check_id_log(name: &str, state_path: &Path) -> Result<(), SessionIdChanged> {
    use std::io::BufRead as _;
    let Ok(file) = std::fs::File::open(state_path) else {
        return Ok(());
    };
    let mut line = String::new();
    if std::io::BufReader::new(file).read_line(&mut line).is_err() {
        return Ok(());
    }
    check_id(name, state_path, &line)
}

/// Whether `e` refused a write because its session's name went to another
/// session since this process read it.
pub(crate) fn session_id_changed(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<SessionIdChanged>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_finds_another_session_id_under_its_lock_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-n.state.jsonl");
        std::fs::write(&log, "{\"workflow\":\"n\",\"session_id\":\"b\"}\n").unwrap();
        // Nothing read yet: nothing to compare.
        assert!(check_id_log("n", &log).is_ok());
        note_id(&log, "a");
        // A later read never replaces the first.
        note_id(&log, "b");
        let refused = check_id_log("n", &log).unwrap_err();
        assert_eq!(refused.read, "a");
        assert_eq!(refused.found, "b");
        assert!(
            refused.to_string().starts_with("session_changed:"),
            "{refused}"
        );
        assert!(check_id("n", &log, "{\"workflow\":\"n\",\"session_id\":\"a\"}").is_ok());
        // A header from before ids passes.
        assert!(check_id("n", &log, "{\"workflow\":\"n\"}").is_ok());
    }

    #[test]
    fn a_session_this_process_removed_and_made_again_takes_its_new_id() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-r.state.jsonl");
        std::fs::write(&log, "{\"workflow\":\"r\",\"session_id\":\"new\"}\n").unwrap();
        note_id(&log, "old");
        assert!(check_id_log("r", &log).is_err());
        created_id(&log, "new");
        assert!(check_id_log("r", &log).is_ok());
        forget_id(&log);
        std::fs::write(&log, "{\"workflow\":\"r\",\"session_id\":\"other\"}\n").unwrap();
        assert!(check_id_log("r", &log).is_ok());
    }

    /// A session removed under a symlinked directory (macOS's `/var` is
    /// one) is forgotten by the path it was read through: its log is gone,
    /// so the key can't come from the log itself.
    #[cfg(unix)]
    #[test]
    fn a_removed_session_under_a_symlinked_directory_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("sessions/g")).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        let log = dir.path().join("link/sessions/g/koto-g.state.jsonl");
        std::fs::write(&log, "{\"workflow\":\"g\",\"session_id\":\"old\"}\n").unwrap();
        note_id(&log, "old");
        std::fs::remove_dir_all(dir.path().join("link/sessions/g")).unwrap();
        forget_id(&log);
        std::fs::create_dir_all(dir.path().join("link/sessions/g")).unwrap();
        std::fs::write(&log, "{\"workflow\":\"g\",\"session_id\":\"new\"}\n").unwrap();
        assert!(check_id_log("g", &log).is_ok());
    }

    #[test]
    fn an_append_to_a_log_whose_id_changed_writes_nothing() {
        use crate::engine::types::EventPayload;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-m.state.jsonl");
        let header = "{\"schema_version\":1,\"workflow\":\"m\",\"template_hash\":\"h\",\"created_at\":\"2026-12-19T00:00:00Z\",\"session_id\":\"new\"}\n";
        std::fs::write(&log, header).unwrap();
        note_id(&log, "old");
        let payload = EventPayload::WorkflowCancelled {
            state: "s".to_string(),
            reason: "r".to_string(),
            replaced_by: None,
            replaced_by_session_id: None,
        };
        let err = crate::engine::persistence::append_event(&log, &payload, "2026-12-19T00:00:01Z")
            .unwrap_err();
        assert!(err.downcast_ref::<SessionIdChanged>().is_some(), "{err:#}");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), header);
    }
}
