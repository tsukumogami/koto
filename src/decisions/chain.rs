//! The chain a decision records (PRD R12, R13).
//!
//! The chain is the ordered sessions above a deciding session: first those
//! reached by following dispatched-by links upward from it, then its anchor
//! (reached by its held-by link) and those reached upward from the anchor,
//! skipping any session already listed. Each entry carries how koto wrote
//! the link that reached it. A session a link names that isn't in the store
//! marks the chain `incomplete`; it is never guessed past.
//!
//! The walk reads link files straight from each session's directory, with
//! no lock, no pull and no write, so it changes no session it passes
//! (R16). It reads no workspace-manager file (R13).
//!
//! [`read`] is the same walk with a forward step (R45): from each chain
//! session it follows the supersede marker ([`super::marker`]) to the
//! successor, confirms the successor's session id from its header, and
//! keeps going while each hop holds. `koto decisions chain` prints it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use serde::Serialize;

use super::marker::{self, Successor, SupersedeMarker};
use crate::engine::types::SupersedeActor;
use crate::session::links::{
    LinkBody, LinkKind, LINKS_PREFIX, MAX_LINK_BODY_BYTES, MAX_SUPERSEDE_HOPS,
};
use crate::session::SessionBackend;
pub use koto_session_reader::decisions::questions::Takeovers;

/// The most sessions a walk lists before it stops and marks the chain
/// incomplete, so a hostile link chain can't run a command past its limit.
pub const MAX_CHAIN: usize = 64;

/// How a link was written, as R12 names it.
pub const VIA_HELD_BY: &str = "held-by";
pub const VIA_IMPORT: &str = "import";
/// A dispatched-by link written before koto recorded how.
pub const VIA_UNKNOWN: &str = "unknown";

pub use koto_session_reader::decisions::chain::{
    ChainLink, ChainSnapshot, PathStep, VIA_SUPERSEDE,
};

/// The peers of `session`'s `kind` links, sorted by name, with their bodies
/// when readable. `Err` when the links directory can't be listed, or isn't
/// a directory. A link file that is a symlink or not a regular file is
/// skipped as no link.
fn peers(
    store: &dyn SessionBackend,
    session: &str,
    kind: LinkKind,
) -> Result<Vec<(String, Option<LinkBody>)>, ()> {
    let dir = store
        .session_dir(session)
        .join("ctx")
        .join(LINKS_PREFIX.trim_end_matches('/'))
        .join(kind.as_str());
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(()),
        Ok(meta) if !meta.is_dir() => return Err(()),
        Ok(_) => {}
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".lock") {
            continue;
        }
        if crate::discover::validate_workflow_name(&name).is_err() {
            continue;
        }
        let path = entry.path();
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let body = read_small(&path).and_then(|b| serde_json::from_slice::<LinkBody>(&b).ok());
        out.push((name, body));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn read_small(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_LINK_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_LINK_BODY_BYTES).then_some(bytes)
}

/// Whether `name` is a session in the local store, and whether the store
/// could be read to tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// The session's state file is there.
    Present,
    /// The store was read and holds no state file for the session, or the
    /// name isn't a session name.
    Absent,
    /// The store couldn't be read: looking for the state file failed with
    /// an error other than not-found.
    Unreadable,
}

/// Whether `name` is a session in the local store, telling a store that
/// holds no such session from one that couldn't be read. Read without a
/// lock or a pull.
pub fn session_presence(store: &dyn SessionBackend, name: &str) -> Presence {
    if crate::discover::validate_workflow_name(name).is_err() {
        return Presence::Absent;
    }
    let path = store
        .session_dir(name)
        .join(crate::session::state_file_name(name));
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => Presence::Present,
        Ok(_) => Presence::Absent,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Presence::Absent
        }
        Err(_) => Presence::Unreadable,
    }
}

/// Whether `name` is a session in the local store: its state file is
/// there. A store that couldn't be read counts as not holding it. Read
/// without a lock or a pull.
pub fn session_present(store: &dyn SessionBackend, name: &str) -> bool {
    session_presence(store, name) == Presence::Present
}

