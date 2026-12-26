//! The home wake file: one append-only file for a whole session store that
//! gets a line after each change to a step or a session on this host.
//!
//! ```text
//! <koto root>/_changes.jsonl   one JSON object per line, cut in place
//! ```
//!
//! [`crate::engine::wake_signal`] rings one waiting session. This file is
//! for a program that follows many sessions and would otherwise run koto's
//! reads on a timer.
//!
//! # What a line means
//!
//! Only "look again". A line names what changed ([`Kind`]) and in which
//! session, by name and id, and for a change in the tree the other sessions
//! concerned, by name. It never says what the change was, so a reader asks
//! koto. It is a hint: it can be lost, and nothing in koto reads the file
//! back.
//!
//! # When it is written
//!
//! Right after the change is on this host's disk, before any upload, by the
//! process that made it. What a pull brings writes no line.
//!
//! # Which stores have one
//!
//! The switch is the store's: [`HomeWake::of_store`] for the store the user
//! works in, and [`HomeWake::silent`] for every other, a staging folder
//! included, which is what [`LocalBackend::with_base_dir`] builds. Whoever
//! renames a finished staging folder into place rings on the real store.
//!
//! # The file
//!
//! A ring appends one line in a single `write` on an `O_APPEND` descriptor,
//! so concurrent rings never interleave. It takes the file's lock without
//! waiting, and only the holder may cut the file, to zero and in place, once
//! it has reached [`CUT_AT`]. A ring that doesn't get the lock appends
//! without cutting; should the holder cut right after, that line is lost,
//! and so is the last line the reader kept, which sends it to a full read.
//!
//! `docs/STABILITY.md` holds what a reader may rely on.
//!
//! [`LocalBackend::with_base_dir`]: crate::session::local::LocalBackend::with_base_dir

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use koto_session_reader::source::SessionsDir;
use serde::Serialize;

use crate::engine::types::EventPayload;
use crate::session::context_log::WRITER_KOTO;
use crate::session::links::{LinkHints, LinkKind, LINKS_PREFIX};
use crate::session::parent_link::PARENT_KEY;

/// The file's name, in the koto root or in the base `KOTO_SESSIONS_BASE`
/// names.
pub const FILE_NAME: &str = "_changes.jsonl";

/// The version of the line format. It goes up only when a reader of the
/// version before would break; a new field or kind isn't that.
pub const FORMAT_VERSION: u32 = 1;

/// Size at which a ring cuts the file before appending.
pub const CUT_AT: u64 = 256 * 1024;

/// The kinds of link that only record a wait or a close, so making or
/// removing one writes no line. Listed as what doesn't count, so a kind
/// added later gets a line unless somebody decides otherwise.
const LINKS_WITHOUT_A_LINE: [LinkKind; 2] = [LinkKind::WaitedBy, LinkKind::Closes];

/// What changed. No name says what became of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A session took a step.
    Step,
    /// A session was made, linked, unlinked or moved in the tree, or an
    /// anchor closed.
    Session,
}

impl Kind {
    /// Every kind this koto writes, as `koto session dir --json` lists them.
    pub const ALL: [Kind; 2] = [Kind::Step, Kind::Session];

    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::Step => "step",
            Kind::Session => "session",
        }
    }
}

/// The session a line is about. The id is left out when its header can't be
/// read.
#[derive(Debug, Serialize)]
struct Changed<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

/// Another session a line names, by name alone. A link and a move record a
/// name, and the id koto finds for it can be another session's: one in
/// another workspace, or one that had the name before.
#[derive(Debug, Serialize)]
struct Peer {
    name: String,
}

/// One line. `token` exists so no two lines are the same.
#[derive(Debug, Serialize)]
struct Line<'a> {
    kind: &'static str,
    session: Changed<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<Peer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_parent: Option<Peer>,
    token: String,
}

/// The directory the home wake file of the store at `sessions` lives in: the
/// koto root, or the base itself when `KOTO_SESSIONS_BASE` moved the store.
fn dir_of(sessions: &SessionsDir) -> &Path {
    match sessions {
        SessionsDir::SessionsBase(base) => base,
        SessionsDir::UnderRoot { root, .. } => root,
    }
}

