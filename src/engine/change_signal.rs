//! The store's change signal: one append-only file beside the sessions
//! that gets a line for each command that wrote something another program
//! may be showing.
//!
//! ```text
//! <sessions base>/.changes.jsonl   one JSON object per line, never renamed
//! {"v":1,"id":"1735…","changes":[{"session":"build","kinds":["question"],
//!   "anchors":["anchor-5f…"],"above":["anchor-0c…"],"raisers":["<session id>"],
//!   "dir":"/work/project"}]}
//! ```
//!
//! `koto session dir --json` says where the file is, under `changes`, so a
//! reader neither builds the path nor guesses whether this koto writes one.
//!
//! # What a line means
//!
//! Only "look again", as a wake does ([`crate::engine::wake_signal`]). It
//! carries no state: a reader asks koto what's true now. Each entry of
//! `changes` is one session the command wrote in:
//!
//! - `kinds` says which reads could answer differently: `question` (a
//!   decision record, or a question's content), `wait`, `mode`, `session`
//!   (made, linked, moved, replaced or removed: every read of it) and `step`
//!   (anything else in its log). A reader that meets another kind reads
//!   everything about the session again.
//! - `anchors` are the anchors that hold the session, itself when it is one,
//!   and `above` every other anchor whose open questions can include the
//!   session's: those its chain leads up to, and those that took one over.
//!   Both empty is a session in no anchor's tree.
//! - `raisers` are the session ids whose questions the written records are
//!   about, when they aren't the session's own. An answer is written by who
//!   gives it, so its session isn't where the question stands.
//! - `dir` is the folder the session's run works in.
//!
//! `more` says the entries don't tell everything: the file was new or had
//! just been cut, so earlier lines may be gone, or a link couldn't be read,
//! or there was too much for one line. A reader then reads everything again.
//!
//! A mode change that only moves a live lease's end later isn't one: it
//! changes no answer, and the reader already asks when the lease it knew of
//! runs out. Nothing is written when time alone changes an answer.
//!
//! # Order
//!
//! A command's writes are collected and its line is appended on the way out,
//! after the last of them, so whoever reads the line finds the whole change.
//! A command that goes on for longer than [`HOLD`] after a write, in a gate, an
//! action or a push, has that much announced meanwhile and the rest later.
//! Nothing follows from the order of two lines.
//!
//! # What isn't promised
//!
//! A line can be lost: koto may be killed between the write and the line,
//! and a file it can't append to costs a line and never fails or delays the
//! command. A reader has to look now and then without one. A pull that
//! changes a context value alone, with no event in the log, isn't announced.
//!
//! The line is appended in one write that begins with a newline, so one cut
//! off by a full disk spoils itself alone; readers skip empty lines. The file
//! is truncated in place past [`TRUNCATE_AT`], never fsynced, and opened
//! without following a link or waiting on a pipe, each for the reasons
//! `wake_signal` gives.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::Serialize;

use crate::decisions::chain;
use crate::engine::types::EventPayload;
use crate::session::local::LocalBackend;
use crate::session::SessionBackend;

/// The file's name in the sessions base.
pub const CHANGES_FILE: &str = ".changes.jsonl";

/// The version of the line's format.
pub const FORMAT_VERSION: u32 = 1;

/// Size at which a line truncates the file before it's appended. Larger than
/// a wake file's: every session on the host shares this one, and a reader
/// that finds it truncated has to read everything again.
pub const TRUNCATE_AT: u64 = 256 * 1024;

/// Longest line written. A longer one says `more` in place of its entries.
const MAX_LINE: usize = 4096;

/// How long a change waits for its command to end before it's announced.
#[cfg(not(test))]
const HOLD: std::time::Duration = std::time::Duration::from_millis(200);

/// Which read could answer differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Question,
    Wait,
    Mode,
    Session,
    Step,
}

impl Kind {
    /// The kind of an event appended to a session's log.
    fn of(payload: &EventPayload) -> Self {
        match payload {
            EventPayload::WaitRecorded { .. } | EventPayload::WaitEnded { .. } => Kind::Wait,
            EventPayload::ContextAdded { key, .. } if key.starts_with("koto/wait") => Kind::Wait,
            EventPayload::ContextAdded { key, .. } if key.starts_with("koto/links/") => {
                Kind::Session
            }
            _ => Kind::Step,
        }
    }
}

/// Where a session is: its anchors, those above them, and its folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    anchors: BTreeSet<String>,
    above: BTreeSet<String>,
    dir: Option<PathBuf>,
    /// A link that couldn't be read, so an anchor may be missing.
    partial: bool,
}

