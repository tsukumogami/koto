//! Where a raise or a pass-up goes on the fleet tree.
//!
//! A session's place in the tree is its anchor: an anchor is its own
//! place, and a workflow held by an anchor sits at that anchor's place.
//! Above each place is the dispatcher its record names
//! ([`crate::session::fleet::current`]). A workflow no anchor holds keeps
//! the dispatched-by link `koto init --dispatched-by` wrote, as before.
//!
//! With no named recipient a question goes to the place's live owner
//! ([`live_owner`]): its dispatcher, or, past a dispatcher that has ended,
//! the session that continues it, else the next dispatcher up. A named
//! recipient is accepted when it shares the raiser's root ([`same_tree`]).
//!
//! A workflow that `koto init --supersede` fenced is still running, so it
//! doesn't read as ended. But once its `koto/superseded-by` marker names a
//! successor that exists (it is among the sessions continuing it, with the
//! session id the marker names), the run has been handed over, and the climb
//! treats it as ended, so copies and questions go to the successor
//! ([`handed_over`]). A marker naming a successor that doesn't exist (a crash
//! between the fence and the create) leaves the run where it was.
//!
//! The session responsible for a child's decisions ([`responsible_for`])
//! is found by the same climb. Where the climb stops at a session that is
//! gone, it goes on along the owner chain the child keeps in its own store
//! ([`TreeReads::owner_chain`]), nearest first, and gives the first
//! reachable session ([`Responsible::Reached`]) or the names of every
//! session it passed ([`Responsible::Unreached`]). A read that fails is an
//! error, never an unreached result.
//!
//! Every read names a session: the raiser's chain upward, the recipient's
//! chain upward, the successors of an ended dispatcher on the way, the
//! sessions a child's owner chain names, and the sessions dispatched by the
//! raiser's own ancestors when a recipient has to be found on another
//! machine.
//! Nothing lists the bucket outside them. A
//! session in this host's store is read here; any other is read from the
//! bucket under the prefix the record above it names, its current
//! dispatcher read from the fetched state file with the same reader.
//!
//! Nothing here writes.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::decisions::marker::{self, Successor, SupersedeMarker, MAX_MARKER_BYTES};
use crate::decisions::owner_chain::{self, Holder};
use crate::engine::types::{Event, EventPayload, SessionKind};
use crate::session::continues_bucket::{self, CONTINUED_BY};
use crate::session::fleet::{self, FleetBucket};
use crate::session::links::{self, LinkKind};
use crate::session::local::LocalBackend;
use crate::session::{state_file_name, Backend, SessionBackend};

/// The most places a climb reads above its start; a longer chain stops
/// there.
pub const MAX_CLIMB: usize = 32;

/// The most successors followed past one ended dispatcher.
pub const MAX_SUCCESSORS: usize = 64;

/// The longest one request to the bucket is waited for.
pub const REQUEST_WAIT: Duration = Duration::from_secs(3);

/// The largest state file read to climb past a session.
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

/// A session in the tree: its workspace prefix, empty under the local
/// backend, and its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place {
    pub prefix: String,
    pub name: String,
}

impl Place {
    pub fn new(prefix: impl Into<String>, name: impl Into<String>) -> Self {
        Place {
            prefix: prefix.into(),
            name: name.into(),
        }
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// What routing reads of one session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Seen {
    pub kind: SessionKind,
    /// An anchor's current dispatcher record.
    pub record: Option<Place>,
    /// A workflow's own dispatched-by links.
    pub dispatched_by: Vec<Place>,
    /// The anchors a workflow's held-by links name.
    pub held_by: Vec<Place>,
    /// An anchor that closed, or a workflow that was cancelled.
    pub ended: bool,
    /// The session id its state file's header carries; empty when a test's
    /// reads give none.
    pub session_id: String,
    /// The successor a workflow's supersede marker names, when it has one.
    /// Whether that successor exists is decided by the climb
    /// ([`handed_over`]), not here, so reading one session never lists its
    /// successors.
    pub handed_to: Option<Successor>,
}

impl Seen {
    /// Every session directly above this one.
    pub fn parents(&self) -> Vec<Place> {
        let mut out: Vec<Place> = self.record.iter().cloned().collect();
        for p in self.held_by.iter().chain(&self.dispatched_by) {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }
}

/// The reads routing makes. [`StoreReads`] reads this host's store and the
/// bucket; a test can give reads of its own.
pub trait TreeReads {
    /// What `place` is, or `None` when no such session is there.
    fn read(&self, place: &Place) -> Result<Option<Seen>, String>;
    /// The sessions recorded as continuing `place` or a workflow it holds.
    fn successors(&self, place: &Place) -> Result<Vec<Place>, String>;
    /// Where the session `name` is: this host's store first, then the
    /// bucket under the prefixes of `near`, then the sessions each place
    /// of `near` dispatched. `near` is the raiser's chain, nearest first.
    fn locate(&self, name: &str, near: &[Place]) -> Result<Option<Place>, String>;
    /// The sessions `place` superseded (`koto init --continues
    /// --supersede`), nearest first, through every confirmed hop: the
    /// places it stands in for on the tree. None by default.
    fn superseded(&self, place: &Place) -> Result<Vec<Place>, String> {
        let _ = place;
        Ok(Vec::new())
    }
    /// The owner chain recorded in `child`'s own store, nearest first:
    /// empty when it has none. `Err` when a record is there but can't be
    /// read. None by default.
    fn owner_chain(&self, child: &Place) -> Result<Vec<Holder>, String> {
        let _ = child;
        Ok(Vec::new())
    }
    /// The place an owner-chain entry names, its segments already checked.
    /// By default the entry's own prefix and name.
    fn chain_place(&self, entry: &Holder) -> Place {
        Place::new(entry.prefix.clone(), entry.name.clone())
    }
}

/// The session responsible for a child's decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Responsible {
    /// The nearest reachable session.
    Reached(Place),
    /// No session up the chain is reachable; `climbed` names the sessions
    /// passed on the way, nearest first.
    Unreached { climbed: Vec<String> },
}

/// Why routing refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// No live session owns the place; `climbed` names the ended
    /// sessions passed on the way, nearest first.
    NoLiveOwner { climbed: Vec<String> },
    /// The named recipient is in another tree.
    OutsideTree,
    /// No session the recipient names was found.
    Unknown,
    /// A read failed; nothing was decided.
    Unreadable(String),
}

