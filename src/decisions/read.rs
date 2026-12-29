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

/// The key `session`'s fence cutoff has in an index: its session id, read
/// from this host's copy only, or its name when that can't be read.
pub(crate) fn fence_key(backend: &Backend, session: &str) -> String {
    session_id(backend, session, false)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| session.to_string())
}

/// `name` without the parts a rename adds: `_r<N>` from a move aside and
/// `~<N>` from a retry, where one ends the name or a dotted segment. Two
/// names a rename could connect read the same here, which proves nothing
/// about the sessions: only their ids do.
pub(crate) fn name_before_moves(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let after = rest
            .strip_prefix("_r")
            .or_else(|| rest.strip_prefix('~'))
            .and_then(|number| {
                let after = number.trim_start_matches(|c: char| c.is_ascii_digit());
                let ends =
                    after.is_empty() || after.starts_with(['.', '~']) || after.starts_with("_r");
                (after.len() < number.len() && ends).then_some(after)
            });
        match after {
            Some(after) => rest = after,
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// The name this host's store holds session `id` under, which was recorded
/// as `name`: `name` itself, or the one a rename gave it since. When a
/// replace ended session `id` there, its successor under such a name, which
/// took the id over. `name` when none of them holds it, so a caller reads
/// what it would have read.
pub(crate) fn holder_now(backend: &Backend, name: &str, id: &str) -> String {
    let is_it = |n: &str| local_session_id(backend, n).as_deref() == Some(id);
    if is_it(name) {
        return name.to_string();
    }
    let base = match backend {
        Backend::Local(l) => l.base_dir(),
        Backend::Cloud(c) => c.local().base_dir(),
    };
    let plain = name_before_moves(name);
    let renamed: Vec<String> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != name && name_before_moves(n) == plain)
        .collect();
    let took_over = |n: &str| absorbed_pairs(backend, n).iter().any(|(_, i)| i == id);
    // A header id beats an absorbed one.
    let holder = renamed.iter().find(|n| is_it(n));
    holder
        .or_else(|| renamed.iter().find(|n| !took_over(name) && took_over(n)))
        .map_or_else(|| name.to_string(), String::clone)
}

/// The session id `session`'s copy was imported from, as its
/// `koto/imported-from` records it in this host's copy, or, in a session
/// that replaced an import, as its log says ([`Carried`]). A body carrying that
/// id was carried by the import and reads as the session's own.
pub(crate) fn imported_from_id(backend: &Backend, session: &str) -> Option<String> {
    let path = backend
        .session_dir(session)
        .join("ctx")
        .join(crate::session::hierarchy::IMPORTED_FROM_KEY);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return match carried_before_replace(backend, session) {
                Carried::From(id) => Some(id),
                Carried::Unsaid | Carried::Nothing => None,
            };
        }
        Err(_) => return None,
    };
    if !meta.file_type().is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let record: crate::session::hierarchy::ImportedFrom = serde_json::from_slice(&bytes).ok()?;
    Some(record.from_session_id).filter(|id| !id.is_empty())
}

/// What the log of a session that replaced another says of an import before
/// the replace. A replace carries the records and not `koto/imported-from`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Carried {
    /// No import.
    Nothing,
    /// The session id the records an import carried keep.
    From(String),
    /// A replace with `--restart` started the log, which doesn't say what
    /// the earlier one held.
    Unsaid,
}

impl Carried {
    pub(crate) fn of(events: &[crate::engine::types::Event]) -> Self {
        use crate::engine::types::EventPayload;
        events
            .iter()
            .rev()
            .find_map(|e| match &e.payload {
                // An import carries only what its source recorded itself, so
                // the newest one names them all.
                EventPayload::SessionImported {
                    from_session_id, ..
                } if !from_session_id.is_empty() => Some(Self::From(from_session_id.clone())),
                EventPayload::SessionAbsorbed(a) if a.restart => Some(Self::Unsaid),
                _ => None,
            })
            .unwrap_or(Self::Nothing)
    }

    /// Whether a read leaves out `bytes`, a record a session holds that took
    /// over the sessions `absorbed` names and whose own id is `id`. When the
    /// log doesn't say whose records an import carried, the intact records of
    /// any other session are.
    pub(crate) fn leaves_out(
        &self,
        area: &store::Area,
        bytes: &[u8],
        id: &str,
        absorbed: &[(String, String)],
    ) -> bool {
        *self == Self::Unsaid && foreign_id(area, bytes, id, absorbed).is_some()
    }
}

/// [`Carried`] for `session` in this host's store.
fn carried_before_replace(backend: &Backend, session: &str) -> Carried {
    if absorbed_pairs(backend, session).is_empty() {
        return Carried::Nothing;
    }
    let path = backend
        .session_dir(session)
        .join(crate::session::state_file_name(session));
    std::fs::read(path)
        .ok()
        .and_then(|log| crate::engine::persistence::parse_state_log(&log).ok())
        .map_or(Carried::Nothing, |(_, events)| Carried::of(&events))
}

/// The id of the session `bytes` is an intact record of, unless that is
/// `id`, the session that holds it, or one it took over, whatever name the
/// record was made under. A copied record names its recorder, whose id its
/// place already says.
pub(crate) fn foreign_id(
    area: &store::Area,
    bytes: &[u8],
    id: &str,
    absorbed: &[(String, String)],
) -> Option<String> {
    if matches!(area, store::Area::Copies(_)) {
        return None;
    }
    let from = DecisionBody::parse(bytes).ok()?.session;
    let known = from.id == id || absorbed.iter().any(|(_, i)| *i == from.id);
    (!known).then_some(from.id)
}

