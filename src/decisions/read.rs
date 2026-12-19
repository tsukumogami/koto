//! The pure read path under `koto decisions list` and `show` (PRD R14 to
//! R16, R44): one session's decisions with their integrity checks.
//! The standing module, above this one, adds the statuses reversals give.
//!
//! It reads decision files and state-file headers straight from disk (and,
//! under the cloud backend, the bucket's decision objects), and never takes
//! a lock, pulls, appends an event or writes a key, a mirror, a spool, a
//! manifest or a bucket object, so the session read and every session
//! between it and the reader stay byte-identical.

use serde_json::Value;

use super::body::DecisionBody;
use super::chain;
use super::store;
use crate::session::{Backend, SessionBackend};

pub use koto_session_reader::decisions::entry::{Entry, UNREADABLE_REASON};

/// The session id the local state file of `session` names, read with no
/// lock and no pull.
pub fn local_session_id(backend: &Backend, session: &str) -> Option<String> {
    session_id(backend, session, false)
}

/// The session id the state file of `session` names, read from the file
/// without a lock or a pull; under the cloud backend with no local copy,
/// from the bucket's state file.
pub(crate) fn session_id(backend: &Backend, session: &str, remote: bool) -> Option<String> {
    let path = backend
        .session_dir(session)
        .join(crate::session::state_file_name(session));
    if let Some(id) = crate::session::links::LinkHints::from_state_file(&path).session_id {
        return Some(id);
    }
    match backend {
        Backend::Cloud(_) if !remote => None,
        Backend::Cloud(cloud) => cloud
            .remote_header(session)
            .ok()
            .flatten()
            .map(|h| h.session_id)
            .filter(|id| !id.is_empty()),
        Backend::Local(_) => None,
    }
}

/// The session id `session`'s copy was imported from, as its
/// `koto/imported-from` records it in this host's copy. A body carrying
/// that id was carried by the import and reads as the session's own.
fn imported_from_id(backend: &Backend, session: &str) -> Option<String> {
    let path = backend
        .session_dir(session)
        .join("ctx")
        .join(crate::session::hierarchy::IMPORTED_FROM_KEY);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let record: crate::session::hierarchy::ImportedFrom = serde_json::from_slice(&bytes).ok()?;
    Some(record.from_session_id).filter(|id| !id.is_empty())
}

/// Every decision in `session`'s two areas, readable or not, after the
/// integrity checks: a file whose name isn't a decision id, an id in both
/// areas, a body that doesn't parse or whose own id, session name or
/// session id disagrees with where it was read, and an aimed body that
/// isn't a reversal or whose target id isn't its `koto/aimed/<t>/`
/// directory, each make the affected entries unreadable.
pub fn read_session(backend: &Backend, session: &str) -> Vec<Entry> {
    read_session_with(backend, session, true)
}

/// [`read_session`], reaching the bucket only when `remote` is set.
pub fn read_session_with(backend: &Backend, session: &str, remote: bool) -> Vec<Entry> {
    read_listed(
        backend,
        session,
        store::list_with(backend, session, remote),
        remote,
    )
}

/// [`read_session`] over a listing already made, reading the session's id
/// from the bucket when this host holds no copy only when `remote` is set.
pub fn read_listed(
    backend: &Backend,
    session: &str,
    listing: store::Listing,
    remote: bool,
) -> Vec<Entry> {
    read_listed_as(backend, session, listing, || {
        session_id(backend, session, remote)
    })
}

/// [`read_listed`] with the session's id from `own_id`, which is asked
/// only when the listing holds an entry, so a caller that reads one
/// session many times can resolve its id once, and an empty listing never
/// reaches the bucket for it (koto#841).
pub(crate) fn read_listed_as(
    backend: &Backend,
    session: &str,
    listing: store::Listing,
    own_id: impl FnOnce() -> Option<String>,
) -> Vec<Entry> {
    let mut listing = listing;
    if listing.problem.as_deref() == Some(super::REPLACED_PROBLEM) {
        listing.problem = Some(replaced_problem(backend, session));
    }
    koto_session_reader::decisions::entry::read_listed_owned(session, listing, || {
        koto_session_reader::decisions::entry::OwnIds {
            header: own_id(),
            absorbed: absorbed_pairs(backend, session),
            imported: imported_from_id(backend, session),
        }
    })
}

/// What a session holding the replace marker reads as: replaced, and where
/// its decisions are read now, from its seal when this host holds its log.
fn replaced_problem(backend: &Backend, session: &str) -> String {
    let path = backend
        .session_dir(session)
        .join(crate::session::state_file_name(session));
    match koto_session_reader::engine::persistence::read_fence(&path) {
        Ok(Some(f)) if f.is_replace_seal() => format!(
            "{} by '{}' (session {}); read its decisions there",
            koto_session_reader::decisions::REPLACED_DETAIL_PREFIX,
            f.by,
            f.by_session_id
        ),
        _ => super::REPLACED_PROBLEM.to_string(),
    }
}