/// The place a session's raise is judged from: an anchor itself, the
/// anchor holding a workflow, or a workflow no anchor holds.
pub fn position_of<R: TreeReads>(reads: &R, session: &Place) -> Result<(Place, Seen), RouteError> {
    let seen = reads
        .read(session)
        .map_err(RouteError::Unreadable)?
        .ok_or(RouteError::Unknown)?;
    if seen.kind == SessionKind::Anchor {
        return Ok((session.clone(), seen));
    }
    for anchor in &seen.held_by {
        if let Some(a) = reads.read(anchor).map_err(RouteError::Unreadable)? {
            if a.kind == SessionKind::Anchor {
                return Ok((anchor.clone(), a));
            }
        }
    }
    Ok((session.clone(), seen))
}

/// The session directly above a position for routing: an anchor's
/// dispatcher record, or a workflow's first dispatched-by link.
fn owner_above(seen: &Seen) -> Option<Place> {
    match seen.kind {
        SessionKind::Anchor => seen.record.clone(),
        _ => seen.dispatched_by.first().cloned(),
    }
}

/// The live session that owns `position` (as [`position_of`] gives it):
/// its dispatcher when that is live; past one that ended or was handed over
/// to an existing successor ([`handed_over`]), the live session continuing
/// it (a workflow's successor stands for the anchor holding it); else the
/// next dispatcher up. [`RouteError::NoLiveOwner`] names the ended sessions
/// climbed through when none is live.
pub fn live_owner<R: TreeReads>(
    reads: &R,
    position: &Place,
    seen: &Seen,
) -> Result<Place, RouteError> {
    let mut visited: BTreeSet<Place> = BTreeSet::from([position.clone()]);
    let mut climbed: Vec<String> = Vec::new();
    let on_failure = OnSuccessorReadFailure::PassOver;
    match climb(
        reads,
        owner_above(seen),
        &mut visited,
        &mut climbed,
        on_failure,
    )? {
        Some(live) => Ok(live),
        None => Err(RouteError::NoLiveOwner { climbed }),
    }
}

/// What a climb does with a successor whose read fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnSuccessorReadFailure {
    /// Skip it and try the next successor, as [`live_owner`] does.
    PassOver,
    /// Return the failure, as [`responsible_for`] does.
    Fail,
}

/// Climb from `start`: the first live session, or, past one that ended or
/// was handed over ([`handed_over`]), the live session continuing it, else
/// the next dispatcher up. `None`
/// at a session that is gone, at a place already in `visited`, once
/// `climbed` holds [`MAX_CLIMB`] names, or at the top of the records.
/// Each ended or gone session passed is added to `climbed`. `on_failure`
/// says what a successor whose read fails does to the climb.
fn climb<R: TreeReads>(
    reads: &R,
    start: Option<Place>,
    visited: &mut BTreeSet<Place>,
    climbed: &mut Vec<String>,
    on_failure: OnSuccessorReadFailure,
) -> Result<Option<Place>, RouteError> {
    let mut next = start;
    while let Some(at) = next.take() {
        if climbed.len() >= MAX_CLIMB || !visited.insert(at.clone()) {
            break;
        }
        let Some(here) = reads.read(&at).map_err(RouteError::Unreadable)? else {
            climbed.push(at.name.clone());
            break;
        };
        if !here.ended && !handed_over(reads, &at, &here)? {
            return Ok(Some(at));
        }
        climbed.push(at.name.clone());
        if let Some(live) = live_successor(reads, &at, visited, climbed, on_failure)? {
            return Ok(Some(live));
        }
        next = owner_above(&here);
    }
    Ok(None)
}