/// How a dispatched-by link was written: its recorded `via`, `import` for
/// a body an import rewrote, else [`VIA_UNKNOWN`].
fn dispatched_via(body: Option<&LinkBody>) -> String {
    const KNOWN: [&str; 4] = ["leg", "init", "link", "anchor"];
    match body {
        Some(b) if b.via.as_deref().is_some_and(|v| KNOWN.contains(&v)) => {
            b.via.clone().unwrap_or_default()
        }
        Some(b) if b.was.is_some() => VIA_IMPORT.to_string(),
        _ => VIA_UNKNOWN.to_string(),
    }
}

/// The session `session`'s nearest dispatched-by link names, if any.
pub fn dispatcher(store: &dyn SessionBackend, session: &str) -> Option<String> {
    peers(store, session, LinkKind::DispatchedBy)
        .ok()
        .and_then(|p| p.into_iter().next().map(|(name, _)| name))
}

struct Walk<'a> {
    store: &'a dyn SessionBackend,
    seen: BTreeSet<String>,
    snapshot: ChainSnapshot,
    /// For each listed session, the session whose link reached it.
    reached_from: BTreeMap<String, String>,
}

impl Walk<'_> {
    fn full(&self) -> bool {
        self.snapshot.links.len() >= MAX_CHAIN
    }

    /// List `peer`, reached by a link written `via`, unless it is already
    /// listed or missing. Returns whether it was listed.
    fn visit(&mut self, from: &str, peer: &str, via: String) -> bool {
        if self.seen.contains(peer) {
            return false;
        }
        if self.full() {
            self.snapshot.incomplete = true;
            return false;
        }
        if !session_present(self.store, peer) {
            self.snapshot.incomplete = true;
            return false;
        }
        self.seen.insert(peer.to_string());
        self.reached_from.insert(peer.to_string(), from.to_string());
        self.snapshot.links.push(ChainLink {
            session: peer.to_string(),
            via,
        });
        true
    }

    /// Follow dispatched-by links upward from `start`, breadth first, each
    /// session's links in name order.
    fn up(&mut self, start: &str) {
        let mut queue = VecDeque::from([start.to_string()]);
        while let Some(current) = queue.pop_front() {
            let Ok(found) = peers(self.store, &current, LinkKind::DispatchedBy) else {
                self.snapshot.incomplete = true;
                continue;
            };
            for (peer, body) in found {
                if self.visit(&current, &peer, dispatched_via(body.as_ref())) {
                    queue.push_back(peer);
                }
            }
        }
    }
}

/// The chain above `session`, as it stands now.
pub fn snapshot(store: &dyn SessionBackend, session: &str) -> ChainSnapshot {
    walk(store, session).snapshot
}

/// The steps the chain walk from `from` takes to reach `to`, as the links
/// stand now, or `None` when the walk doesn't reach it.
pub fn path(store: &dyn SessionBackend, from: &str, to: &str) -> Option<Vec<PathStep>> {
    let walk = walk(store, from);
    let via_of = |s: &str| {
        walk.snapshot
            .links
            .iter()
            .find(|l| l.session == s)
            .map(|l| l.via.clone())
    };
    let mut steps = Vec::new();
    let mut current = to.to_string();
    while current != from {
        let parent = walk.reached_from.get(&current)?.clone();
        steps.push(PathStep::link(&parent, &via_of(&current)?, &current));
        current = parent;
        if steps.len() > MAX_CHAIN {
            return None;
        }
    }
    steps.reverse();
    Some(steps)
}

