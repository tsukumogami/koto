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
//! The prefix beside an anchor's dispatcher can be wrong: an open told the
//! dispatcher's name and not its prefix used to record the anchor's own
//! (koto#1187). Places compare by prefix and name together, so a prefix that
//! may be wrong is checked, and the dispatcher looked up, before the place is
//! used ([`StoreReads::dispatcher_place`]). A lookup that can't say which
//! session was meant never picks one: a question that needs it is refused
//! ([`StoreReads::for_question`]).
//!
//! Nothing here writes.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use crate::decisions::marker::{self, Successor, SupersedeMarker, MAX_MARKER_BYTES};
use crate::decisions::owner_chain::{self, Holder};
use crate::decisions::questions::CarryReach;
use crate::engine::types::{Event, EventPayload, SessionKind};
use crate::session::continues_bucket::{self, CONTINUED_BY};
use crate::session::fleet::{self, DispatcherRecord, FleetBucket};
use crate::session::links::{self, LinkKind};
use crate::session::local::LocalBackend;
use crate::session::name_index;
use crate::session::origin::{origin_of, DispatcherKind, Origin};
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
    /// The dispatcher an anchor's current record names. [`StoreReads`]
    /// gives the place it found it in, which can be another than the record
    /// says ([`StoreReads::moved`]).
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

/// Whether a question `raiser` raised may be carried to the session `name`:
/// one in the raiser's tree ([`check_named`]), or the dispatcher the raiser's
/// own link records ([`StoreReads::is_own_dispatcher`]). `near` is where to
/// look for a raiser this host doesn't hold.
///
/// The write asks this before it records a carry and every read asks it
/// again, so both answer alike. A session the plain reads place in the tree
/// is taken as it is, with no lookup by name. Only when they don't is the tree
/// read again as a raise reads it ([`StoreReads::for_question`]), which tells a
/// lookup that failed from a session of another tree.
pub fn carry_reach(backend: &Backend, raiser: &str, near: &[Place], name: &str) -> CarryReach {
    let judged = |reads: &StoreReads| -> Result<Place, RouteError> {
        let start = reads
            .locate(raiser, near)
            .map_err(RouteError::Unreadable)?
            .ok_or(RouteError::Unknown)?;
        let (position, _) = position_of(reads, &start)?;
        check_named(reads, &position, name)
    };
    if judged(&StoreReads::new(backend)).is_ok() {
        return CarryReach::Accepted;
    }
    let reads = StoreReads::for_question(backend);
    let Err(tree) = judged(&reads) else {
        return CarryReach::Accepted;
    };
    let linked = reads.locate(raiser, near).and_then(|start| match start {
        Some(start) => reads.is_own_dispatcher(&start, name),
        None => Ok(false),
    });
    match (linked, tree) {
        (Ok(true), _) => CarryReach::Accepted,
        // The tree's own failure is the first cause.
        (_, RouteError::Unreadable(why)) | (Err(why), _) => CarryReach::Unreadable(why),
        (Ok(false), _) => CarryReach::Outside,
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
    /// For reads that route a question ([`StoreReads::for_question`]): the
    /// dispatcher places a lookup couldn't settle, each with why. Reading
    /// one fails with that text, so only a climb that needs the place is
    /// refused: a raise to a person never reads it. `None` for every other
    /// reader, which goes on with the recorded place.
    unsettled: Option<RefCell<BTreeMap<Place, String>>>,
    /// The anchors read so far whose dispatcher was found somewhere other
    /// than their record says.
    moved: RefCell<BTreeMap<Place, Moved>>,
    /// The record, as written, of each anchor read so far whose dispatcher's
    /// place no lookup settled well enough to write down
    /// ([`StoreReads::kept_record`]).
    kept: RefCell<BTreeMap<Place, DispatcherRecord>>,
    /// The state files read ahead to tell whether a recorded place holds a
    /// session ([`StoreReads::nothing_at`]), so routing doesn't ask for them
    /// a second time.
    read_ahead: RefCell<BTreeMap<Place, Option<Vec<u8>>>>,
}

/// An anchor's dispatcher, found by [`StoreReads`] in another workspace than
/// the one its record names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub anchor: Place,
    /// The record as it was read.
    pub recorded: DispatcherRecord,
    /// Where the dispatcher is.
    pub found: Place,
    /// Why the record can't be corrected to `found`, when it can't.
    pub keep: Option<String>,
}

