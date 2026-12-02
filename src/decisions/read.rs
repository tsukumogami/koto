//! The pure read path under `koto decisions list` and `show` (PRD R14 to
//! R16, R44): one session's decisions with their integrity checks.
//! The standing module, above this one, adds the statuses reversals give.
//!
//! It reads decision files and state-file headers straight from disk (and,
//! under the cloud backend, the bucket's decision objects), and never takes
//! a lock, pulls, appends an event or writes a key, a mirror, a spool, a
//! manifest or a bucket object, so the session read and every session
//! between it and the reader stay byte-identical.

use serde_json::{json, Value};

use super::body::DecisionBody;
use super::chain;
use super::is_decision_id;
use super::store::{self, Area};
use crate::session::{Backend, SessionBackend};

/// A decision's status as its body alone shows it, before any reversal
/// is applied.
fn status_of(body: &DecisionBody) -> &'static str {
    if body.kind == "refused" {
        "refused"
    } else {
        "in-effect"
    }
}

/// One entry a read found: a readable decision, or something unreadable.
/// The `reason` code an unreadable entry lists with: the file failed one of
/// the integrity checks [`read_session`] makes, which `detail` names.
pub const UNREADABLE_REASON: &str = "integrity";

// BEGIN koto-session-reader copy: session_questions/store.rs
#[derive(Debug, Clone)]
pub enum Entry {
    Decision(Box<DecisionBody>),
    Unreadable {
        session: String,
        id: Option<String>,
        reason: String,
    },
}
// END koto-session-reader copy

impl Entry {
    pub fn to_json(&self) -> Value {
        match self {
            Entry::Decision(body) => json!({
                "session": body.session.name,
                "id": body.id,
                "status": status_of(body),
                "decision": body,
            }),
            Entry::Unreadable {
                session,
                id,
                reason,
            } => json!({
                "session": session,
                "id": id,
                "status": "unreadable",
                // `reason` is a code on every entry; what failed is in
                // `detail`.
                "reason": UNREADABLE_REASON,
                "detail": reason,
            }),
        }
    }
}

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
// BEGIN koto-session-reader copy: session_questions/store.rs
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
// END koto-session-reader copy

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
// BEGIN koto-session-reader copy: session_questions/store.rs
pub(crate) fn read_listed_as(
    backend: &Backend,
    session: &str,
    listing: store::Listing,
    own_id: impl FnOnce() -> Option<String>,
) -> Vec<Entry> {
    let unreadable = |id: Option<String>, reason: String| Entry::Unreadable {
        session: session.to_string(),
        id,
        reason,
    };
    if let Some(problem) = listing.problem {
        return vec![unreadable(None, problem)];
    }
    if listing.found.is_empty() {
        return Vec::new();
    }
    let own_id = own_id();
    let imported_id = imported_from_id(backend, session);

    let mut seen_in: std::collections::BTreeMap<String, Vec<Area>> = Default::default();
    for f in &listing.found {
        seen_in
            .entry(f.name.clone())
            .or_default()
            .push(f.area.clone());
    }

    let mut out = Vec::new();
    for f in listing.found {
        if !is_decision_id(&f.name) {
            out.push(unreadable(
                None,
                format!(
                    "'{}' in {:?} isn't a decision id",
                    sanitize(&f.name),
                    f.area
                ),
            ));
            continue;
        }
        if seen_in.get(&f.name).is_some_and(|areas| areas.len() > 1) {
            if seen_in[&f.name].first() == Some(&f.area) {
                out.push(unreadable(
                    Some(f.name.clone()),
                    "the id appears in more than one area".to_string(),
                ));
            }
            continue;
        }
        let checked = f
            .bytes
            .and_then(|bytes| DecisionBody::parse(&bytes))
            .and_then(|body| {
                if body.id != f.name {
                    return Err("the body's id isn't its file name".to_string());
                }
                // A body an import carried names the source session.
                let carried = imported_id.as_deref() == Some(body.session.id.as_str());
                if body.session.name != session && !carried {
                    return Err("the body names another session".to_string());
                }
                if !carried && own_id.as_deref().is_some_and(|id| id != body.session.id) {
                    return Err("the body's session id isn't the session's".to_string());
                }
                match &f.area {
                    Area::Aimed(target) => {
                        let what = match body.kind.as_str() {
                            "reverse" => "reversal",
                            "answer" => "answer",
                            "readdress" => "pass-up",
                            _ => {
                                return Err("an aimed decision is neither a reversal, an \
                                            answer nor a pass-up"
                                    .to_string())
                            }
                        };
                        if body.target.as_ref().is_none_or(|t| &t.id != target) {
                            return Err(format!(
                                "the {what}'s target isn't the session it is filed under"
                            ));
                        }
                    }
                    Area::Decisions if body.kind == "reverse" => {
                        return Err("a reversal sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "answer" => {
                        return Err("an answer sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "readdress" => {
                        return Err("a pass-up sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions => {}
                }
                Ok(body)
            });
        match checked {
            Ok(body) => out.push(Entry::Decision(Box::new(body))),
            Err(reason) => out.push(unreadable(Some(f.name.clone()), reason)),
        }
    }
    out
}
// END koto-session-reader copy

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

/// Every session in the local store, sorted by name.
pub fn local_sessions(backend: &Backend) -> Vec<String> {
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

/// Strip control and terminal escape characters from text read from a
/// session, for an error message.
// BEGIN koto-session-reader copy: session_questions/store.rs
fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(64).collect()
}
// END koto-session-reader copy