fn walk<'a>(store: &'a dyn SessionBackend, session: &str) -> Walk<'a> {
    let mut walk = Walk {
        store,
        seen: BTreeSet::from([session.to_string()]),
        snapshot: ChainSnapshot::default(),
        reached_from: BTreeMap::new(),
    };
    walk.up(session);
    match peers(store, session, LinkKind::HeldBy) {
        Ok(anchors) => {
            for (anchor, body) in anchors {
                let via = if body.as_ref().is_some_and(|b| b.was.is_some()) {
                    VIA_IMPORT
                } else {
                    VIA_HELD_BY
                };
                if walk.visit(session, &anchor, via.to_string()) {
                    walk.up(&anchor);
                }
            }
        }
        Err(()) => walk.snapshot.incomplete = true,
    }
    walk
}

// ===== The chain read: the walk with each supersede hop followed forward =====

/// One supersede hop followed forward from a session: the successor its
/// marker names, whether koto confirmed it, and the fence's actor and time
/// as the marker records them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hop {
    /// The successor the marker names.
    pub successor: Successor,
    /// Whether the successor is in the store and its header's session id
    /// is the one the marker names.
    pub confirmed: bool,
    /// Who ran the command that fenced the session.
    pub actor: SupersedeActor,
    /// When the fence was appended.
    pub time: String,
}

/// One session on a chain read: how the link that reached it was written,
/// and the supersede hops followed forward from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadLink {
    /// The chain session.
    pub session: String,
    /// How the link that reached it was written.
    pub via: String,
    /// The supersede hops from it, in order; empty when it has no marker.
    pub hops: Vec<Hop>,
    /// Why the forward step stopped at a marker it couldn't read, naming
    /// the session whose marker it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}

/// A session's chain as koto would walk it now (PRD R45): each link and
/// its kind, each supersede hop and whether it was confirmed, the
/// session's own supersede marker, and whether the walk is incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChainRead {
    /// The format version, [`crate::decisions::FORMAT_VERSION`].
    pub v: u32,
    /// The session read.
    pub session: String,
    /// The session's own supersede marker, or `None` (`null`) when it has
    /// none or it can't be read.
    pub marker: Option<SupersedeMarker>,
    /// Why the session's own marker can't be read, when it can't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker_unreadable: Option<String>,
    /// The chain sessions, in the walk's order.
    pub links: Vec<ReadLink>,
    /// Whether the walk, or a forward step, stopped short of what the
    /// links and markers name.
    pub incomplete: bool,
}

/// The session id in `name`'s header, read from the local state file with
/// no lock and no pull: the cloud backend's own header read pulls first,
/// and this read writes nothing.
fn header_session_id(store: &dyn SessionBackend, name: &str) -> Option<String> {
    let path = store
        .session_dir(name)
        .join(crate::session::state_file_name(name));
    crate::engine::persistence::read_header(&path)
        .ok()
        .map(|h| h.session_id)
}

/// The hops followed forward from `start` through supersede markers, why
/// the step stopped at a marker it couldn't read, and whether it stopped
/// short. A missing marker ends the step; an unconfirmed hop is recorded
/// and ends it; a successor already met on this step (or `start` itself),
/// or more than [`MAX_SUPERSEDE_HOPS`] hops, end it and mark it short.
fn forward(store: &dyn SessionBackend, start: &str) -> (Vec<Hop>, Option<String>, bool) {
    let mut hops = Vec::new();
    let mut seen = BTreeSet::from([start.to_string()]);
    let mut at = start.to_string();
    loop {
        let marker = match marker::read(&store.session_dir(&at).join("ctx")) {
            Ok(None) => return (hops, None, false),
            Ok(Some(m)) => m,
            Err(reason) => return (hops, Some(format!("'{at}': {reason}")), true),
        };
        if hops.len() >= MAX_SUPERSEDE_HOPS || seen.contains(&marker.successor.name) {
            return (hops, None, true);
        }
        let name = marker.successor.name.clone();
        let confirmed = session_present(store, &name)
            && header_session_id(store, &name).as_deref() == Some(marker.successor.id.as_str());
        hops.push(Hop {
            successor: marker.successor,
            confirmed,
            actor: marker.actor,
            time: marker.time,
        });
        if !confirmed {
            return (hops, None, false);
        }
        seen.insert(name.clone());
        at = name;
    }
}