/// The session responsible for `child`'s decisions: the nearest reachable
/// session up its chain. It climbs from `child`'s position as
/// [`live_owner`] does; where that climb stops, it climbs from each entry
/// of the child's recorded owner chain in turn ([`TreeReads::owner_chain`]),
/// skipping an entry whose prefix or name fails [`fleet::is_workspace_prefix`]
/// or [`fleet::is_session_name`], and one already passed. [`MAX_CLIMB`] and
/// [`MAX_SUCCESSORS`] bound the whole walk. A child that isn't there goes
/// straight to its owner chain. Reads only; `Err` when a read failed.
pub fn responsible_for<R: TreeReads>(reads: &R, child: &Place) -> Result<Responsible, String> {
    match position_of(reads, child) {
        Ok((position, seen)) => responsible_from(reads, child, &position, &seen),
        Err(RouteError::Unknown) => {
            follow_chain(reads, child, &mut BTreeSet::new(), &mut Vec::new())
        }
        Err(e) => Err(read_error(e)),
    }
}

/// [`responsible_for`] from `child`'s position and what was read of it,
/// so neither is read again. `position` and `seen` must be exactly what
/// [`position_of`] returned for `child`; anything else climbs from the
/// wrong place.
pub fn responsible_from<R: TreeReads>(
    reads: &R,
    child: &Place,
    position: &Place,
    seen: &Seen,
) -> Result<Responsible, String> {
    let mut visited: BTreeSet<Place> = BTreeSet::from([position.clone()]);
    let mut climbed: Vec<String> = Vec::new();
    let start = owner_above(seen);
    if let Some(live) = climb(
        reads,
        start,
        &mut visited,
        &mut climbed,
        OnSuccessorReadFailure::Fail,
    )
    .map_err(read_error)?
    {
        return Ok(Responsible::Reached(live));
    }
    follow_chain(reads, child, &mut visited, &mut climbed)
}

/// Climb from each valid, unvisited entry of `child`'s owner chain in
/// turn: the first session reached, else [`Responsible::Unreached`].
fn follow_chain<R: TreeReads>(
    reads: &R,
    child: &Place,
    visited: &mut BTreeSet<Place>,
    climbed: &mut Vec<String>,
) -> Result<Responsible, String> {
    visited.insert(child.clone());
    for entry in reads.owner_chain(child)? {
        if !fleet::is_workspace_prefix(&entry.prefix) || !fleet::is_session_name(&entry.name) {
            continue;
        }
        let start = reads.chain_place(&entry);
        let on_failure = OnSuccessorReadFailure::Fail;
        if let Some(live) =
            climb(reads, Some(start), visited, climbed, on_failure).map_err(read_error)?
        {
            return Ok(Responsible::Reached(live));
        }
    }
    Ok(Responsible::Unreached {
        climbed: std::mem::take(climbed),
    })
}

/// A routing error as the resolver reports it. The climb only ever
/// returns [`RouteError::Unreadable`]; any other variant is a routing
/// fault, not a failed read, and its message says so.
fn read_error(e: RouteError) -> String {
    match e {
        RouteError::Unreadable(m) => m,
        other => format!("the responsible session couldn't be resolved: unexpected {other:?}"),
    }
}

/// The first live session continuing `ended`, following successors that
/// ended, or were handed over, in turn; a workflow stands for the anchor
/// holding it. A
/// successor that isn't there is passed over; one whose read fails is
/// passed over or returned as `on_failure` says.
fn live_successor<R: TreeReads>(
    reads: &R,
    ended: &Place,
    visited: &mut BTreeSet<Place>,
    climbed: &mut Vec<String>,
    on_failure: OnSuccessorReadFailure,
) -> Result<Option<Place>, RouteError> {
    let mut queue = vec![ended.clone()];
    let mut followed = 0;
    while let Some(at) = queue.pop() {
        for s in reads.successors(&at).map_err(RouteError::Unreadable)? {
            followed += 1;
            if followed > MAX_SUCCESSORS {
                return Ok(None);
            }
            let (place, seen) = match position_of(reads, &s) {
                Ok(found) => found,
                // A successor that isn't there is skipped in both modes:
                // nothing failed, there is just no session to follow.
                Err(RouteError::Unknown) => continue,
                Err(e) if on_failure == OnSuccessorReadFailure::Fail => return Err(e),
                Err(_) => continue,
            };
            if !visited.insert(place.clone()) {
                continue;
            }
            // A successor no anchor holds is its own place, so its own
            // marker says whether it was handed over in turn (a line of
            // three runs). One an anchor holds stands for that anchor,
            // which has no marker.
            let passed = seen.ended || (place == s && handed_over(reads, &place, &seen)?);
            if !passed {
                return Ok(Some(place));
            }
            climbed.push(place.name.clone());
            queue.push(place);
        }
    }
    Ok(None)
}