/// What [`StoreReads::look_up`] found.
#[derive(Debug, Clone)]
struct Found {
    place: Place,
    /// Why a record naming another place is left as it is, if it is.
    keep: Option<String>,
}

/// One session of a name being looked up.
struct NameCopy {
    place: Place,
    kind: SessionKind,
    session_id: String,
}

/// The dispatchers looked up by this process, so a command judging many
/// raisers under one anchor asks the bucket once. Failed and empty lookups
/// aren't kept.
static LOOKED_UP: Mutex<BTreeMap<LookupKey, Found>> = Mutex::new(BTreeMap::new());

/// The store's directory, the anchor's prefix, the prefix its record names,
/// the dispatcher's name and the session id recorded for it.
type LookupKey = (PathBuf, String, Option<String>, String, Option<String>);

impl<'a> StoreReads<'a> {
    pub fn new(backend: &'a Backend) -> Self {
        StoreReads {
            backend,
            unsettled: None,
            moved: RefCell::default(),
            kept: RefCell::default(),
            read_ahead: RefCell::default(),
        }
    }

    /// Reads that decide where a question goes. A dispatcher whose place
    /// can't be settled is unreadable to them, so the question is refused
    /// rather than sent to a session that may only share the name. Other
    /// readers, such as the one placing a decision's copy, aren't stopped
    /// by it: a run has to be able to record while the bucket is down.
    pub fn for_question(backend: &'a Backend) -> Self {
        StoreReads {
            backend,
            unsettled: Some(RefCell::default()),
            moved: RefCell::default(),
            kept: RefCell::default(),
            read_ahead: RefCell::default(),
        }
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
            seen.record = fleet::current(&events).map(|r| self.dispatcher_place(place, &r));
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

    /// Where the dispatcher `record`, read from `anchor`, names is: the
    /// recorded place, unless that prefix may be wrong and a lookup finds the
    /// dispatcher elsewhere ([`StoreReads::look_up`]), which
    /// [`StoreReads::moved`] then reports.
    ///
    /// The recorded prefix is taken with no lookup by name when this host's
    /// copy of the dispatcher is an anchor at home there, or when it isn't the
    /// anchor's own and this host holds no copy that says otherwise. Routing a
    /// question, that second case also reads the bucket for a session there:
    /// an older koto handed a successor's anchor the place its predecessor's
    /// record guessed, which reads as one somebody gave. A record with no
    /// prefix is always looked up. A lookup that can't settle the place leaves
    /// the recorded one; when routing a question, its read then fails with the
    /// reason.
    fn dispatcher_place(&self, anchor: &Place, record: &DispatcherRecord) -> Place {
        let own = anchor.prefix.as_str();
        if own.is_empty() {
            return Place::new("", record.name.clone());
        }
        let recorded = Place::new(record.prefix_or(own), record.name.clone());
        if self.bucket().is_none() {
            return recorded;
        }
        if let Some(prefix) = &record.prefix {
            let confirmed = match self.held_here(&record.name) {
                Ok(None) => {
                    prefix != own && !(self.unsettled.is_some() && self.nothing_at(&recorded))
                }
                Ok(Some(here)) => {
                    here.place.prefix == *prefix
                        && here.kind == SessionKind::Anchor
                        // The anchor's own prefix may be a guess, so the
                        // session there has to be the one linked.
                        && (prefix != own
                            || self
                                .linked_id(anchor, &record.name)
                                .is_ok_and(|id| id.is_none_or(|id| id == here.session_id)))
                }
                Err(_) => false,
            };
            if confirmed {
                return recorded;
            }
        }
        let found = self
            .linked_id(anchor, &record.name)
            .and_then(|id| self.look_up(own, record, id));
        let keep = || {
            let mut kept = self.kept.borrow_mut();
            kept.insert(anchor.clone(), record.clone());
        };
        match found {
            Ok(None) => {
                keep();
                recorded
            }
            Ok(Some(found)) => {
                if found.place != recorded {
                    if found.keep.is_some() {
                        keep();
                    }
                    self.moved.borrow_mut().insert(
                        anchor.clone(),
                        Moved {
                            anchor: anchor.clone(),
                            recorded: record.clone(),
                            found: found.place.clone(),
                            keep: found.keep,
                        },
                    );
                }
                found.place
            }
            Err(why) => {
                keep();
                if let Some(unsettled) = &self.unsettled {
                    unsettled.borrow_mut().insert(recorded.clone(), why);
                }
                recorded
            }
        }
    }

    /// Whether the bucket answers that no session is at `place`, one this
    /// host doesn't hold. A read that fails doesn't say so. What was read is
    /// kept for [`StoreReads::read_remote`].
    fn nothing_at(&self, place: &Place) -> bool {
        let Some(cloud) = self.bucket() else {
            return false;
        };
        if !fleet::is_workspace_prefix(&place.prefix) || !fleet::is_session_name(&place.name) {
            return false;
        }
        if let Some(log) = self.read_ahead.borrow().get(place) {
            return log.is_none();
        }
        let Ok(log) = get(cloud, &state_key(place), MAX_STATE_BYTES) else {
            return false;
        };
        let nothing = log.is_none();
        self.read_ahead.borrow_mut().insert(place.clone(), log);
        nothing
    }

    /// Where these reads found `anchor`'s dispatcher, when that isn't where
    /// its record says: `None` when the record was right, or `anchor` wasn't
    /// read, or its dispatcher wasn't found.
    pub fn moved(&self, anchor: &Place) -> Option<Moved> {
        let mut moved = self.moved.borrow().get(anchor).cloned()?;
        if moved.keep.is_none() && !self.is_local(anchor) {
            moved.keep = Some(
                "the anchor isn't on this host, so the command has to run on the one holding it"
                    .to_string(),
            );
        }
        Some(moved)
    }

    /// `anchor`'s record as written, when a lookup was needed and it found no
    /// dispatcher, couldn't tell which session is meant, or found one the
    /// record isn't corrected to ([`Found::keep`]). The place [`Seen::record`]
    /// gives is then no better than the record, and for a record with no
    /// prefix it is only the anchor's own, so neither is for writing down.
    pub fn kept_record(&self, anchor: &Place) -> Option<DispatcherRecord> {
        self.kept.borrow().get(anchor).cloned()
    }

    /// The prefix an open in workspace `own` records beside the dispatcher
    /// `name` when it was given none: where the lookup finds it, or `None`
    /// when it finds nothing or can't say which session was meant.
    pub fn dispatcher_prefix(&self, own: &str, name: &str) -> Option<String> {
        let record = DispatcherRecord {
            name: name.to_string(),
            prefix: None,
        };
        let found = self.look_up(own, &record, None).ok().flatten()?;
        Some(found.place.prefix)
    }

    /// Whether the dispatcher `name` that `session`'s own link names exists:
    /// the one session of that name in this host's store and every workspace
    /// of the bucket. `Err` when two workspaces hold one, when the one found
    /// isn't the session the link recorded, or when a read failed.
    pub fn linked_dispatcher_exists(&self, session: &Place, name: &str) -> Result<bool, String> {
        let id = self.linked_id(session, name)?;
        let mut prefixes = self.prefixes_held(name)?;
        if let Some(cloud) = self.bucket() {
            prefixes.insert(cloud.workspace_prefix().to_string());
        }
        let Some(found) = only(name, self.copies(name, prefixes)?)? else {
            return Ok(false);
        };
        check_id(name, &found, id.as_deref())?;
        Ok(true)
    }

    /// Whether `name` is the dispatcher `koto session origin` reports from
    /// `session`'s own dispatched-by link, and exactly one session has that
    /// name, with the session id the link recorded when it recorded one
    /// ([`StoreReads::linked_dispatcher_exists`]). That link stands even when
    /// the anchor holding `session` records no dispatcher, or another one.
    /// `Err` when the origin or the lookup can't be read, when two workspaces
    /// hold the name, or when the session found has another id.
    ///
    /// It only lets a question be raised, passed up or carried there. A
    /// pass-up still has to keep the recorded-dispatcher rule, since this
    /// isn't a judgment on the tree.
    pub fn is_own_dispatcher(&self, session: &Place, name: &str) -> Result<bool, String> {
        // Only the session's own link: `origin_of` gives a dispatcher it took
        // from the holding anchor the kind `Anchor`, never `Workflow`.
        let own = if self.is_local(session) {
            let report = origin_of(self.backend, &session.name).map_err(|e| format!("{e:#}"))?;
            match report.origin {
                Origin::Dispatched {
                    dispatcher,
                    dispatcher_kind: DispatcherKind::Workflow,
                    ..
                } => Some(dispatcher),
                _ => None,
            }
        } else {
            match self.read(session)? {
                Some(seen) if seen.kind != SessionKind::Anchor => {
                    self.first_link(session, &seen)?
                }
                _ => None,
            }
        };
        if own.as_deref() != Some(name) {
            return Ok(false);
        }
        self.linked_dispatcher_exists(session, name)
    }

    /// Of several dispatched-by links of `session`, the peer of the one
    /// `koto session origin` goes by: the one written first, and among links
    /// with one time, or none that can be read, the lowest name.
    fn first_link(&self, session: &Place, seen: &Seen) -> Result<Option<String>, String> {
        let mut links = Vec::new();
        for peer in seen.dispatched_by.iter().map(|p| p.name.clone()) {
            let at = self
                .link_body(session, &peer)?
                .flatten()
                .and_then(|b| crate::engine::wake::parse_rfc3339_millis(&b.at));
            links.push((at.is_none(), at, peer));
        }
        let first = links.into_iter().min();
        Ok(first.map(|(_, _, peer)| peer))
    }

    /// `Err` when `session`'s own link leads to another session called
    /// `found.name` than the one at `found`, and that other one exists: two
    /// sessions of one name, reached by two ways. The text names both places.
    /// A link with no recorded id, or one that can't be read, leads to none in
    /// particular. Only a link whose id isn't `found`'s costs a lookup, and
    /// one that fails is `Err` too.
    pub fn link_agrees(&self, session: &Place, found: &Place) -> Result<(), String> {
        let name = found.name.as_str();
        let Some(id) = self.linked_id(session, name).ok().flatten() else {
            return Ok(());
        };
        // A session that isn't there is no second one.
        if self.read(found)?.is_none_or(|here| here.session_id == id) {
            return Ok(());
        }
        let copies = self.copies(name, self.prefixes_held(name)?)?;
        let linked = copies
            .iter()
            .find(|c| c.session_id == id && c.place != *found);
        let Some(linked) = linked else {
            return Ok(());
        };
        let why = format!(
            "two sessions of that name were found, one in workspace {}, where the tree of '{}' \
             leads, and one in workspace {}, which its own link recorded",
            found.prefix, session.name, linked.place.prefix
        );
        Err(unsettled(name, why))
    }

    /// The session id `session`'s dispatched-by link to `peer` recorded:
    /// `Ok(None)` when it has no such link or the link carries no id, `Err`
    /// when the link can't be read. It is the id of whatever session this
    /// host held under that name when the link was written, so it can rule a
    /// session out and never picks one.
    fn linked_id(&self, session: &Place, peer: &str) -> Result<Option<String>, String> {
        let Some(body) = self.link_body(session, peer)? else {
            return Ok(None);
        };
        let body = body.ok_or_else(|| {
            unsettled(
                peer,
                "the link to it can't be read: it doesn't parse".to_string(),
            )
        })?;
        Ok(body.session_id.filter(|id| !id.is_empty()))
    }

    /// The body of `session`'s dispatched-by link to `peer`: `Ok(None)` when
    /// it has no such link, `Ok(Some(None))` when the body doesn't parse.
    fn link_body(
        &self,
        session: &Place,
        peer: &str,
    ) -> Result<Option<Option<links::LinkBody>>, String> {
        let unreadable =
            |why: String| unsettled(peer, format!("the link to it can't be read: {why}"));
        if self.is_local(session) {
            let links = links::read_links(self.local(), &session.name)
                .map_err(|e| unreadable(format!("{e:#}")))?;
            let link = links
                .into_iter()
                .find(|l| l.kind == LinkKind::DispatchedBy && l.peer == peer);
            Ok(link.map(|link| link.body))
        } else {
            let Some(cloud) = self.bucket() else {
                return Ok(None);
            };
            let key = format!(
                "{}/{}/ctx/{}",
                session.prefix,
                session.name,
                links::link_key(LinkKind::DispatchedBy, peer)
            );
            let bytes =
                get_if_listed(cloud, &key, links::MAX_LINK_BODY_BYTES).map_err(unreadable)?;
            Ok(bytes.map(|bytes| serde_json::from_slice::<links::LinkBody>(&bytes).ok()))
        }
    }

    /// This host's copy of `name`, when it has one.
    fn held_here(&self, name: &str) -> Result<Option<NameCopy>, String> {
        let local = self.local();
        if !local.exists(name) {
            return Ok(None);
        }
        let header = local
            .read_header(name)
            .map_err(|e| unsettled(name, format!("reading this host's copy failed: {e:#}")))?;
        Ok(Some(NameCopy {
            place: self.local_place(name),
            kind: header.session_kind(),
            session_id: header.session_id,
        }))
    }

    /// Every prefix the bucket's name index says has held `name`.
    fn prefixes_held(&self, name: &str) -> Result<BTreeSet<String>, String> {
        let Some(cloud) = self.bucket() else {
            return Ok(BTreeSet::new());
        };
        let root = name_index::listing_prefix(name).map_err(|e| unsettled(name, e.to_string()))?;
        let listed = list(cloud, &root).map_err(|e| unsettled(name, e))?;
        if listed.len() >= name_index::MAX_ENTRIES_PER_LOOKUP {
            let why = "too many workspaces have held that name";
            return Err(unsettled(name, why.to_string()));
        }
        Ok(listed
            .iter()
            .filter_map(|l| l.key.strip_prefix(&root))
            .filter(|p| fleet::is_workspace_prefix(p))
            .map(str::to_string)
            .collect())
    }

    /// The sessions called `name` that exist: this host's copy, and one under
    /// each of `prefixes` whose state file is in the bucket.
    fn copies(&self, name: &str, mut prefixes: BTreeSet<String>) -> Result<Vec<NameCopy>, String> {
        let mut found = Vec::new();
        if let Some(here) = self.held_here(name)? {
            prefixes.remove(&here.place.prefix);
            found.push(here);
        }
        let Some(cloud) = self.bucket() else {
            return Ok(found);
        };
        for prefix in prefixes {
            let state = format!("{prefix}/{name}/{}", state_file_name(name));
            let read =
                get_if_listed(cloud, &state, MAX_STATE_BYTES).map_err(|e| unsettled(name, e))?;
            let Some(log) = read else {
                continue;
            };
            let (header, _) = crate::engine::persistence::parse_state_log(&log)
                .map_err(|_| unsettled(name, format!("the one in {prefix} can't be parsed")))?;
            found.push(NameCopy {
                place: Place::new(prefix, name),
                kind: header.session_kind(),
                session_id: header.session_id,
            });
        }
        Ok(found)
    }

    /// Look for the dispatcher `record` names, for an anchor whose own
    /// prefix is `own`: in this host's store, at the recorded prefix, and
    /// under every prefix the bucket's name index lists for the name.
    ///
    /// A session at a recorded prefix that isn't `own` is the dispatcher.
    /// Elsewhere, the one anchor of that name is, since a launcher hands down
    /// its anchor's name; a session of another kind never is. `Ok(None)` when
    /// there is none, and when the index says the recorded prefix held the
    /// name and it's gone from there: then the dispatcher was that session,
    /// not one of the same name elsewhere. If this host holds one of that
    /// name all the same, that is an `Err`.
    ///
    /// `Err` when a read failed, when two anchors could be the one meant, when
    /// only a session of another kind has the name, away from the recorded
    /// prefix, or when the one found isn't the session `id`, the one the
    /// anchor's link recorded. With no `id`, a record is kept as it is while its own place
    /// holds a session of that name ([`Found::keep`]).
    ///
    /// The index can lack a copy older than itself in a bucket never declared
    /// complete, so such a copy is seen only when it's this host's or at the
    /// recorded prefix.
    fn look_up(
        &self,
        own: &str,
        record: &DispatcherRecord,
        id: Option<String>,
    ) -> Result<Option<Found>, String> {
        let name = record.name.as_str();
        if self.bucket().is_none()
            || !fleet::is_workspace_prefix(own)
            || !fleet::is_session_name(name)
        {
            return Ok(None);
        }
        let key: LookupKey = (
            self.local().base_dir().to_path_buf(),
            own.to_string(),
            record.prefix.clone(),
            name.to_string(),
            id.clone(),
        );
        let cached = LOOKED_UP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if cached.is_some() {
            return Ok(cached);
        }

        let mut prefixes = self.prefixes_held(name)?;
        let recorded = record.prefix_or(own).to_string();
        // Only a prefix the record itself names says where the dispatcher
        // was; an anchor's own, standing in for none, says nothing.
        let was_there = record.prefix.is_some() && prefixes.contains(&recorded);
        prefixes.insert(recorded.clone());
        let mut found = self.copies(name, prefixes)?;
        let at_recorded = found.iter().position(|c| c.place.prefix == recorded);
        if was_there && at_recorded.is_none() {
            if self.local().exists(name) {
                let why = format!(
                    "the one recorded, in {recorded}, is gone, and this host's is in another \
                     workspace"
                );
                return Err(unsettled(name, why));
            }
            return Ok(None);
        }
        // A prefix that isn't the anchor's own was given, not guessed.
        if let Some(at) = at_recorded.filter(|_| recorded != own) {
            return Ok(Some(Found {
                place: found.swap_remove(at).place,
                keep: None,
            }));
        }
        let (anchors, others): (Vec<_>, Vec<_>) = found
            .into_iter()
            .partition(|c| c.kind == SessionKind::Anchor);
        let Some(sole) = only(name, anchors)? else {
            return match others.first() {
                Some(other) if at_recorded.is_none() => {
                    let at = &other.place.prefix;
                    let why = format!("the one in {at}, another workspace, isn't an anchor");
                    Err(unsettled(name, why))
                }
                _ => Ok(None),
            };
        };
        check_id(name, &sole, id.as_deref())?;
        let keep = (id.is_none() && at_recorded.is_some())
            .then(|| format!("a session named '{name}' is in the recorded workspace too"));
        let found = Found {
            place: sole.place,
            keep,
        };
        LOOKED_UP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, found.clone());
        Ok(Some(found))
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
        let ahead = self.read_ahead.borrow().get(place).cloned();
        let log = match ahead {
            Some(log) => log,
            None => get(cloud, &state_key(place), MAX_STATE_BYTES)?,
        };
        let Some(log) = log else {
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
            seen.record = fleet::current(&events).map(|r| self.dispatcher_place(place, &r));
            let marker = fleet::closed_key(&place.prefix, &place.name);
            seen.ended = get(cloud, &marker, fleet::MAX_CLOSED_BYTES)?
                .is_some_and(|b| fleet::closes_session(&b, &header.session_id));
            if !seen.ended {
                let closed = crate::session::anchor::close_name(&place.name);
                let key = format!("{}/{closed}/{}", place.prefix, state_file_name(&closed));
                seen.ended = get(cloud, &key, 1)?.is_some();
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
                if get(cloud, &relation, links::MAX_LINK_BODY_BYTES)?.is_some() {
                    out.push(Place::new(p.prefix, p.name));
                }
            }
        }
        Ok(out)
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
        if let Some(unsettled) = &self.unsettled {
            if let Some(why) = unsettled.borrow().get(place) {
                return Err(why.clone());
            }
        }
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
            let state = format!("{prefix}/{name}/{}", state_file_name(name));
            if get(cloud, &state, 1)?.is_some() {
                return Ok(Some(Place::new(prefix, name)));
            }
        }
        for p in near {
            if !fleet::is_workspace_prefix(&p.prefix) {
                continue;
            }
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
}

/// Why the session a record calls `name` couldn't be told.
fn unsettled(name: &str, why: String) -> String {
    format!("which session '{name}' names couldn't be settled: {why}")
}

/// The one of `found`, the sessions called `name`; `Err` when there are more.
fn only(name: &str, mut found: Vec<NameCopy>) -> Result<Option<NameCopy>, String> {
    if found.len() > 1 {
        let at: Vec<&str> = found.iter().map(|c| c.place.prefix.as_str()).collect();
        let why = format!("workspaces {} each hold one", at.join(" and "));
        return Err(unsettled(name, why));
    }
    Ok(found.pop())
}

/// `Err` when `found` isn't the session `id` a link recorded for `name`.
fn check_id(name: &str, found: &NameCopy, id: Option<&str>) -> Result<(), String> {
    if id.is_none_or(|id| id == found.session_id) {
        return Ok(());
    }
    let why = "the one found has another session id than the one the link recorded";
    Err(unsettled(name, why.to_string()))
}

/// The bucket key of the state file of the session at `place`.
fn state_key(place: &Place) -> String {
    format!(
        "{}/{}/{}",
        place.prefix,
        place.name,
        state_file_name(&place.name)
    )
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

/// GET `key`, an object that is usually absent (a supersede marker, a
/// start-copy completion marker), asking for it by listing its exact key
/// first: rust-s3 retries a 404 GET after a one-second sleep, so an absent
/// object costs one listing instead of two GETs and a second. `Ok(None)`
/// when it isn't listed, or was removed between the two.
pub(crate) fn get_if_listed<B: FleetBucket + ?Sized>(
    bucket: &B,
    key: &str,
    max: usize,
) -> Result<Option<Vec<u8>>, String> {
    let listed = bucket
        .fleet_list_within(key, REQUEST_WAIT)
        .map_err(|e| format!("listing {key} in the bucket failed: {e}"))?;
    if !listed.iter().any(|l| l.key == key) {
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