/// Read `session`'s chain as koto would walk it now: the walk
/// [`snapshot`] takes, upward from the session and its anchors only, then
/// from each chain session the supersede hops its marker leads to. The
/// successors' own links aren't followed. Writes nothing, and fails
/// closed: a marker that can't be read marks the read incomplete and is
/// never guessed past.
pub fn read(store: &dyn SessionBackend, session: &str) -> ChainRead {
    let walk = walk(store, session);
    let mut incomplete = walk.snapshot.incomplete;
    let (marker, marker_unreadable) = match marker::read(&store.session_dir(session).join("ctx")) {
        Ok(m) => (m, None),
        Err(reason) => {
            incomplete = true;
            (None, Some(reason))
        }
    };
    let links = walk
        .snapshot
        .links
        .into_iter()
        .map(|link| {
            let (hops, unreadable, short) = forward(store, &link.session);
            incomplete |= short;
            ReadLink {
                session: link.session,
                via: link.via,
                hops,
                unreadable,
            }
        })
        .collect();
    ChainRead {
        v: crate::decisions::FORMAT_VERSION,
        session: session.to_string(),
        marker,
        marker_unreadable,
        links,
        incomplete,
    }
}

// ===== Supersede hops for standing and reads (R39, R40) =====

/// How the supersede hops followed forward from one session reach another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Reached with every hop confirmed: one [`PathStep::hop`] per hop, in
    /// order.
    Confirmed(Vec<PathStep>),
    /// Reached only through a hop koto can't confirm (R40): a marker
    /// naming a session id other than the successor's own, a fence with no
    /// marker or with one that can't be read, or more than
    /// [`MAX_SUPERSEDE_HOPS`] hops.
    Unconfirmed,
    /// The forward walk doesn't reach it.
    No,
}

/// Follow supersede hops forward from `from` and say how they reach `to`.
///
/// Each hop is confirmed as [`read`] confirms it: the marker names a
/// successor in the store whose header carries the marker's session id.
/// Where a session has no marker, or one that can't be read, its log's
/// fence still names the successor, so the walk goes on by that name, but
/// nothing past it is confirmed. So does a walk past
/// [`MAX_SUPERSEDE_HOPS`] hops, so a reach beyond the cap is refused as
/// unconfirmed rather than read as off the chain. A fence marked
/// `replaced` names no successor: the run it names replaced the session
/// rather than continuing it, so the walk ends there. A name that isn't a
/// session name, or one already met, ends the walk too. Reads only; no
/// lock, no pull, no write.
pub fn hops_to(store: &dyn SessionBackend, from: &str, to: &str) -> Reach {
    let mut steps = Vec::new();
    let mut confirmed = true;
    let mut seen = BTreeSet::from([from.to_string()]);
    let mut at = from.to_string();
    for n in 0..2 * MAX_SUPERSEDE_HOPS {
        if n >= MAX_SUPERSEDE_HOPS {
            confirmed = false;
        }
        let next = match marker::read(&store.session_dir(&at).join("ctx")) {
            Ok(Some(m)) => {
                let name = m.successor.name.clone();
                let holds = session_present(store, &name)
                    && header_session_id(store, &name).as_deref() == Some(m.successor.id.as_str());
                confirmed &= holds;
                if confirmed {
                    steps.push(PathStep::hop(&at, &m));
                }
                name
            }
            Ok(None) | Err(_) => {
                let Some(fence) = crate::session::links::supersede_fence(store, &at) else {
                    return Reach::No;
                };
                // A fence marked `replaced` closed the session for a fresh
                // run rather than handing its work on, so the run it names
                // is no successor, confirmed or not.
                if fence.replaced {
                    return Reach::No;
                }
                confirmed = false;
                fence.by
            }
        };
        if crate::discover::validate_workflow_name(&next).is_err() || !seen.insert(next.clone()) {
            return Reach::No;
        }
        if next == to {
            return if confirmed {
                Reach::Confirmed(steps)
            } else {
                Reach::Unconfirmed
            };
        }
        at = next;
    }
    Reach::No
}