/// Whether the workflow at `place`, read as `seen`, was handed over: its
/// supersede marker names a successor, and that successor is among the
/// sessions recorded as continuing it with the session id the marker names.
/// A marker naming a session that doesn't exist, or one of that name with
/// another id (a later session reusing the name), doesn't hand anything
/// over: the fenced run stays the owner, as it was before the marker. Only
/// a run with a marker lists its successors here. `Err` when a read failed.
pub(crate) fn handed_over<R: TreeReads>(
    reads: &R,
    place: &Place,
    seen: &Seen,
) -> Result<bool, RouteError> {
    let Some(to) = &seen.handed_to else {
        return Ok(false);
    };
    for s in reads.successors(place).map_err(RouteError::Unreadable)? {
        if s.name != to.name {
            continue;
        }
        if let Some(read) = reads.read(&s).map_err(RouteError::Unreadable)? {
            if read.session_id == to.id {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `place` and every session above it, nearest first, as far as
/// [`MAX_CLIMB`] reaches. A session that can't be found ends its branch.
pub fn chain_up<R: TreeReads>(reads: &R, place: &Place) -> Result<Vec<Place>, String> {
    let mut out = vec![place.clone()];
    let mut seen: BTreeSet<Place> = BTreeSet::from([place.clone()]);
    let mut i = 0;
    while i < out.len() && out.len() <= MAX_CLIMB {
        let at = out[i].clone();
        i += 1;
        let Some(here) = reads.read(&at)? else {
            continue;
        };
        for p in here.parents() {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

/// Every session `place` stands for on the tree: [`chain_up`] from
/// `place`, then, at every level of that climb, [`chain_up`] from each
/// session it superseded ([`TreeReads::superseded`]), and so on up. A
/// superseding run takes over its predecessor's place, so it, and every
/// session below it, is in every tree the predecessor was in, whether or
/// not it was linked under the predecessor's dispatcher.
///
/// Only `place`'s own chain can fail the read. A predecessor whose chain
/// can't be read adds no standing and is passed over, so an unreadable
/// predecessor never refuses what the direct chains already share. At most
/// [`MAX_CLIMB`] predecessors are followed, each climb bounded as
/// [`chain_up`] bounds it.
pub fn standing_up<R: TreeReads>(reads: &R, place: &Place) -> Result<BTreeSet<Place>, String> {
    standing_up_with(reads, place, &mut Vec::new())
}

/// A confirmed supersede hop: the successor, then the session it
/// superseded.
pub type Hop = (Place, Place);

/// [`standing_up`], adding to `hops` every supersede hop the climb read,
/// whether or not it added a session.
fn standing_up_with<R: TreeReads>(
    reads: &R,
    place: &Place,
    hops: &mut Vec<Hop>,
) -> Result<BTreeSet<Place>, String> {
    let direct = chain_up(reads, place)?;
    let mut out: BTreeSet<Place> = direct.iter().cloned().collect();
    let mut queue = direct;
    let mut followed = 0;
    while let Some(at) = queue.pop() {
        let preds = reads.superseded(&at).unwrap_or_default();
        // `superseded` lists a chain of supersedes nearest first: `at`
        // superseded preds[0], which superseded preds[1], and so on.
        for (i, pred) in preds.iter().enumerate() {
            let succ = if i == 0 { &at } else { &preds[i - 1] };
            let hop = (succ.clone(), pred.clone());
            if !hops.contains(&hop) {
                hops.push(hop);
            }
        }
        for pred in preds {
            if out.contains(&pred) {
                continue;
            }
            followed += 1;
            if followed > MAX_CLIMB {
                return Ok(out);
            }
            let Ok(up) = chain_up(reads, &pred) else {
                continue;
            };
            for p in up {
                if out.insert(p.clone()) {
                    queue.push(p);
                }
            }
        }
    }
    Ok(out)
}

/// Whether `x` and `y` reach a common session going up, counting the
/// sessions each superseded ([`standing_up`]): they are in the same tree.
pub fn same_tree<R: TreeReads>(reads: &R, x: &Place, y: &Place) -> Result<bool, String> {
    let up = standing_up(reads, x)?;
    Ok(standing_up(reads, y)?.iter().any(|p| up.contains(p)))
}

/// Whether `x` is above `y` on `y`'s dispatcher chain: `y`'s dispatcher,
/// its dispatcher's, and so on. A session is not on its own chain.
pub fn on_dispatcher_chain<R: TreeReads>(reads: &R, x: &Place, y: &Place) -> Result<bool, String> {
    Ok(x != y && chain_up(reads, y)?.iter().skip(1).any(|p| p == x))
}

/// The writer koto stamps on an entry recorded in this host's session
/// `session` (`written_by`): the anchor holding it, the session itself when
/// it is an anchor or no anchor holds it. Read from the store, never from
/// the caller's arguments or environment.
pub fn writer_anchor(backend: &Backend, session: &str) -> String {
    let reads = StoreReads::new(backend);
    let place = reads.local_place(session);
    position_of(&reads, &place)
        .map(|(p, _)| p.name)
        .unwrap_or_else(|_| session.to_string())
}

/// Check a named session recipient `name` against the raiser's position:
/// accepted, with its place, when it is in the same tree ([`same_tree`]).
/// A session superseding one in the tree is in it, so a question waiting on
/// a replaced root, or raised below it, can still be carried to the run
/// that replaced it.
pub fn check_named<R: TreeReads>(
    reads: &R,
    position: &Place,
    name: &str,
) -> Result<Place, RouteError> {
    let near = chain_up(reads, position).map_err(RouteError::Unreadable)?;
    if let Some(p) = near.iter().find(|p| p.name == name) {
        return Ok(p.clone());
    }
    let place = reads
        .locate(name, &near)
        .map_err(RouteError::Unreadable)?
        .ok_or(RouteError::Unknown)?;
    let theirs = chain_up(reads, &place).map_err(RouteError::Unreadable)?;
    if theirs.iter().any(|p| near.contains(p)) {
        return Ok(place);
    }
    let up = standing_up(reads, position).map_err(RouteError::Unreadable)?;
    let theirs = standing_up(reads, &place).map_err(RouteError::Unreadable)?;
    if theirs.iter().any(|p| up.contains(p)) {
        Ok(place)
    } else {
        Err(RouteError::OutsideTree)
    }
}

/// What [`check_named`]'s acceptance of `name` from `position` rests on
/// when it holds only through a supersede hop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HopStanding {
    /// Every hop either [`standing_up`] climb read. Removing either end of
    /// one of them can turn the acceptance into [`RouteError::OutsideTree`].
    pub hops: Vec<Hop>,
    /// Every session either climb visited, `name` and `position` included.
    /// Removing `name` makes the check [`RouteError::Unknown`], and removing
    /// any other can cut a chain the climbs read between a hop and the
    /// session where they meet.
    pub visited: BTreeSet<Place>,
}

/// What [`check_named`]'s acceptance of `name` from `position` rests on:
/// nothing (the default) when the direct chains already meet, or when
/// `name` isn't found or is outside the tree; otherwise the hops the
/// acceptance reads and every session its climbs visited.
pub fn named_standing<R: TreeReads>(
    reads: &R,
    position: &Place,
    name: &str,
) -> Result<HopStanding, String> {
    let near = chain_up(reads, position)?;
    if near.iter().any(|p| p.name == name) {
        return Ok(HopStanding::default());
    }
    let Some(place) = reads.locate(name, &near)? else {
        return Ok(HopStanding::default());
    };
    let chain = chain_up(reads, &place)?;
    if chain.iter().any(|p| near.contains(p)) {
        return Ok(HopStanding::default());
    }
    let mut hops = Vec::new();
    let up = standing_up_with(reads, position, &mut hops)?;
    let theirs = standing_up_with(reads, &place, &mut hops)?;
    if theirs.iter().any(|p| up.contains(p)) {
        let mut visited = up;
        visited.extend(theirs);
        Ok(HopStanding { hops, visited })
    } else {
        Ok(HopStanding::default())
    }
}

// ---------------------------------------------------------------------
// This host's store and the bucket
// ---------------------------------------------------------------------

/// [`TreeReads`] over this host's store, then the bucket.
pub struct StoreReads<'a> {
    backend: &'a Backend,
}

impl<'a> StoreReads<'a> {
    pub fn new(backend: &'a Backend) -> Self {
        StoreReads { backend }
    }

    fn local(&self) -> &LocalBackend {
        match self.backend {
            Backend::Local(b) => b,
            Backend::Cloud(c) => c.local(),
        }
    }

    /// The place of `name` in this host's store.
    pub fn local_place(&self, name: &str) -> Place {
        match self.backend {
            Backend::Local(_) => Place::new("", name),
            Backend::Cloud(c) => Place::new(c.home(name), name),
        }
    }

    /// Whether `place` is read from this host's store.
    fn is_local(&self, place: &Place) -> bool {
        if !self.local().exists(&place.name) {
            return false;
        }
        match self.backend {
            Backend::Local(_) => true,
            Backend::Cloud(c) => {
                place.prefix.is_empty()
                    || place.prefix == c.workspace_prefix()
                    || place.prefix == c.home(&place.name)
            }
        }
    }

    fn read_local(&self, place: &Place) -> Result<Option<Seen>, String> {
        let local = self.local();
        let (header, events) = match local.read_events_local(&place.name) {
            Ok(read) => read,
            Err(e) => return Err(format!("reading '{}' failed: {e:#}", place.name)),
        };
        let kind = header.session_kind();
        let mut seen = Seen {
            kind,
            session_id: header.session_id.clone(),
            ..Seen::default()
        };
        if kind == SessionKind::Anchor {
            seen.record = fleet::current(&events)
                .map(|r| Place::new(r.prefix_or(&place.prefix).to_string(), r.name));
            if place.prefix.is_empty() {
                if let Some(r) = &mut seen.record {
                    r.prefix.clear();
                }
            }
            seen.ended = crate::session::anchor::close_check(local, &place.name).is_closed();
            return Ok(Some(seen));
        }
        seen.ended = cancelled(&events);
        if !seen.ended {
            // A marker that can't be trusted makes the session unreadable,
            // never guessed past (see `crate::decisions::marker`).
            seen.handed_to = marker::read(&local.ctx_path(&place.name))
                .map_err(|e| format!("'{}' can't be read: {e}", place.name))?
                .map(|m| m.successor);
            if seen.handed_to.is_none() {
                seen.handed_to = self.bucket_marker(place, &events)?;
            }
        }
        let peers = links::read_links(local, &place.name)
            .map_err(|e| format!("reading the links of '{}' failed: {e:#}", place.name))?;
        for link in peers {
            // A peer this host doesn't hold is looked for beside the
            // workflow, in its own workspace.
            let p = if local.exists(&link.peer) {
                self.local_place(&link.peer)
            } else {
                Place::new(place.prefix.clone(), link.peer.clone())
            };
            match link.kind {
                LinkKind::DispatchedBy => seen.dispatched_by.push(p),
                LinkKind::HeldBy => seen.held_by.push(p),
                _ => {}
            }
        }
        Ok(Some(seen))
    }

    fn bucket(&self) -> Option<&crate::session::cloud::CloudBackend> {
        self.backend.as_cloud()
    }

    /// The successor a locally held workflow's supersede marker names, read
    /// from the bucket. Under the cloud backend a session's context lives
    /// in the bucket, so this host's copy of a fenced session usually holds
    /// no marker. Only a session whose log here holds the supersede fence is
    /// asked about: `init --supersede` appends the fence before it writes
    /// the marker, so every other workflow read costs no request. The marker
    /// is listed before it is read ([`get_if_listed`]). A read that fails, or
    /// a marker that doesn't check out, makes the session unreadable.
    fn bucket_marker(&self, place: &Place, events: &[Event]) -> Result<Option<Successor>, String> {
        let Some(cloud) = self.bucket() else {
            return Ok(None);
        };
        if crate::engine::persistence::superseded_by(events).is_none() {
            return Ok(None);
        }
        let prefix = if fleet::is_workspace_prefix(&place.prefix) {
            place.prefix.clone()
        } else {
            cloud.home(&place.name)
        };
        let key = format!("{prefix}/{}/ctx/{}", place.name, marker::SUPERSEDED_BY_KEY);
        match get_if_listed(cloud, &key, MAX_MARKER_BYTES)? {
            None => Ok(None),
            Some(bytes) => SupersedeMarker::parse(&bytes)
                .map(|m| Some(m.successor))
                .map_err(|e| format!("the supersede marker of {} {e}", place.name)),
        }
    }

    fn read_remote(&self, place: &Place) -> Result<Option<Seen>, String> {
        let Some(cloud) = self.bucket() else {
            return Ok(None);
        };
        if !fleet::is_workspace_prefix(&place.prefix) || !fleet::is_session_name(&place.name) {
            return Ok(None);
        }
        let state = format!(
            "{}/{}/{}",
            place.prefix,
            place.name,
            state_file_name(&place.name)
        );
        if !is_there(cloud, &state)? {
            return Ok(None);
        }
        let Some(log) = get(cloud, &state, MAX_STATE_BYTES)? else {
            return Ok(None);
        };
        let (header, events) = crate::engine::persistence::parse_state_log(&log)
            .map_err(|_| format!("the state file of {} can't be parsed", place.name))?;
        let kind = header.session_kind();
        let mut seen = Seen {
            kind,
            session_id: header.session_id.clone(),
            ..Seen::default()
        };
        if kind == SessionKind::Anchor {
            seen.record = fleet::current(&events)
                .map(|r| Place::new(r.prefix_or(&place.prefix).to_string(), r.name));
            let marker = fleet::closed_key(&place.prefix, &place.name);
            seen.ended = get_if_listed(cloud, &marker, fleet::MAX_CLOSED_BYTES)?
                .is_some_and(|b| fleet::closes_session(&b, &header.session_id));
            if !seen.ended {
                let closed = crate::session::anchor::close_name(&place.name);
                let key = format!("{}/{closed}/{}", place.prefix, state_file_name(&closed));
                seen.ended = is_listed(cloud, &key)?;
            }
            return Ok(Some(seen));
        }
        seen.ended = cancelled(&events);
        if !seen.ended {
            let key = format!(
                "{}/{}/ctx/{}",
                place.prefix,
                place.name,
                marker::SUPERSEDED_BY_KEY
            );
            if let Some(bytes) = get_if_listed(cloud, &key, MAX_MARKER_BYTES)? {
                let parsed = SupersedeMarker::parse(&bytes)
                    .map_err(|e| format!("the supersede marker of {} {e}", place.name))?;
                seen.handed_to = Some(parsed.successor);
            }
        }
        let root = format!(
            "{}/{}/ctx/{}",
            place.prefix,
            place.name,
            links::LINKS_PREFIX
        );
        for obj in list(cloud, &root)? {
            let Some((kind, peer)) = obj
                .key
                .strip_prefix(&root)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            if !fleet::is_session_name(peer) {
                continue;
            }
            let p = Place::new(place.prefix.clone(), peer);
            match LinkKind::parse(kind) {
                Some(LinkKind::DispatchedBy) => seen.dispatched_by.push(p),
                Some(LinkKind::HeldBy) => seen.held_by.push(p),
                _ => {}
            }
        }
        Ok(Some(seen))
    }

    /// The local sessions continuing `name` or a workflow held by it.
    fn local_successors(&self, name: &str) -> Vec<Place> {
        let local = self.local();
        let sessions = crate::decisions::read::local_sessions(self.backend);
        let mut preds: BTreeSet<String> = BTreeSet::from([name.to_string()]);
        for s in &sessions {
            let held = links::read_links(local, s).unwrap_or_default();
            if held
                .iter()
                .any(|l| l.kind == LinkKind::HeldBy && l.peer == name)
            {
                preds.insert(s.clone());
            }
        }
        let mut out = Vec::new();
        for s in &sessions {
            if links::continues_of(local, s)
                .unwrap_or_default()
                .iter()
                .any(|p| preds.contains(p))
            {
                out.push(self.local_place(s));
            }
        }
        out
    }

    /// The sessions the bucket's back-references beside `place`, and
    /// beside each workflow it holds, name as continuing them; each kept
    /// only when its own continues relation names the predecessor.
    fn remote_successors(&self, place: &Place) -> Result<Vec<Place>, String> {
        let Some(cloud) = self.bucket() else {
            return Ok(Vec::new());
        };
        if !fleet::is_workspace_prefix(&place.prefix) || !fleet::is_session_name(&place.name) {
            return Ok(Vec::new());
        }
        let mut preds = vec![place.clone()];
        let holds = fleet::holds_root(&place.prefix, &place.name);
        for obj in list(cloud, &holds)? {
            let rest = obj.key.strip_prefix(&holds).unwrap_or(&obj.key);
            if let Ok((prefix, name)) = fleet::parse_pointer_key(rest) {
                preds.push(Place::new(prefix, name));
            }
        }
        let mut out = Vec::new();
        for pred in preds {
            let at = format!("{}/{}/", pred.prefix, pred.name);
            let area = format!("{at}ctx/{CONTINUED_BY}");
            for obj in list(cloud, &area)? {
                let Some(p) = continues_bucket::is_backref_key(&at, &obj.key) else {
                    continue;
                };
                let relation = format!(
                    "{}/{}/ctx/{}",
                    p.prefix,
                    p.name,
                    links::link_key(LinkKind::Continues, &pred.name)
                );
                if is_there(cloud, &relation)? {
                    out.push(Place::new(p.prefix, p.name));
                }
            }
        }
        Ok(out)
    }

    /// [`TreeReads::locate`], calling `go_on` before each request to the
    /// bucket and ending with its error. It looks for the session itself
    /// under every prefix before it follows any pointer: a pointer outlives
    /// the session it names, so one followed first could hide a live session
    /// of that name under a later prefix.
    pub(crate) fn locate_while(
        &self,
        name: &str,
        near: &[Place],
        go_on: impl Fn() -> Result<(), String>,
    ) -> Result<Option<Place>, String> {
        if !fleet::is_session_name(name) {
            return Ok(None);
        }
        if self.local().exists(name) {
            return Ok(Some(self.local_place(name)));
        }
        let Some(cloud) = self.bucket() else {
            return Ok(None);
        };
        let mut prefixes: Vec<&str> = vec![cloud.workspace_prefix()];
        for p in near {
            if !prefixes.contains(&p.prefix.as_str()) {
                prefixes.push(&p.prefix);
            }
        }
        for prefix in prefixes {
            if !fleet::is_workspace_prefix(prefix) {
                continue;
            }
            go_on()?;
            let state = format!("{prefix}/{name}/{}", state_file_name(name));
            if is_there(cloud, &state)? {
                return Ok(Some(Place::new(prefix, name)));
            }
        }
        for p in near {
            if !fleet::is_workspace_prefix(&p.prefix) {
                continue;
            }
            go_on()?;
            let root = fleet::dispatched_root(&p.prefix, &p.name);
            for obj in list(cloud, &root)? {
                let rest = obj.key.strip_prefix(&root).unwrap_or(&obj.key);
                if let Ok((prefix, child)) = fleet::parse_pointer_key(rest) {
                    if child == name {
                        return Ok(Some(Place::new(prefix, child)));
                    }
                }
            }
        }
        Ok(None)
    }

    /// [`TreeReads::locate`], then down the tree from the places of
    /// `near`, one level of dispatch pointers at a time and at most
    /// [`MAX_CLIMB`] levels: how a writer above a raiser (the root of its
    /// tree settling a question on intent) finds a raiser deeper than the
    /// sessions it dispatched itself. It lists the pointers of the tree below `near` only,
    /// never every session in the bucket.
    pub fn locate_below(&self, name: &str, near: &[Place]) -> Result<Option<Place>, String> {
        if let Some(found) = self.locate(name, near)? {
            return Ok(Some(found));
        }
        let Some(cloud) = self.bucket() else {
            return Ok(None);
        };
        let mut seen: BTreeSet<Place> = near.iter().cloned().collect();
        let mut level: Vec<Place> = near.to_vec();
        for _ in 0..MAX_CLIMB {
            let mut next = Vec::new();
            for p in &level {
                if !fleet::is_workspace_prefix(&p.prefix) {
                    continue;
                }
                let root = fleet::dispatched_root(&p.prefix, &p.name);
                for obj in list(cloud, &root)? {
                    let rest = obj.key.strip_prefix(&root).unwrap_or(&obj.key);
                    let Ok((prefix, child)) = fleet::parse_pointer_key(rest) else {
                        continue;
                    };
                    let place = Place::new(prefix, child);
                    if place.name == name {
                        return Ok(Some(place));
                    }
                    if seen.insert(place.clone()) {
                        next.push(place);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        Ok(None)
    }
}

impl TreeReads for StoreReads<'_> {
    fn read(&self, place: &Place) -> Result<Option<Seen>, String> {
        if self.is_local(place) {
            return self.read_local(place);
        }
        self.read_remote(place)
    }

    fn successors(&self, place: &Place) -> Result<Vec<Place>, String> {
        let mut out = Vec::new();
        if self.is_local(place) {
            out.extend(self.local_successors(&place.name));
        }
        for p in self.remote_successors(place)? {
            if !out.iter().any(|o: &Place| o.name == p.name) {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Read from this host's store only: the supersede marker and the
    /// successor's continues link that confirm a hop are local files, so a
    /// session held only in the bucket stands for nothing more than itself.
    fn superseded(&self, place: &Place) -> Result<Vec<Place>, String> {
        if !self.is_local(place) {
            return Ok(Vec::new());
        }
        Ok(
            crate::decisions::chain::run_predecessors(self.local(), &place.name)
                .iter()
                .map(|n| self.local_place(n))
                .collect(),
        )
    }

    /// Read from this host's store only: the record sits beside the
    /// child's state file, so a child held only in the bucket has none.
    fn owner_chain(&self, child: &Place) -> Result<Vec<Holder>, String> {
        if !self.is_local(child) {
            return Ok(Vec::new());
        }
        owner_chain::read(self.local(), &child.name)
    }

    /// The entry's name with an empty prefix under the local backend, as
    /// every local place has; the entry's own prefix in the bucket.
    fn chain_place(&self, entry: &Holder) -> Place {
        match self.backend {
            Backend::Local(_) => Place::new("", entry.name.clone()),
            Backend::Cloud(_) => Place::new(entry.prefix.clone(), entry.name.clone()),
        }
    }

    fn locate(&self, name: &str, near: &[Place]) -> Result<Option<Place>, String> {
        self.locate_while(name, near, || Ok(()))
    }
}

fn cancelled(events: &[Event]) -> bool {
    events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
}

fn get<B: FleetBucket>(bucket: &B, key: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    bucket
        .fleet_get_within(key, max, REQUEST_WAIT)
        .map_err(|e| format!("reading {key} from the bucket failed: {e}"))
}

/// Whether the bucket holds an object at exactly `key`, from one listing. A
/// listing that ends before its last page isn't noticed here and can read as
/// "not there"; [`is_there`] makes it an error.
fn is_listed<B: FleetBucket + ?Sized>(bucket: &B, key: &str) -> Result<bool, String> {
    let listed = bucket
        .fleet_list_within(key, REQUEST_WAIT)
        .map_err(|e| format!("listing {key} in the bucket failed: {e}"))?;
    Ok(listed.iter().any(|l| l.key == key))
}

/// Whether the bucket holds an object at exactly `key`, asked for by listing
/// it, as [`get_if_listed`] does and for the same reason. A listing that ends
/// before its last page is an error too, never an object that isn't there.
fn is_there(cloud: &crate::session::cloud::CloudBackend, key: &str) -> Result<bool, String> {
    let listed = cloud
        .list_whole_within(key, REQUEST_WAIT)
        .map_err(|e| format!("listing {key} in the bucket failed: {e}"))?;
    Ok(listed.iter().any(|l| l.key == key))
}

/// GET `key`, an object that is usually absent (a supersede marker, an
/// anchor's close marker, a start-copy completion marker), asking for it by
/// listing its exact key first: rust-s3 retries a 404 GET after a one-second
/// sleep, so an absent object costs one listing instead of two GETs and a
/// second. `Ok(None)` when it isn't listed, or was removed between the two.
pub(crate) fn get_if_listed<B: FleetBucket + ?Sized>(
    bucket: &B,
    key: &str,
    max: usize,
) -> Result<Option<Vec<u8>>, String> {
    if !is_listed(bucket, key)? {
        return Ok(None);
    }
    bucket
        .fleet_get_within(key, max, REQUEST_WAIT)
        .map_err(|e| format!("reading {key} from the bucket failed: {e}"))
}

fn list<B: FleetBucket>(bucket: &B, prefix: &str) -> Result<Vec<fleet::Listed>, String> {
    bucket
        .fleet_list_within(prefix, REQUEST_WAIT)
        .map_err(|e| format!("listing {prefix} in the bucket failed: {e}"))
}

#[cfg(test)]
mod tests;