impl Place {
    /// Where the session at `session_dir` is now.
    pub fn of(session_dir: &Path) -> Place {
        let (Some(base), Some(session)) = (
            session_dir.parent(),
            session_dir.file_name().and_then(|n| n.to_str()),
        ) else {
            return Place::default();
        };
        let mut place = Place::default();
        place.partial |= !anchors_of(session_dir, session, &mut place.anchors);
        let store = LocalBackend::with_base_dir(base.to_path_buf());
        // Everything the chain leads up to, and whatever took one over.
        let mut reached = BTreeSet::new();
        let read = chain::read(&store, session);
        for link in &read.links {
            place.partial |= link.unreadable.is_some();
            reached.insert(link.session.clone());
            reached.extend(link.hops.iter().map(|h| h.successor.name.clone()));
        }
        place.partial |= read.links.len() >= chain::MAX_CHAIN;
        reached.extend(chain::run_successors(&store, session));
        for name in &reached {
            place.partial |= !anchors_of(&store.session_dir(name), name, &mut place.above);
        }
        place.above = &place.above - &place.anchors;
        let log = session_dir.join(crate::session::state_file_name(session));
        place.dir = crate::engine::persistence::read_header(&log)
            .ok()
            .and_then(|h| h.execution_dir);
        place
    }
}

/// Add the anchors that hold `session` to `out`, itself when it is one.
/// `false` when its links are there and can't be listed.
fn anchors_of(session_dir: &Path, session: &str, out: &mut BTreeSet<String>) -> bool {
    if session.starts_with("anchor-") {
        out.insert(session.to_string());
    }
    match std::fs::read_dir(session_dir.join("ctx/koto/links/held-by")) {
        Ok(held) => {
            out.extend(
                held.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| {
                        n.starts_with("anchor-")
                            && crate::discover::validate_workflow_name(n).is_ok()
                    }),
            );
            true
        }
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// What a command changed in one session.
#[derive(Debug, Default)]
struct Mark {
    kinds: BTreeSet<Kind>,
    raisers: BTreeSet<String>,
    /// Where the session was, for one that's gone when the line is written.
    was: Option<Place>,
}

/// The changes no line tells of yet, by sessions base and session.
#[derive(Debug, Default)]
struct Pending(BTreeMap<PathBuf, BTreeMap<String, Mark>>);

impl Pending {
    fn mark(&mut self, session_dir: &Path) -> Option<&mut Mark> {
        let base = session_dir.parent()?;
        let session = session_dir.file_name()?.to_str()?;
        let of_base = self.0.entry(base.to_path_buf()).or_default();
        Some(of_base.entry(session.to_string()).or_default())
    }

    /// Append one line for each sessions base, and hold nothing any more.
    fn write(&mut self) {
        for (base, marks) in std::mem::take(&mut self.0) {
            let _ = append(&base, &marks);
        }
    }
}

#[derive(Serialize)]
struct Line<'a> {
    v: u32,
    id: String,
    changes: Vec<Change<'a>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    more: bool,
}

#[derive(Serialize)]
struct Change<'a> {
    session: &'a str,
    kinds: &'a BTreeSet<Kind>,
    anchors: BTreeSet<String>,
    above: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    raisers: &'a BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<PathBuf>,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending(BTreeMap::new()));

/// Note a `kind` change of the session at `session_dir`, once it's written.
/// `raiser` is the session id whose question the written record is about.
///
/// Best-effort and silent: the write it tells of has already succeeded, and
/// this runs on every append, where a warning would bury the command's own
/// output.
pub fn note(session_dir: &Path, kind: Kind, raiser: Option<&str>) {
    // A folder with no session in it is a test's or a staging one. A session
    // inside a staging folder is noted when it's put in place: a file written
    // beside it would keep the staging folder from being removed.
    if !holds_session(session_dir) || staged(session_dir) {
        return;
    }
    hold(session_dir, |mark| {
        mark.kinds.insert(kind);
        mark.raisers.extend(raiser.map(str::to_string));
    });
}

/// Note that the session at `session_dir` is gone. `was` is where it was,
/// read before it went.
pub fn note_removed(session_dir: &Path, was: Place) {
    hold(session_dir, |mark| {
        mark.kinds.insert(Kind::Session);
        mark.was = Some(was);
    });
}

/// [`note`] for an event appended to the log at `path`. A log that isn't a
/// session's own, at `<base>/<name>/<state file>`, notes nothing.
pub fn note_event(path: &Path, payload: &EventPayload) {
    note_log(path, Kind::of(payload));
}

/// [`note`] of a `kind` change for the session whose log is at `path`.
pub fn note_log(path: &Path, kind: Kind) {
    let Some(dir) = path.parent() else { return };
    let own = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(crate::session::state_file_name);
    if own.is_some() && own.as_deref() == path.file_name().and_then(|n| n.to_str()) {
        note(dir, kind, None);
    }
}