/// The earlier members of `session`'s run: the predecessors its continues
/// link names, then theirs, each kept only while the supersede hops from it
/// reach `session` with every hop confirmed. Read from the link files and
/// markers on disk, so it takes no lock, makes no network call and writes
/// nothing; a session with no continues link costs one directory stat.
pub fn run_predecessors(store: &dyn SessionBackend, session: &str) -> Vec<String> {
    run_predecessors_placed(store, session)
        .into_iter()
        .map(|(pred, _)| pred)
        .collect()
}

/// [`run_predecessors`], each with the bucket prefix the continues link
/// that names it records: `None` when the link records none (under the
/// local backend it is `null`) or its body can't be read.
pub fn run_predecessors_placed(
    store: &dyn SessionBackend,
    session: &str,
) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut at = session.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let Ok(peers) = peers(store, &at, LinkKind::Continues) else {
            break;
        };
        let Some((pred, body)) = peers.into_iter().next() else {
            break;
        };
        if pred == session || out.iter().any(|(p, _)| *p == pred) {
            break;
        }
        if !matches!(hops_to(store, &pred, session), Reach::Confirmed(_)) {
            break;
        }
        let prefix = body.and_then(|b| b.prefix.value().map(str::to_string));
        out.push((pred.clone(), prefix));
        at = pred;
    }
    out
}

/// The later members of `session`'s run: the successor its supersede
/// marker names, then that one's, each kept only while the hop is
/// confirmed (the successor is present under the id the marker records)
/// and the successor's continues link names the session it took over, so
/// a session lists `session` among its [`run_predecessors`] exactly when
/// this lists it. Reads only; no lock, no pull, no write.
pub fn run_successors(store: &dyn SessionBackend, session: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut at = session.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let Ok(Some(m)) = marker::read(&store.session_dir(&at).join("ctx")) else {
            break;
        };
        let next = m.successor.name.clone();
        if crate::discover::validate_workflow_name(&next).is_err()
            || next == session
            || out.contains(&next)
            || !session_present(store, &next)
            || header_session_id(store, &next).as_deref() != Some(m.successor.id.as_str())
        {
            break;
        }
        let continues = peers(store, &next, LinkKind::Continues)
            .ok()
            .and_then(|p| p.into_iter().next())
            .map(|(pred, _)| pred);
        if continues.as_deref() != Some(at.as_str()) {
            break;
        }
        out.push(next.clone());
        at = next;
    }
    out
}

/// The sessions among `sessions` whose confirmed supersede hops reach
/// `session`: the fenced predecessors it stands in for (R39). Only a
/// session with a readable marker can be one, so a session with none
/// costs one `stat`.
pub fn predecessors(store: &dyn SessionBackend, sessions: &[String], session: &str) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| s.as_str() != session)
        .filter(|s| matches!(marker::read(&store.session_dir(s).join("ctx")), Ok(Some(_))))
        .filter(|s| matches!(hops_to(store, s, session), Reach::Confirmed(_)))
        .cloned()
        .collect()
}

/// The anchors a superseding run took over, each with the newest run that
/// now stands for it (koto#1006).
///
/// A run whose successor was opened by another agent session sits under its
/// own anchor, and so do the workers it dispatched, while the successor sits
/// under a new one that nothing links to the old. An anchor is taken over
/// when its agent session was replaced, which reads as all of:
///
/// - some run it holds was superseded through a confirmed hop
///   ([`run_successors`]) by a run under another anchor, so the session
///   wasn't merely rotated in place;
/// - every run it holds that was superseded names the same newest member
///   of its run, and that run isn't held by the anchor itself;
/// - every other run it holds has ended: it was cancelled, or it stands
///   in a state its template marks terminal (kept by retention, say, after
///   an explore or release run finished), unless the anchor reads closed
///   ([`crate::session::anchor::close_check`]), in which case its agent
///   session is gone whatever it left behind.
///
/// An anchor still holding a live run that wasn't handed over stays its
/// own: that run's questions, and its workers', belong to no successor.
/// Reads only; no lock, no pull, no write.
pub fn taken_over(
    local: &crate::session::local::LocalBackend,
    sessions: &[String],
) -> BTreeMap<String, String> {
    taken_over_chains(local, sessions)
        .0
        .into_iter()
        .map(|(anchor, (newest, _))| (anchor, newest))
        .collect()
}

