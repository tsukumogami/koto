//! The store's change signal: one append-only file beside the sessions
//! that gets a line each time koto writes something another program may be
//! showing.
//!
//! ```text
//! <sessions base>/.changes   one JSON object per line, never renamed
//! {"v":1,"kind":"need","session":"build","anchors":["anchor-5f…"],"target":"<session id>","token":"…"}
//! ```
//!
//! # What a line means
//!
//! Only "look again", as a wake does ([`crate::engine::wake_signal`]). It
//! carries no state: a reader asks koto what's true now. `kind` says which
//! read could answer differently, so a reader asks that one alone:
//!
//! - `need`: a decision record was published (raised, answered, passed up,
//!   carried, closed). `session` is the session it was written in, which for
//!   an answer isn't the raiser; `target` is then the raiser's session id.
//! - `wait`: a wait was recorded or ended, or the pointer that names a
//!   harness session's newest wait moved.
//! - `mode`: an anchor's mode file changed. Not written when a lease or an
//!   activity window runs out, since koto writes nothing then either.
//! - `tree`: a session was linked to another, or removed.
//! - `run`: anything else in a session's log, and its creation.
//!
//! `anchors` are the anchors the session is held by, itself when it is one;
//! with none, the reader can't tell whose tree the change is in.
//! A reader that meets a kind it doesn't know reads everything again.
//!
//! # Order
//!
//! A line is appended after the write it tells of, by the process that made
//! it and before that command returns, so whoever reads the line finds the
//! change. Nothing follows from the order of two lines.
//!
//! # What isn't promised
//!
//! A line can be lost: koto may be killed between the write and the line,
//! and a file it can't append to costs a line and never fails the command.
//! A reader has to look now and then without one.
//!
//! The file is appended in one write, truncated in place once it passes
//! [`TRUNCATE_AT`], never fsynced, and opened without following a link,
//! each for the reasons `wake_signal` gives. It sits in the sessions base
//! rather than the koto root so it's found from the session written, and a
//! base moved by `KOTO_SESSIONS_BASE` takes it along.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::engine::types::EventPayload;

/// The file's name in the sessions base.
pub const CHANGES_FILE: &str = ".changes";

/// Size at which a line truncates the file before it's appended. Larger than
/// a wake file's: every session on the host shares this one, and a reader
/// that finds it truncated has to read everything again.
pub const TRUNCATE_AT: u64 = 256 * 1024;

/// Most anchors a line names. One naming none is read as "any".
const MAX_ANCHORS: usize = 8;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Which read could answer differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Need,
    Wait,
    Mode,
    Tree,
    Run,
}

impl Kind {
    /// The kind of an event appended to a session's log.
    fn of(payload: &EventPayload) -> Self {
        match payload {
            EventPayload::WaitRecorded { .. } | EventPayload::WaitEnded { .. } => Kind::Wait,
            EventPayload::ContextAdded { key, .. } if key.starts_with("koto/wait") => Kind::Wait,
            EventPayload::ContextAdded { key, .. } if key.starts_with("koto/links/") => Kind::Tree,
            _ => Kind::Run,
        }
    }
}

#[derive(Serialize)]
struct Line<'a> {
    v: u8,
    kind: Kind,
    session: &'a str,
    anchors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a str>,
    token: String,
}

/// Note a `kind` change of the session at `session_dir`.
///
/// Best-effort and silent: the write it tells of has already succeeded, and
/// this runs on every append, where a warning a line would bury the
/// command's own output.
pub fn note(session_dir: &Path, kind: Kind, target: Option<&str>) {
    let Some(session) = session_dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    // A folder with no session in it is a test's or a staging one.
    if session_dir
        .join(crate::session::state_file_name(session))
        .is_file()
    {
        let _ = append(
            session_dir,
            session,
            kind,
            anchors_of(session_dir, session),
            target,
        );
    }
}