/// What `koto session dir --json` says of the file. Creates nothing.
pub fn describe(sessions: &SessionsDir) -> serde_json::Value {
    serde_json::json!({
        "path": dir_of(sessions).join(FILE_NAME).display().to_string(),
        "format": FORMAT_VERSION,
        "kinds": Kind::ALL.map(Kind::as_str),
    })
}

/// A store's hand on its home wake file. Every method returns nothing: a
/// line that can't be written is one warning on stderr for the whole
/// command and never changes its result.
#[derive(Debug, Clone, Default)]
pub struct HomeWake {
    /// The file and the sessions directory ids are read from; `None` for a
    /// store that writes no lines.
    store: Option<(PathBuf, PathBuf)>,
}

impl HomeWake {
    /// Writes no lines.
    pub fn silent() -> Self {
        Self::default()
    }

    /// Writes the lines of the store at `sessions`.
    pub fn of_store(sessions: &SessionsDir) -> Self {
        let base = match sessions {
            SessionsDir::SessionsBase(base) => base,
            SessionsDir::UnderRoot { dir, .. } => dir,
        };
        Self {
            store: Some((dir_of(sessions).join(FILE_NAME), base.clone())),
        }
    }

    /// `payload` was committed to `session`'s log: a line for a step and for
    /// a move in the tree, none for any other event.
    pub fn committed(&self, session: &str, payload: &EventPayload) {
        match payload {
            EventPayload::Transitioned { .. }
            | EventPayload::DirectedTransition { .. }
            | EventPayload::Rewound { .. }
            | EventPayload::WorkflowCancelled { .. } => self.ring(Kind::Step, session, None, None),
            EventPayload::DispatcherCorrected(moved) => self.ring(
                Kind::Session,
                session,
                Some(moved.new.clone()),
                moved.old.clone(),
            ),
            _ => {}
        }
    }

    /// `session` was made, or an anchor of that name closed.
    pub fn session_changed(&self, session: &str) {
        self.ring(Kind::Session, session, None, None);
    }

    /// `writer` stored `content` under `key` in `session`: a line when that
    /// made a link. Only koto itself makes one; a pull stores the links
    /// another host made, under a writer of its own.
    pub fn stored(&self, session: &str, key: &str, content: &[u8], writer: Option<&str>) {
        if writer != Some(WRITER_KOTO) {
            return;
        }
        if let Some(parent) = self.linked_peer(key, content) {
            self.ring(Kind::Session, session, Some(parent), None);
        }
    }

    /// Whether removing the key `key` writes a line, so that whoever removes
    /// it has to read what it holds first, for [`HomeWake::removed`].
    pub fn tells_of_removing(&self, key: &str) -> bool {
        self.store.is_some() && (key == PARENT_KEY || tree_link_peer(key).is_some())
    }

    /// The key `key` holding `content` was removed from `session`: a line
    /// when it was a link.
    pub fn removed(&self, session: &str, key: &str, content: &[u8]) {
        if let Some(old) = self.linked_peer(key, content) {
            self.ring(Kind::Session, session, None, Some(old));
        }
    }

    /// Who the link at `key`, holding `content`, names, or `None` for a key
    /// that is no link in the tree.
    fn linked_peer(&self, key: &str, content: &[u8]) -> Option<String> {
        self.store.as_ref()?;
        if key == PARENT_KEY {
            let body: serde_json::Value = serde_json::from_slice(content).ok()?;
            return Some(body["session"].as_str()?.to_string());
        }
        tree_link_peer(key).map(str::to_string)
    }

    /// Append the line. See the module's header for the lock and the cut.
    fn ring(&self, kind: Kind, session: &str, parent: Option<String>, old_parent: Option<String>) {
        let Some((path, sessions)) = &self.store else {
            return;
        };
        let log = crate::session::validate::session_folder(sessions, session)
            .join(crate::session::state_file_name(session));
        let line = Line {
            kind: kind.as_str(),
            session: Changed {
                name: session,
                id: LinkHints::from_state_file(&log).session_id,
            },
            parent: parent.map(|name| Peer { name }),
            old_parent: old_parent.map(|name| Peer { name }),
            token: crate::engine::wake_signal::next_token(),
        };
        let written = serde_json::to_string(&line)
            .map_err(std::io::Error::from)
            .and_then(|line| append(path, &format!("{line}\n")));
        if let Err(e) = written {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "warning: could not write to {}, so a program following it isn't told of \
                     this command's changes: {e}",
                    path.display()
                );
            }
        }
    }
}