/// The `(name, session id)` pairs `session`'s header absorbed, read from
/// this host's copy; none when it holds no copy or the header can't be
/// read.
pub(crate) fn absorbed_pairs(backend: &Backend, session: &str) -> Vec<(String, String)> {
    let path = backend
        .session_dir(session)
        .join(crate::session::state_file_name(session));
    koto_session_reader::engine::persistence::read_header(&path)
        .map(|h| {
            h.absorbed
                .into_iter()
                .filter(|a| !a.session_id.is_empty())
                .map(|a| (a.name, a.session_id))
                .collect()
        })
        .unwrap_or_default()
}

/// The filters R14 names; every one given must hold (AND).
#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub kind: Option<String>,
    pub decider: Option<String>,
    /// `field=value`: the subject field equals the value, or for `path`
    /// the subject's `paths` holds it.
    pub subject: Vec<(String, String)>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub run_mode: Option<String>,
    pub defaulted: Option<bool>,
    /// Only reversals whose standing path holds a supersede hop from this
    /// fenced session (R41).
    pub fenced: Option<String>,
}

impl Filters {
    pub fn matches(&self, body: &DecisionBody) -> bool {
        self.fenced.as_deref().is_none_or(|f| {
            body.kind == "reverse"
                && body
                    .path
                    .as_deref()
                    .is_some_and(|p| p.iter().any(|s| s.is_hop() && s.session == f))
        }) && self.kind.as_deref().is_none_or(|k| body.kind == k)
            && self
                .decider
                .as_deref()
                .is_none_or(|d| body.decider.kind() == d)
            && self.subject.iter().all(|(field, value)| {
                if field == "path" {
                    body.subject
                        .get("paths")
                        .and_then(Value::as_array)
                        .is_some_and(|ps| ps.iter().any(|p| p.as_str() == Some(value)))
                } else {
                    body.subject.get(field).and_then(Value::as_str) == Some(value.as_str())
                }
            })
            && self
                .since
                .as_deref()
                .is_none_or(|t| body.time.as_str() >= t)
            && self.until.as_deref().is_none_or(|t| body.time.as_str() < t)
            && self
                .run_mode
                .as_deref()
                .is_none_or(|m| body.authority.run_mode.value == m)
            && self.defaulted.is_none_or(|d| body.decider.defaulted() == d)
    }
}

/// Sort entries by time, then session, then id; unreadable entries,
/// which have no time, go last in session and id order.
pub fn sort(entries: &mut [Entry]) {
    entries.sort_by_key(sort_key);
}

/// The key [`sort`] orders entries by: readable ones first, by time, then
/// the recording session's name, then id.
pub fn sort_key(e: &Entry) -> (u8, String, String, String) {
    match e {
        Entry::Decision(body) => (
            0,
            body.time.clone(),
            body.session.name.clone(),
            body.id.clone(),
        ),
        Entry::Unreadable { session, id, .. } => (
            1,
            String::new(),
            session.clone(),
            id.clone().unwrap_or_default(),
        ),
    }
}

/// The sessions in the local store whose chain, walked now, includes
/// `root`: every session below it, through any number of finished
/// sessions in between. Sorted by name.
///
/// `root` stands in the position of each fenced session whose confirmed
/// supersede hops reach it (R39), so the sessions below those are below
/// `root` too. The successor's own links add nothing here beyond its own
/// chain walk.
pub fn sessions_below(backend: &Backend, root: &str) -> Vec<String> {
    let all = local_sessions(backend);
    let mut roots = chain::predecessors(backend, &all, root);
    roots.push(root.to_string());
    all.into_iter()
        .filter(|n| n != root)
        .filter(|n| {
            chain::snapshot(backend, n)
                .links
                .iter()
                .any(|l| roots.contains(&l.session))
        })
        .collect()
}

/// Set in a test to have every store-wide enumeration ([`local_sessions`])
/// say so on stderr, so a test can tell a bounded command made none.
pub const STORE_SCAN_PROBE_ENV: &str = "KOTO_TEST_STORE_SCAN_PROBE";

/// The line [`local_sessions`] prints under [`STORE_SCAN_PROBE_ENV`].
pub const STORE_SCAN_PROBE_LINE: &str = "koto: store: every session enumerated";

/// The local sessions holding a `koto/aimed/<target>/` directory, under the
/// local sessions directory `base`. Only the directory names are read, never
/// a decision file, so it stands in for the bucket's index of aimed records
/// under the local backend.
pub fn local_aimed_holders(base: &std::path::Path, target: &str) -> Vec<String> {
    if !koto_session_reader::decisions::entry::is_target_id(target) {
        return Vec::new();
    }
    let Ok(dir) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut out: Vec<String> = dir
        .flatten()
        .filter(|e| {
            e.path()
                .join("ctx")
                .join(super::AIMED_AREA)
                .join(target)
                .is_dir()
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// Every session in the local store, sorted by name.
pub fn local_sessions(backend: &Backend) -> Vec<String> {
    if std::env::var_os(STORE_SCAN_PROBE_ENV).is_some() {
        eprintln!("{STORE_SCAN_PROBE_LINE}");
    }
    let base = match backend {
        Backend::Local(l) => l.base_dir().to_path_buf(),
        Backend::Cloud(c) => c.local().base_dir().to_path_buf(),
    };
    let Ok(dir) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut names: Vec<String> = dir
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| chain::session_present(backend, n))
        .collect();
    names.sort();
    names
}