/// Note that the session at `session_dir` was removed, once it's gone. What
/// it was held by went with it, so the line names no anchor.
pub fn note_removed(session_dir: &Path) {
    if let Some(session) = session_dir.file_name().and_then(|n| n.to_str()) {
        let _ = append(session_dir, session, Kind::Tree, Vec::new(), None);
    }
}

/// [`note`] for an event appended to the log at `path`. A log that isn't a
/// session's own, at `<base>/<name>/<state file>`, notes nothing.
pub fn note_event(path: &Path, payload: &EventPayload) {
    let Some(dir) = path.parent() else { return };
    let own = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(crate::session::state_file_name);
    if own.is_some() && own.as_deref() == path.file_name().and_then(|n| n.to_str()) {
        note(dir, Kind::of(payload), None);
    }
}

fn append(
    session_dir: &Path,
    session: &str,
    kind: Kind,
    anchors: Vec<String>,
    target: Option<&str>,
) -> Option<()> {
    let base = session_dir.parent()?;
    let mut line = serde_json::to_vec(&Line {
        v: 1,
        kind,
        session,
        anchors,
        target,
        token: token(),
    })
    .ok()?;
    line.push(b'\n');
    let mut file = open(&base.join(CHANGES_FILE)).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() >= TRUNCATE_AT {
        file.set_len(0).ok()?;
    }
    file.write_all(&line).ok()
}

/// The anchors `session` is held by, itself when it is one.
fn anchors_of(session_dir: &Path, session: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if session.starts_with("anchor-") {
        out.push(session.to_string());
    }
    if let Ok(held) = std::fs::read_dir(session_dir.join("ctx/koto/links/held-by")) {
        out.extend(
            held.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.starts_with("anchor-")),
        );
    }
    if out.len() > MAX_ANCHORS {
        out.clear();
    }
    out
}

/// What makes every line different from every other, so a reader can tell
/// whether the last one it read is still where it was.
fn token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos}.{}.{n}", std::process::id())
}

fn open(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(base: &Path, name: &str) -> std::path::PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(dir.join("ctx/koto/links/held-by/anchor-top")).unwrap();
        std::fs::write(dir.join(crate::session::state_file_name(name)), b"{}\n").unwrap();
        dir
    }

    fn lines(base: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(base.join(CHANGES_FILE))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_line_names_the_session_its_anchors_and_the_target() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = session(tmp.path(), "build");
        note(&dir, Kind::Need, Some("raiser-id"));
        let got = lines(tmp.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["v"], 1);
        assert_eq!(got[0]["kind"], "need");
        assert_eq!(got[0]["session"], "build");
        assert_eq!(got[0]["anchors"], serde_json::json!(["anchor-top"]));
        assert_eq!(got[0]["target"], "raiser-id");
    }

    #[test]
    fn a_folder_that_holds_no_session_notes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("loose");
        std::fs::create_dir(&dir).unwrap();
        note(&dir, Kind::Need, None);
        note_event(
            &dir.join("log.jsonl"),
            &EventPayload::WorkflowCancelled {
                state: "a".into(),
                reason: "b".into(),
                replaced_by: None,
                replaced_by_session_id: None,
            },
        );
        assert!(!tmp.path().join(CHANGES_FILE).exists());
    }

    #[test]
    fn the_file_is_truncated_in_place_past_the_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = session(tmp.path(), "build");
        std::fs::write(
            tmp.path().join(CHANGES_FILE),
            vec![b'\n'; TRUNCATE_AT as usize],
        )
        .unwrap();
        note(&dir, Kind::Run, None);
        assert_eq!(lines(tmp.path()).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_path_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = session(tmp.path(), "build");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::write(&elsewhere, b"").unwrap();
        std::os::unix::fs::symlink(&elsewhere, tmp.path().join(CHANGES_FILE)).unwrap();
        note(&dir, Kind::Need, None);
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"");
    }
}