/// Who the link key `key` names, or `None` for a key that is no link in the
/// tree.
fn tree_link_peer(key: &str) -> Option<&str> {
    let (kind, peer) = key.strip_prefix(LINKS_PREFIX)?.split_once('/')?;
    (!LINKS_WITHOUT_A_LINE.iter().any(|k| k.as_str() == kind)).then_some(peer)
}

/// Append `line` to the file at `path`, creating it private to its owner and
/// cutting it first when it is due and this process holds its lock.
fn append(path: &Path, line: &str) -> std::io::Result<()> {
    let mut file = crate::engine::wake_signal::open_for_ring(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    // Held until `file` closes. The size is read under it, so two rings
    // never both cut for the same growth.
    if try_lock(&file) && file.metadata()?.len() >= CUT_AT {
        file.set_len(0)?;
    }
    file.write_all(line.as_bytes())
}

/// Take the file's lock without waiting; whether this process has it.
#[cfg(unix)]
fn try_lock(file: &std::fs::File) -> bool {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is borrowed from `file`, which outlives the call.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

#[cfg(not(unix))]
fn try_lock(_file: &std::fs::File) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(root: &Path) -> HomeWake {
        HomeWake::of_store(&SessionsDir::UnderRoot {
            root: root.to_path_buf(),
            dir: root.join("sessions"),
        })
    }

    fn lines(root: &Path) -> Vec<String> {
        std::fs::read_to_string(root.join(FILE_NAME))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Grow the file to just under `size` with whole lines.
    fn fill(root: &Path, size: u64) {
        let line = format!("{{\"kind\":\"filler\",\"pad\":\"{}\"}}\n", "x".repeat(200));
        let n = (size - 1) / line.len() as u64;
        std::fs::write(root.join(FILE_NAME), line.repeat(n as usize)).unwrap();
    }

    /// Ring until a file [`fill`] left just short of the cut is due for one.
    /// It lacks less than one filler line, so a few rings do; a ring that
    /// writes nothing fails here rather than running on.
    fn ring_until_due(wake: &HomeWake, root: &Path) {
        for _ in 0..10 {
            if std::fs::metadata(root.join(FILE_NAME)).unwrap().len() >= CUT_AT {
                return;
            }
            wake.session_changed("a");
        }
        panic!("ten rings didn't bring the file to {CUT_AT} bytes");
    }

    #[test]
    fn a_silent_store_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        HomeWake::silent().session_changed("a");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn no_two_lines_are_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        for _ in 0..50 {
            wake.session_changed("a");
        }
        let all = lines(tmp.path());
        let distinct: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!((all.len(), distinct.len()), (50, 50));
    }

    #[test]
    fn links_that_place_no_session_in_the_tree_write_no_line() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        for kind in LinkKind::ALL {
            let before = lines(tmp.path()).len();
            let key = crate::session::links::link_key(kind, "peer");
            wake.stored("a", &key, b"{}", Some(WRITER_KOTO));
            let wrote = lines(tmp.path()).len() - before;
            let counts = !matches!(kind, LinkKind::WaitedBy | LinkKind::Closes);
            assert_eq!(wrote, usize::from(counts), "{kind}");
        }
        // A kind this koto doesn't know counts until somebody decides not.
        let before = lines(tmp.path()).len();
        wake.stored("a", "koto/links/later/peer", b"{}", Some(WRITER_KOTO));
        assert_eq!(lines(tmp.path()).len(), before + 1);
    }

    #[test]
    fn a_line_never_gives_the_id_a_link_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        let content = br#"{"session":"peer","session_id":"not-to-be-told"}"#;
        let mut keys: Vec<String> = LinkKind::ALL
            .map(|kind| crate::session::links::link_key(kind, "peer"))
            .to_vec();
        keys.push(PARENT_KEY.to_string());
        for key in &keys {
            wake.stored("a", key, content, Some(WRITER_KOTO));
            wake.removed("a", key, content);
        }
        let all = lines(tmp.path());
        let named = |field: &str| {
            let peer = format!("\"{field}\":{{\"name\":\"peer\"}}");
            all.iter().filter(|l| l.contains(&peer)).count()
        };
        let counted = keys.len() - LINKS_WITHOUT_A_LINE.len();
        assert_eq!((named("parent"), named("old_parent")), (counted, counted));
    }

    #[test]
    fn a_removed_key_is_read_first_only_when_it_writes_a_line() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        let content = br#"{"session":"peer"}"#;
        let mut keys: Vec<String> = LinkKind::ALL
            .map(|kind| crate::session::links::link_key(kind, "peer"))
            .to_vec();
        keys.extend([PARENT_KEY, "plan.md", "koto/decisions/000000000001"].map(String::from));
        for key in keys {
            let before = lines(tmp.path()).len();
            wake.removed("a", &key, content);
            let wrote = lines(tmp.path()).len() > before;
            assert_eq!(wake.tells_of_removing(&key), wrote, "{key}");
            assert!(!HomeWake::silent().tells_of_removing(&key), "{key}");
        }
        assert!(wake.tells_of_removing(PARENT_KEY));
        assert!(!wake.tells_of_removing("plan.md"));
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_and_cut_in_place_at_256_kib() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE_NAME);
        let wake = store(tmp.path());
        wake.session_changed("a");
        let made = std::fs::metadata(&path).unwrap();
        assert_eq!(made.permissions().mode() & 0o777, 0o600);

        fill(tmp.path(), 256 * 1024);
        let below = std::fs::metadata(&path).unwrap().len();
        assert!(below < 256 * 1024);
        wake.session_changed("a");
        assert!(std::fs::metadata(&path).unwrap().len() > below, "cut early");
        ring_until_due(&wake, tmp.path());
        wake.session_changed("last");
        let all = lines(tmp.path());
        assert_eq!(all.len(), 1, "cut to the new line alone");
        assert!(all[0].contains("\"last\""));
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), made.ino());
    }

    /// The place and the last line a reader keeps, as `STABILITY.md` tells it
    /// to.
    struct Reader {
        end: usize,
        last: String,
    }

    impl Reader {
        fn at_end(root: &Path) -> Self {
            let text = std::fs::read_to_string(root.join(FILE_NAME)).unwrap();
            Reader {
                end: text.len(),
                last: text.lines().last().unwrap().to_string(),
            }
        }

        /// Whether the last line is still in its place.
        fn keeps_its_place(&self, root: &Path) -> bool {
            let bytes = std::fs::read(root.join(FILE_NAME)).unwrap();
            let line = format!("{}\n", self.last);
            bytes
                .get(self.end - line.len()..self.end)
                .is_some_and(|there| there == line.as_bytes())
        }
    }

    #[test]
    fn a_reader_notices_a_cut_after_the_file_grew_past_its_old_place() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        fill(tmp.path(), CUT_AT);
        ring_until_due(&wake, tmp.path());
        let reader = Reader::at_end(tmp.path());
        assert!(reader.keeps_its_place(tmp.path()));

        // Cut, and shorter than the reader's place.
        wake.session_changed("a");
        assert!(!reader.keeps_its_place(tmp.path()));

        // A place early in the file, so lines of one length can grow past it
        // without another cut and land exactly on it.
        for _ in 0..20 {
            wake.session_changed("a");
        }
        let reader = Reader::at_end(tmp.path());
        fill(tmp.path(), CUT_AT);
        ring_until_due(&wake, tmp.path());
        for _ in 0..40 {
            wake.session_changed("a");
        }
        let len = std::fs::metadata(tmp.path().join(FILE_NAME)).unwrap().len();
        assert!(len as usize > reader.end && len < CUT_AT, "{len}");
        assert!(!reader.keeps_its_place(tmp.path()));
    }

    #[cfg(unix)]
    #[test]
    fn a_ring_that_misses_the_lock_neither_waits_nor_cuts() {
        let tmp = tempfile::tempdir().unwrap();
        let wake = store(tmp.path());
        fill(tmp.path(), CUT_AT + 4096);
        let path = tmp.path().join(FILE_NAME);
        let before = std::fs::metadata(&path).unwrap().len();
        assert!(before >= CUT_AT);
        let held = std::fs::File::open(&path).unwrap();
        assert!(try_lock(&held));
        wake.session_changed("a");
        assert!(std::fs::metadata(&path).unwrap().len() > before);
        drop(held);
        wake.session_changed("a");
        assert_eq!(lines(tmp.path()).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_fifo_at_the_place_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE_NAME);
        let target = tmp.path().join("target");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(append(&path, "x\n").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"");

        std::fs::remove_file(&path).unwrap();
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(append(&path, "x\n").is_err());
    }
}