/// Each anchor's newest run and later members, by [`taken_over`]'s rule,
/// and the anchors once taken over.
type Chains = (
    BTreeMap<String, (String, BTreeSet<String>)>,
    BTreeMap<String, BTreeSet<String>>,
);

/// [`taken_over`], with every later member of the runs each anchor handed
/// over: the anchor's newest run, and the members of the run from the
/// first hop on, newest included. Beside it, every anchor some run of
/// which was handed, through confirmed hops, to a run under another anchor,
/// with that run's later members, whatever the anchor still holds.
fn taken_over_chains(local: &crate::session::local::LocalBackend, sessions: &[String]) -> Chains {
    let held = |s: &str| held_by(local, s);
    // Each anchor's held runs, and each superseded run's later members.
    let mut holds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut handed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in sessions {
        for anchor in held(s) {
            holds.entry(anchor).or_default().push(s.clone());
        }
    }
    for runs in holds.values() {
        for s in runs {
            if !matches!(marker::read(&local.session_dir(s).join("ctx")), Ok(Some(_))) {
                continue;
            }
            let successors = run_successors(local, s);
            if !successors.is_empty() {
                handed.insert(s.clone(), successors);
            }
        }
    }
    // Whether a run that wasn't handed over has ended: cancelled, or
    // standing in a state its template marks terminal, by the rules
    // retention reads (`crate::session::inventory`). A run whose log or
    // template can't be read counts as live, as retention keeps it.
    let mut templates = crate::session::inventory::TemplateCache::new();
    let mut ended = |s: &str| {
        use crate::session::inventory::{inspect, SessionStatus};
        matches!(
            inspect(local.base_dir(), s, &mut templates).status,
            SessionStatus::Terminal | SessionStatus::Cancelled | SessionStatus::Replaced
        )
    };
    let mut once: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (anchor, runs) in &holds {
        for successors in runs.iter().filter_map(|s| handed.get(s)) {
            if successors
                .first()
                .is_some_and(|d| !held(d).contains(anchor))
            {
                once.entry(anchor.clone())
                    .or_default()
                    .extend(successors.iter().cloned());
            }
        }
    }
    let mut out = BTreeMap::new();
    for (anchor, runs) in &holds {
        let mut newest: BTreeSet<&str> = BTreeSet::new();
        let mut left = false;
        for successors in runs.iter().filter_map(|s| handed.get(s)) {
            if let Some(n) = successors.last() {
                newest.insert(n.as_str());
            }
            if successors
                .first()
                .is_some_and(|d| !held(d).contains(anchor))
            {
                left = true;
            }
        }
        let [only] = newest.into_iter().collect::<Vec<_>>()[..] else {
            continue;
        };
        if !left || runs.iter().any(|r| r == only) {
            continue;
        }
        // Only now is any log read: every run not handed over must have
        // ended, unless the anchor reads closed.
        let live = runs
            .iter()
            .filter(|s| !handed.contains_key(*s))
            .any(|s| !ended(s));
        if live && !crate::session::anchor::close_check(local, anchor).is_closed() {
            continue;
        }
        let members: BTreeSet<String> = runs
            .iter()
            .filter_map(|s| handed.get(s))
            .flatten()
            .cloned()
            .collect();
        out.insert(anchor.clone(), (only.to_string(), members));
    }
    (out, once)
}