fn staged(session_dir: &Path) -> bool {
    [Some(session_dir), session_dir.parent()]
        .into_iter()
        .flatten()
        .filter_map(|p| p.file_name()?.to_str())
        .any(|name| {
            [".koto-", ".replace-", ".follow-"]
                .iter()
                .any(|p| name.starts_with(p))
        })
}

fn holds_session(session_dir: &Path) -> bool {
    session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            session_dir
                .join(crate::session::state_file_name(name))
                .is_file()
        })
}

fn pending() -> std::sync::MutexGuard<'static, Pending> {
    PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Change the mark of the session at `session_dir`, and see that a line tells
/// of it: at the command's exit, or after [`HOLD`] when that's sooner.
#[cfg(not(test))]
fn hold(session_dir: &Path, change: impl FnOnce(&mut Mark)) {
    static AT_EXIT: std::sync::Once = std::sync::Once::new();
    let first = {
        let mut held = pending();
        let first = held.0.is_empty();
        if let Some(mark) = held.mark(session_dir) {
            change(mark);
        }
        first
    };
    if first {
        // With no thread to be had, the exit hook alone writes the line.
        let _ = std::thread::Builder::new().spawn(|| {
            std::thread::sleep(HOLD);
            pending().write();
        });
    }
    AT_EXIT.call_once(|| crate::exit::register(|| pending().write()));
}

/// A unit test's command never exits, so each change is a line of its own.
#[cfg(test)]
fn hold(session_dir: &Path, change: impl FnOnce(&mut Mark)) {
    let mut held = pending();
    if let Some(mark) = held.mark(session_dir) {
        change(mark);
    }
    held.write();
}

fn append(base: &Path, marks: &BTreeMap<String, Mark>) -> Option<()> {
    let mut more = false;
    let changes = marks
        .iter()
        .map(|(session, mark)| {
            let dir = base.join(session);
            // One removed and made again since is where it is now.
            let place = match &mark.was {
                Some(was) if !holds_session(&dir) => was.clone(),
                _ => Place::of(&dir),
            };
            more |= place.partial;
            Change {
                session,
                kinds: &mark.kinds,
                anchors: place.anchors,
                above: place.above,
                raisers: &mark.raisers,
                dir: place.dir,
            }
        })
        .collect();
    let mut line = Line {
        v: FORMAT_VERSION,
        id: id(),
        changes,
        more,
    };
    let mut file = open(&base.join(CHANGES_FILE)).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() >= TRUNCATE_AT {
        file.set_len(0).ok()?;
    }
    line.more |= meta.len() == 0 || meta.len() >= TRUNCATE_AT;
    let mut bytes = encode(&line)?;
    if bytes.len() > MAX_LINE {
        line.changes.clear();
        line.more = true;
        bytes = encode(&line)?;
    }
    file.write_all(&bytes).ok()
}

fn encode(line: &Line) -> Option<Vec<u8>> {
    let mut out = vec![b'\n'];
    serde_json::to_writer(&mut out, line).ok()?;
    out.push(b'\n');
    Some(out)
}