/// Take out of `listing`, of `session` in this host's store, the intact
/// records a read leaves out ([`Carried::leaves_out`]). A damaged one stays.
pub(crate) fn leave_out(backend: &Backend, session: &str, listing: &mut store::Listing) {
    let absorbed = absorbed_pairs(backend, session);
    if absorbed.is_empty() {
        return;
    }
    let carried = imported_from_id(backend, session)
        .map_or_else(|| carried_before_replace(backend, session), Carried::From);
    let Some(id) = local_session_id(backend, session) else {
        return;
    };
    listing.found.retain(|f| match &f.bytes {
        Some(Ok(bytes)) => !carried.leaves_out(&f.area, bytes, &id, &absorbed),
        _ => true,
    });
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

/// The sessions [`local_aimed_holders`] names, each with whether its
/// directory for `target` can be opened, and those where koto isn't let look
/// for one.
pub(crate) fn local_aimed_dirs(base: &std::path::Path, target: &str) -> Vec<(String, bool)> {
    use std::io::ErrorKind;
    if !koto_session_reader::decisions::entry::is_target_id(target) {
        return Vec::new();
    }
    let mut out: Vec<(String, bool)> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let at = e.path().join("ctx").join(super::AIMED_AREA).join(target);
            let opened = match std::fs::read_dir(at) {
                Ok(_) => true,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    return None;
                }
                Err(_) => false,
            };
            Some((e.file_name().to_string_lossy().into_owned(), opened))
        })
        .collect();
    out.sort();
    out
}

/// The sessions in the local store at `base` that hold the session id
/// `target`, as their own or one they took over, and have a copies area,
/// sorted.
pub(crate) fn local_copy_holders(
    backend: &Backend,
    base: &std::path::Path,
    target: &str,
) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            std::fs::symlink_metadata(e.path().join("ctx").join(super::COPIES_AREA)).is_ok()
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            local_session_id(backend, name).as_deref() == Some(target)
                || absorbed_pairs(backend, name)
                    .iter()
                    .any(|(_, id)| id == target)
        })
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

#[cfg(test)]
mod tests {
    use super::{holder_now, local_session_id, name_before_moves, Backend};

    /// A record's session name that isn't one names no session, so the file
    /// it would lead to outside the store isn't read.
    #[test]
    fn a_recorded_name_that_isnt_a_sessions_has_no_session_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        std::fs::create_dir_all(&base).unwrap();
        let log = "{\"schema_version\":1,\"workflow\":\"w\",\"template_hash\":\"h\",\"created_at\":\"2026-01-01T00:00:00Z\",\"session_id\":\"id-w\"}\n";
        std::fs::write(tmp.path().join("koto-...state.jsonl"), log).unwrap();
        std::fs::create_dir_all(base.join("w")).unwrap();
        std::fs::write(base.join("w/koto-w.state.jsonl"), log).unwrap();
        let backend = Backend::Local(crate::session::local::LocalBackend::with_base_dir(base));
        assert_eq!(local_session_id(&backend, "w").as_deref(), Some("id-w"));
        assert_eq!(local_session_id(&backend, ".."), None);
        assert_eq!(holder_now(&backend, "..", "id-w"), "..");
    }

    /// A session that took an id over holds it, unless one still has the id
    /// as its own. Only a name a rename gives is looked at.
    #[test]
    fn the_holder_of_a_replaced_id_is_the_session_that_took_it_over() {
        let tmp = tempfile::TempDir::new().unwrap();
        let put = |name: &str, id: &str, absorbed: serde_json::Value| {
            let log = serde_json::json!({
                "schema_version": 1, "workflow": name, "template_hash": "h",
                "created_at": "2026-01-01T00:00:00Z", "session_id": id, "absorbed": absorbed,
            });
            std::fs::create_dir_all(tmp.path().join(name)).unwrap();
            let file = tmp.path().join(format!("{name}/koto-{name}.state.jsonl"));
            std::fs::write(file, format!("{log}\n")).unwrap();
        };
        let took = |name: &str| {
            serde_json::json!([{
                "name": name, "session_id": "old", "kind": "replaced",
            }])
        };
        let backend = Backend::Local(crate::session::local::LocalBackend::with_base_dir(
            tmp.path().into(),
        ));
        put("w", "new", serde_json::json!([]));
        put("other", "o", took("w"));
        assert_eq!(holder_now(&backend, "w", "old"), "w");
        put("w_r1", "next", took("w_r1"));
        assert_eq!(holder_now(&backend, "w", "old"), "w_r1");
        put("w_r2", "old", serde_json::json!([]));
        assert_eq!(holder_now(&backend, "w", "old"), "w_r2");
    }

    #[test]
    fn a_name_loses_only_the_parts_a_rename_adds() {
        for (name, plain) in [
            ("cp", "cp"),
            ("cp_r1", "cp"),
            ("cp_r1_r12", "cp"),
            ("cp_r1.w", "cp.w"),
            ("cp~2.w", "cp.w"),
            ("cp_r1~2", "cp"),
            ("cp_r", "cp_r"),
            ("cp_r1x", "cp_r1x"),
            ("cp_review", "cp_review"),
            ("_r1", ""),
        ] {
            assert_eq!(name_before_moves(name), plain, "{name}");
        }
    }
}