/// [`taken_over`] and the names standing for each anchor taken over, now
/// and ever ([`Takeovers`]), from one listing of the store (koto#1007). A
/// read that already lists the store for [`lane`] hands the takeovers to
/// its [`crate::decisions::questions::Runs`], so judging an answer, pass-up
/// or carry for a taken-over anchor lists it no more.
///
/// The names standing for an anchor are every later member of a run it
/// handed over, from the first hop to the newest, and the anchor holding
/// each, which is the writer koto stamps on an entry that run records. A
/// member a later hand-over superseded keeps standing for the anchor, so an
/// answer or carry it recorded still counts after the lane moves on. That
/// grants a superseded run nothing new, since koto refuses its writes. It
/// does grant the anchors in the set something, as an anchor isn't fenced:
/// after a second hand-over the middle anchor can still record an answer
/// that counts for the first anchor's question. And since koto names a
/// held run's anchor as the writer of its carry, a carry by any run under
/// one of these anchors counts, one outside the succession included; such
/// a run's answer or pass-up is still refused. The old anchor still
/// answers for itself, as for any question waiting on it.
/// `now` uses [`taken_over`]'s rule, the read's own, so the read and the
/// writers agree on it. Reads only.
pub fn takeovers(
    local: &crate::session::local::LocalBackend,
    sessions: &[String],
) -> (BTreeMap<String, String>, Takeovers) {
    let (chains, once) = taken_over_chains(local, sessions);
    let with_holders = |members: BTreeSet<String>| {
        let mut names = BTreeSet::new();
        for m in members {
            names.extend(held_by(local, &m));
            names.insert(m);
        }
        names
    };
    let mut taken = BTreeMap::new();
    let mut now = BTreeMap::new();
    for (anchor, (newest, members)) in chains {
        taken.insert(anchor.clone(), newest);
        now.insert(anchor, with_holders(members));
    }
    let once = once
        .into_iter()
        .map(|(anchor, members)| (anchor, with_holders(members)))
        .collect();
    (taken, Takeovers { now, once })
}

/// The anchors holding `session`.
pub(crate) fn held_by(
    local: &crate::session::local::LocalBackend,
    session: &str,
) -> BTreeSet<String> {
    peers(local, session, LinkKind::HeldBy)
        .map(|p| p.into_iter().map(|(name, _)| name).collect())
        .unwrap_or_default()
}

/// What a read at `position` covers in this host's store: the names it
/// stands for (`at`) and the sessions below them (`below`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Lane {
    /// `position`, the earlier members of the run of `position` or of any
    /// session below it, and every anchor such a run took over
    /// ([`taken_over`]), unless the read already reaches it from above.
    pub at: BTreeSet<String>,
    /// Every session below one of `at` ([`crate::session::origin::below`]).
    pub below: BTreeSet<String>,
}

/// The lane a read at `position` covers (koto#1006).
///
/// A superseding run takes over what its predecessor held: the predecessor
/// itself, through its continues link, and the anchor the predecessor sat
/// under when that anchor was replaced along with it (`taken`, from
/// [`taken_over`]), with everything the anchor holds or dispatched. Both
/// join `at`, so a question the predecessor raised reads as raised at the
/// position, one addressed to the predecessor's run or anchor as addressed
/// to it, and the workers under the old anchor as below it. A predecessor
/// or anchor the read already reaches from above (a read at the top of the
/// tree, which holds both lanes) stays where it is, and so does an anchor
/// above `position`, so a read never climbs out of its own subtree.
///
/// `sessions` is the store's session list. Reads only.
pub fn lane(
    local: &crate::session::local::LocalBackend,
    sessions: &[String],
    taken: &BTreeMap<String, String>,
    position: &str,
) -> Lane {
    let children = crate::session::origin::Children::read(local, sessions);
    lane_in(local, &children, taken, position)
}