/// What makes every line different from every other, so a reader can tell
/// whether the last one it read is still where it was.
fn id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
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

    /// A session of `base` with links of the given kinds to the given peers.
    fn session(base: &Path, name: &str, links: &[(&str, &str)]) -> PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (kind, peer) in links {
            let of = dir.join("ctx/koto/links").join(kind);
            std::fs::create_dir_all(&of).unwrap();
            std::fs::write(of.join(peer), b"{}").unwrap();
        }
        std::fs::write(dir.join(crate::session::state_file_name(name)), b"{}\n").unwrap();
        dir
    }

    fn lines(base: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(base.join(CHANGES_FILE))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_line_names_the_session_its_anchors_and_the_raiser() {
        let tmp = tempfile::tempdir().unwrap();
        session(tmp.path(), "anchor-top", &[]);
        let dir = session(tmp.path(), "build", &[("held-by", "anchor-top")]);
        note(&dir, Kind::Question, Some("raiser-id"));
        let got = lines(tmp.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["v"], 1);
        assert_eq!(
            got[0]["changes"],
            serde_json::json!([{
                "session": "build", "kinds": ["question"],
                "anchors": ["anchor-top"], "above": [], "raisers": ["raiser-id"],
            }])
        );
    }

    /// Two dispatches down, and through a dispatcher that is a held run and
    /// not an anchor: every tree the session's questions show in is named.
    #[test]
    fn above_names_every_anchor_up_the_chain() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        session(base, "anchor-top", &[]);
        session(base, "anchor-mid", &[("dispatched-by", "anchor-top")]);
        session(base, "anchor-side", &[]);
        session(base, "run", &[("held-by", "anchor-side")]);
        session(
            base,
            "anchor-low",
            &[("dispatched-by", "anchor-mid"), ("dispatched-by", "run")],
        );
        let dir = session(base, "build", &[("held-by", "anchor-low")]);
        note(&dir, Kind::Question, None);
        let got = &lines(base)[0]["changes"][0];
        assert_eq!(got["anchors"], serde_json::json!(["anchor-low"]));
        assert_eq!(
            got["above"],
            serde_json::json!(["anchor-mid", "anchor-side", "anchor-top"])
        );
    }

    #[test]
    fn a_commands_changes_are_one_line() {
        let tmp = tempfile::tempdir().unwrap();
        let a = session(tmp.path(), "a", &[]);
        let b = session(tmp.path(), "b", &[]);
        let mut held = Pending::default();
        for (dir, kind) in [(&a, Kind::Step), (&b, Kind::Wait), (&a, Kind::Question)] {
            held.mark(dir).unwrap().kinds.insert(kind);
        }
        held.write();
        held.write();
        let got = lines(tmp.path());
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0]["changes"][0]["kinds"],
            serde_json::json!(["question", "step"])
        );
        assert_eq!(got[0]["changes"][1]["kinds"], serde_json::json!(["wait"]));
    }

    #[test]
    fn a_removed_session_is_named_where_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        session(tmp.path(), "anchor-top", &[]);
        let dir = session(tmp.path(), "build", &[("held-by", "anchor-top")]);
        let was = Place::of(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        note_removed(&dir, was);
        let got = &lines(tmp.path())[0]["changes"][0];
        assert_eq!(got["kinds"], serde_json::json!(["session"]));
        assert_eq!(got["anchors"], serde_json::json!(["anchor-top"]));
    }

    #[test]
    fn a_folder_that_holds_no_session_notes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("loose");
        std::fs::create_dir(&dir).unwrap();
        note(&dir, Kind::Question, None);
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

    /// The first line of a file, and the first after a cut, say that a
    /// reader may have missed some; the next doesn't.
    #[test]
    fn the_file_is_cut_in_place_past_the_cap_and_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = session(tmp.path(), "build", &[]);
        note(&dir, Kind::Step, None);
        note(&dir, Kind::Step, None);
        let got = lines(tmp.path());
        assert_eq!(got[0]["more"], true);
        assert!(got[1].get("more").is_none());
        std::fs::write(
            tmp.path().join(CHANGES_FILE),
            vec![b'\n'; TRUNCATE_AT as usize],
        )
        .unwrap();
        note(&dir, Kind::Step, None);
        let got = lines(tmp.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["more"], true);
    }

    #[test]
    fn a_line_too_long_says_more_in_place_of_its_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let mut held = Pending::default();
        for n in 0..100 {
            let dir = session(tmp.path(), &format!("a-session-with-a-name-{n}"), &[]);
            held.mark(&dir).unwrap().kinds.insert(Kind::Step);
        }
        held.write();
        let got = lines(tmp.path());
        assert_eq!(got[0]["more"], true);
        assert_eq!(got[0]["changes"], serde_json::json!([]));
    }

    /// A link, a pipe or a folder at the path costs the line and nothing
    /// else, and never holds the command up.
    #[cfg(unix)]
    #[test]
    fn what_isnt_a_file_at_the_path_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = session(tmp.path(), "build", &[]);
        let at = tmp.path().join(CHANGES_FILE);
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::write(&elsewhere, b"").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &at).unwrap();
        note(&dir, Kind::Question, None);
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"");
        std::fs::remove_file(&at).unwrap();

        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(at.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid C string and a mode.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        note(&dir, Kind::Question, None);
        std::fs::remove_file(&at).unwrap();

        std::fs::create_dir(&at).unwrap();
        note(&dir, Kind::Question, None);
        assert!(at.is_dir());
    }

    #[test]
    fn a_session_in_a_staging_folder_leaves_no_file_beside_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        for place in [".koto-staging-x/s1", ".replace-s1-1/s1", ".follow-s1-1/s1"] {
            let dir = tmp.path().join(place);
            std::fs::create_dir_all(&dir).unwrap();
            let name = dir.file_name().unwrap().to_str().unwrap();
            std::fs::write(dir.join(crate::session::state_file_name(name)), "{}\n").unwrap();
            note(&dir, Kind::Step, None);
            assert!(
                !dir.parent().unwrap().join(CHANGES_FILE).exists(),
                "{place}"
            );
        }
    }
}