/// [`lane`] over `children`, the store's parent links already read, so a
/// caller working out several positions' lanes reads them once.
pub fn lane_in(
    local: &crate::session::local::LocalBackend,
    children: &crate::session::origin::Children,
    taken: &BTreeMap<String, String>,
    position: &str,
) -> Lane {
    use crate::session::origin;
    // The anchors and sessions above the position: never taken into it.
    let mut above: BTreeSet<String> = BTreeSet::new();
    let mut queue = vec![position.to_string()];
    while let Some(at) = queue.pop() {
        if above.len() >= MAX_CHAIN {
            break;
        }
        for up in origin::above(local, &at) {
            if up != position && above.insert(up.clone()) {
                queue.push(up);
            }
        }
    }
    let mut at: BTreeSet<String> = BTreeSet::new();
    at.insert(position.to_string());
    let mut below = children.below(&at);
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let covered = |n: &str| at.contains(n) || below.contains(n) || above.contains(n);
        let mut added: Vec<String> = Vec::new();
        for s in at.iter().chain(below.iter()) {
            for p in run_predecessors(local, s) {
                if !covered(&p) && !added.contains(&p) {
                    added.push(p);
                }
            }
        }
        for (anchor, newest) in taken {
            let reached = at.contains(newest) || below.contains(newest);
            if reached && !covered(anchor) && !added.contains(anchor) {
                added.push(anchor.clone());
            }
        }
        if added.is_empty() {
            break;
        }
        at.extend(added);
        below = children.below(&at);
    }
    Lane { at, below }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::persistence::SupersedeFence;
    use crate::engine::types::StateFileHeader;
    use crate::session::local::LocalBackend;

    fn backend() -> (tempfile::TempDir, LocalBackend) {
        let tmp = tempfile::TempDir::new().unwrap();
        let b = LocalBackend::with_base_dir(tmp.path().join("sessions"));
        (tmp, b)
    }

    /// Session `name`, its header recording `id-<name>`.
    fn make_session(b: &LocalBackend, name: &str) {
        let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": name,
            "template_hash": "abc",
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        header.session_id = format!("id-{name}");
        b.create(name).unwrap();
        let path = b
            .session_dir(name)
            .join(crate::session::state_file_name(name));
        crate::engine::persistence::append_header(&path, &header).unwrap();
    }

    /// Fence `session` for `by`, with no marker beside it: `replaced` as a
    /// replace writes it, else as a supersede stopped before its marker.
    fn fence(b: &LocalBackend, session: &str, by: &str, replaced: bool) {
        let path = b
            .session_dir(session)
            .join(crate::session::state_file_name(session));
        let fence = SupersedeFence {
            by: by.to_string(),
            by_session_id: format!("id-{by}"),
            actor: SupersedeActor::default(),
            at: "2026-01-01T00:00:00Z".to_string(),
            replaced,
            place: None,
            root: None,
            attempt: None,
            package: None,
        };
        crate::engine::persistence::append_supersede_fence(
            &path,
            &fence,
            "2026-01-01T00:00:00Z",
            crate::engine::persistence::FENCE_LOCK_WAIT,
        )
        .unwrap();
    }

    #[test]
    fn the_decision_chain_stops_at_a_replaced_fence() {
        // A plain fence with no marker reaches its successor, unconfirmed.
        let (_tmp, b) = backend();
        for name in ["a", "b"] {
            make_session(&b, name);
        }
        fence(&b, "a", "b", false);
        assert_eq!(hops_to(&b, "a", "b"), Reach::Unconfirmed);

        // A replaced fence reaches nothing: the run it names isn't a
        // successor, so a decision it makes isn't read as one's.
        let (_tmp, b) = backend();
        for name in ["a", "b"] {
            make_session(&b, name);
        }
        fence(&b, "a", "b", true);
        assert_eq!(hops_to(&b, "a", "b"), Reach::No);

        // Nor does a walk through one further on.
        let (_tmp, b) = backend();
        for name in ["a", "b", "c"] {
            make_session(&b, name);
        }
        fence(&b, "a", "b", false);
        fence(&b, "b", "c", true);
        assert_eq!(hops_to(&b, "a", "b"), Reach::Unconfirmed);
        assert_eq!(hops_to(&b, "a", "c"), Reach::No);
        assert_eq!(hops_to(&b, "b", "c"), Reach::No);
    }
}
