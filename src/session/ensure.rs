//! `koto session ensure`: land the decision copies the sessions under a path
//! still owe, before `koto session needed` judges the path
//! (DESIGN-teardown-handoff.md, "Ensure").
//!
//! The walk visits the sessions `needed` reads for the path, children
//! before the sessions they report to, and runs a list of steps for each
//! under one deadline. Sessions at one depth are visited side by side, up to
//! [`AT_ONCE`] of them: a visit is a few bucket requests one after another,
//! and a run has to finish every visit before `needed` releases the path, so
//! visits made in turn would never get through a path on a slow bucket.
//!
//! Ahead of the walk, a successor start-copy that `koto init --supersede`
//! left owed is finished ([`finish_start_copies`]).
//!
//! The default steps retry the session's owed copies through the spool
//! routine its next decision command would use ([`RetryOwed`]), then write
//! the copies its records are missing, after one LIST of the receiving
//! session's area ([`WriteMissing`]), and last carry a stopped session's
//! reserved area up to the session responsible for it ([`CarryUp`]). Later
//! steps join the list through [`Step`].
//!
//! Both default steps write to the session [`children::reception`] names as
//! responsible. When the parent is gone and a session further up the chain
//! is responsible, the copy goes there and nothing is written under the
//! gone parent: that is the redirect. An owed copy keeps its bytes and is
//! re-aimed through [`children::Target::reaimed`], which checks the new
//! receiver's name and prefix again. A session from which no session up
//! the chain can be reached is handed to [`on_unreached`], which writes
//! nothing; `needed` keeps the path for its open items, its owed copies and
//! an unchecked mark an earlier run left.
//!
//! A copy is landed only once the session it went to accepts it, by the rule
//! its reader applies ([`children::admit`]): a receiving session that has no
//! record of the child gets a delivery link for it from here.
//!
//! Every write is marked first (a spool under
//! `<koto root>/fleet/owed-copies/<session id>/`), then put create-only, then
//! cleared. Which copies are missing isn't known before the LIST, so ahead
//! of any read of another session the run marks every session that holds a
//! copied record as unchecked ([`unchecked`]), and clears that once the
//! session's missing copies are spooled or found in place. So a run stopped
//! anywhere leaves something `needed` keeps the path for.
//!
//! The deadline covers the bucket too ([`Deadline::bound`]): a request still
//! waiting when it passes is cut off, and none is started after it. A session
//! whose copies weren't checked by then is reported as unread, never as
//! having nothing to copy. A put cut off may still land; it was spooled
//! first and is create-only, so the next run finds it in place.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::decisions::body::DecisionBody;
use crate::decisions::children::read::{self, CopyKey, CopySource, Judge, Voucher};
use crate::decisions::children::{
    self, carry, spool, start_copy, unchecked, Admission, Aim, Deliver, Holder, Prepared, Put,
    Receiving, Reception, Sent, Target, AREA,
};
use crate::decisions::route::Place;
use crate::decisions::store::{self, key_path, Found};
use crate::decisions::{fan_out, is_decision_id, OBJECT_WORKERS};
use crate::session::fleet::{is_workspace_prefix, FleetBucket};
use crate::session::local::LocalBackend;
use crate::session::store_context;
use crate::session::Backend;
use crate::session::SessionBackend;

/// How long one run may spend before it starts no new write and waits on no
/// bucket request. niwa runs `ensure` and then `needed` inside the 10 s a
/// teardown waits; 5 s leaves `needed` the rest. What a run cut off here
/// didn't write stays owed, the run exits 1, and `needed` keeps the path.
pub const RUN_DEADLINE: Duration = Duration::from_secs(5);

/// How many sessions a run works on at once. Each has up to
/// [`OBJECT_WORKERS`] requests of its own in flight.
const AT_ONCE: usize = 16;

/// The reason an owed copy carries when the deadline stopped its put.
const STOPPED: &str = "the run's deadline passed before it was put";

// ===== The clock and the deadline =====

/// Where a run reads the time: the system clock, or a test's.
pub trait Clock: Sync {
    fn now(&self) -> Instant;
}

/// The system's monotonic clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The time past which a run starts no new write and waits on no bucket
/// request.
pub struct Deadline<'c> {
    clock: &'c dyn Clock,
    until: Instant,
}

impl<'c> Deadline<'c> {
    /// `budget` from now on `clock`.
    pub fn new(clock: &'c dyn Clock, budget: Duration) -> Self {
        Deadline {
            clock,
            until: clock.now() + budget,
        }
    }

    pub fn passed(&self) -> bool {
        self.clock.now() >= self.until
    }

    /// End `backend`'s bucket requests at this deadline too, the ones
    /// already waiting included.
    fn bound(&self, backend: &Backend) {
        if let Backend::Cloud(cloud) = backend {
            cloud.end_requests_at(self.until);
        }
    }
}

// ===== The store =====

/// The store operations the copy steps make, so a test can count them and
/// make them fail.
pub(crate) trait CopyStore: Sync {
    /// The object names under `area`, a key under `receiver`'s `ctx/`, read
    /// with one LIST: record ids, and the hash-suffixed names of copies that
    /// moved aside for other bytes.
    fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String>;
    /// Ask `receiver` whether it vouches for `holder`, writing the holder's
    /// delivery link when it is this sender's to write
    /// ([`children::admit`]).
    fn admit(
        &self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String>;
    /// `receiver`'s copies, as its own reader reads them.
    fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String>;
    /// Put `bytes` at `target`, create-only.
    fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String>;
}

/// [`CopyStore`] over the session store a command resolved.
pub(crate) struct BackendStore<'b>(pub &'b Backend);

impl CopyStore for BackendStore<'_> {
    fn list_area(&self, receiver: &Place, area: &str) -> Result<BTreeSet<String>, String> {
        let names = match self.0 {
            Backend::Local(local) => local_area(local, receiver, area)?,
            Backend::Cloud(cloud) => {
                if !is_workspace_prefix(&receiver.prefix) {
                    return Err(format!(
                        "the receiving session '{}' has no workspace prefix",
                        receiver.name
                    ));
                }
                let under = format!("{}/{}/ctx/{area}/", receiver.prefix, receiver.name);
                cloud
                    .fleet_list(&under)?
                    .into_iter()
                    .filter_map(|l| l.key.strip_prefix(&under).map(str::to_string))
                    .collect()
            }
        };
        Ok(names.into_iter().collect())
    }

    fn admit(
        &self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        children::admit(self.0, aim, receiver, holder)
    }

    fn source<'s>(&'s self, receiver: &Place) -> Result<Box<dyn CopySource + 's>, String> {
        read::source_at(self.0, receiver)
    }

    fn put(&self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        children::put_handing_over(self.0, target, bytes)
    }
}

/// The file names under `area` in `receiver`'s local context.
fn local_area(local: &LocalBackend, receiver: &Place, area: &str) -> Result<Vec<String>, String> {
    let dir = key_path(&local.ctx_path(&receiver.name), area);
    match std::fs::read_dir(&dir) {
        Ok(entries) => Ok(entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!(
            "the copies in '{}' can't be listed: {e}",
            receiver.name
        )),
    }
}

/// The record id a copy's object name holds: the name itself, or the part
/// before a `~<hex>` suffix ([`children::suffixed_key`]).
fn record_of(name: &str) -> Option<String> {
    let id = name.split_once('~').map_or(name, |(id, _)| id);
    is_decision_id(id).then(|| id.to_string())
}

/// The area of `receiving.receiver` that holds the copies of the records
/// session `session_id` writes: `koto/children/<C-prefix>/<C>/<D>`.
fn copy_area(receiving: &Receiving, session_id: &str) -> String {
    format!(
        "{AREA}/{}/{}/{session_id}",
        receiving.position.prefix, receiving.position.name
    )
}

pub(crate) fn local_of(backend: &Backend) -> &LocalBackend {
    match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    }
}

// ===== The walk =====

/// What one run did and left.
#[derive(Debug, Default)]
pub struct Report {
    /// The sessions the steps ran for, in the order visited.
    pub visited: Vec<String>,
    /// The keys put, with the same bytes found in place counted as put.
    pub written: Vec<String>,
    /// What is still owed: the session, the key and why.
    pub owed: Vec<(String, String, String)>,
    /// What couldn't be read, prepared or marked: the session and why.
    pub failed: Vec<(String, String)>,
    /// The sessions handed to [`on_unreached`].
    pub unreached: Vec<String>,
    /// The sessions whose copies the run hadn't finished checking when its
    /// deadline passed, so what they owe isn't known.
    pub unread: Vec<String>,
    /// Those of `unread` that were already marked unchecked when the run
    /// began, so no run has finished checking them since they were marked.
    pub stuck: Vec<String>,
    /// Whether the deadline stopped the run.
    pub stopped: bool,
}

impl Report {
    /// Whether everything the run tried landed: the command's exit 0. An
    /// unreached session doesn't count against it ([`on_unreached`]).
    pub fn landed(&self) -> bool {
        self.owed.is_empty() && self.failed.is_empty() && self.unread.is_empty() && !self.stopped
    }

    /// Whether `deadline` has passed, with the run reported as stopped once
    /// it has.
    fn late(&mut self, deadline: &Deadline<'_>) -> bool {
        self.stopped |= deadline.passed();
        self.stopped
    }

    /// Report that `session` couldn't be read because of `why`: as unread
    /// when `deadline` has passed, which is what cut the read off, else as
    /// failed.
    fn not_read(&mut self, deadline: &Deadline<'_>, session: &str, why: String) {
        if self.late(deadline) {
            self.leave_unread(session);
        } else {
            self.failed.push((session.to_string(), why));
        }
    }

    /// Report `session` as unread, once.
    fn leave_unread(&mut self, session: &str) {
        if !self.unread.iter().any(|s| s == session) {
            self.unread.push(session.to_string());
        }
    }

    /// Add what `other`, the report of one session's part of the run, says.
    fn absorb(&mut self, other: Report) {
        self.visited.extend(other.visited);
        self.written.extend(other.written);
        self.owed.extend(other.owed);
        self.failed.extend(other.failed);
        self.unreached.extend(other.unreached);
        for session in &other.unread {
            self.leave_unread(session);
        }
        self.stuck.extend(other.stuck);
        self.stopped |= other.stopped;
    }

    /// The command's stdout: one JSON object of counts and keys.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "visited": self.visited,
            "written": self.written,
            "owed": self.owed.iter().map(|(s, k, _)| serde_json::json!({"session": s, "key": k})).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(s, _)| s).collect::<Vec<_>>(),
            "unreached": self.unreached,
            "unread": self.unread,
            "stuck": self.stuck,
            "stopped": self.stopped,
        })
    }

    /// One stderr line per thing left owed or unread, and one for a run the
    /// deadline stopped, each led by `command`.
    pub fn complain(&self, command: &str) {
        for (s, key, why) in &self.owed {
            eprintln!("koto: {command}: session {s}: the copy at {key} is still owed: {why}");
        }
        for (s, why) in &self.failed {
            eprintln!("koto: {command}: session {s}: {why}");
        }
        if self.stopped {
            eprintln!(
                "koto: {command}: the run stopped at its {} s deadline; what it didn't write \
                 or check stays owed",
                RUN_DEADLINE.as_secs()
            );
        }
        if !self.unread.is_empty() {
            eprintln!(
                "koto: {command}: {} session(s) not checked before the deadline, so what they \
                 owe isn't known: {}",
                self.unread.len(),
                self.unread.join(", ")
            );
        }
        if !self.stuck.is_empty() {
            eprintln!(
                "koto: {command}: stuck on {} session(s) that were already unchecked before \
                 this run; another run may not finish them either unless the bucket answers \
                 faster: {}",
                self.stuck.len(),
                self.stuck.join(", ")
            );
        }
    }

    /// The command's exit code: 0 when everything landed, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        i32::from(!self.landed())
    }
}

/// A session the walk visits, with where its copies go.
pub(crate) struct Visit {
    /// How many of the sessions above it, from its receiving session up, the
    /// run covers. A session is always deeper than the one it reports to.
    depth: usize,
    pub session: String,
    pub session_id: String,
    pub receiving: Receiving,
}

/// What a step has to work with for one session. Every put goes through
/// [`Cx::put`], which refuses once the deadline has passed.
pub(crate) struct Cx<'a> {
    pub backend: &'a Backend,
    pub store: &'a dyn CopyStore,
    pub deadline: &'a Deadline<'a>,
    /// The owner-ended signal, as the command was given it. The copy steps
    /// don't read it; [`CarryUp`] carries a session still running under it.
    pub owner_ended: bool,
    pub report: Report,
}

impl Cx<'_> {
    /// `Err`, with the run reported as stopped, once the deadline passed.
    fn in_time(&mut self) -> Result<(), String> {
        if self.late() {
            return Err(STOPPED.to_string());
        }
        Ok(())
    }

    /// `asked`, with the run reported as stopped when it failed and the
    /// deadline has passed, which may be what cut it off.
    fn noting_cut_off<T>(&mut self, asked: Result<T, String>) -> Result<T, String> {
        if asked.is_err() {
            self.late();
        }
        asked
    }

    /// Whether the deadline has passed; the run is then reported as stopped.
    fn late(&mut self) -> bool {
        self.report.late(self.deadline)
    }

    /// Report that `session` couldn't be read, as [`Report::not_read`] does.
    fn not_read(&mut self, session: &str, why: String) {
        self.report.not_read(self.deadline, session, why);
    }
}

/// The sends of one visit, through the run's store. Once the deadline has
/// passed nothing is asked, linked or put, and the copy stays owed.
impl Deliver for Cx<'_> {
    fn admit(
        &mut self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        self.in_time()?;
        let admitted = self.store.admit(aim, receiver, holder);
        self.noting_cut_off(admitted)
    }

    fn put(&mut self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        self.in_time()?;
        let put = self.store.put(target, bytes);
        let put = self.noting_cut_off(put)?;
        let (Put::Written { key } | Put::Present { key } | Put::Suffixed { key }) = &put;
        self.report.written.push(key.clone());
        Ok(put)
    }
}

/// One thing the walk does for each session it visits. It runs for several
/// sessions at once, never for one and a session it reports to.
pub(crate) trait Step: Sync {
    fn run(&self, cx: &mut Cx<'_>, visit: &Visit);
}

/// Hand `child`, from which no session up its chain can be reached, to
/// the person deciding the teardown: one line on stderr naming it and the
/// sessions climbed through. It writes nothing; `needed` keeps the path for
/// the child's open items, its owed copies and an unchecked mark an earlier
/// run left.
pub fn on_unreached(child: &str, climbed: &[String]) {
    let through = if climbed.is_empty() {
        "none".to_string()
    } else {
        climbed.join(", ")
    };
    eprintln!(
        "koto: ensure: session {child} has no reachable session to copy to \
         (climbed through: {through}); nothing was written for it"
    );
}

/// Visit every one of `sessions` and run `steps` for each, children first,
/// until the deadline passes; the ones it didn't get to are unread. A
/// session from which no session up its chain can be reached is handed to
/// `unreached` instead, once, and visited by no step.
///
/// Every session holding a copied record is marked unchecked first, with
/// local reads only and whatever the deadline says, so one the run never
/// gets to still keeps the path.
///
/// The sessions at one depth are visited side by side, and the next depth
/// starts once they are all done.
pub(crate) fn run(
    backend: &Backend,
    store: &dyn CopyStore,
    sessions: &[String],
    deadline: &Deadline<'_>,
    owner_ended: bool,
    steps: &[&dyn Step],
    unreached: &mut dyn FnMut(&str, &[String]),
) -> Report {
    deadline.bound(backend);
    let mut report = Report::default();
    let fresh = mark_unchecked(backend, sessions, &mut report);
    let visits = order(backend, sessions, &fresh, deadline, &mut report, unreached);
    for depth in visits.chunk_by(|a, b| a.depth == b.depth) {
        let reports = fan_out(depth, AT_ONCE, |visit| {
            let mut cx = Cx {
                backend,
                store,
                deadline,
                owner_ended,
                report: Report::default(),
            };
            if cx.late() {
                cx.report.leave_unread(&visit.session);
                return cx.report;
            }
            cx.report.visited.push(visit.session.clone());
            for step in steps {
                step.run(&mut cx, visit);
            }
            cx.report
        });
        for one in reports {
            report.absorb(one);
        }
    }
    report.stuck = report
        .unread
        .iter()
        .filter(|s| !fresh.contains(*s))
        .filter(|s| unchecked::is_marked(local_of(backend), s).unwrap_or(false))
        .cloned()
        .collect();
    report
}

/// [`finish_start_copies`], then [`run`] with the default steps, over the
/// command's store.
pub(crate) fn ensure(
    backend: &Backend,
    sessions: &[String],
    deadline: &Deadline<'_>,
    owner_ended: bool,
) -> Report {
    let store = BackendStore(backend);
    let mut report = finish_start_copies(backend, &store, sessions, deadline, owner_ended);
    report.absorb(run(
        backend,
        &store,
        sessions,
        deadline,
        owner_ended,
        &[&RetryOwed, &WriteMissing, &CarryUp],
        &mut |child, climbed| on_unreached(child, climbed),
    ));
    report
}

/// What the command does for `sessions`, the ones of this process's store,
/// before it refuses a path that also holds another store's: mark them
/// unchecked as [`run`] does, and put nothing. `needed` then keeps the path
/// for what the refused run never checked. A mark this call made on a session
/// with nowhere to send a copy is cleared, as in a full run. `deadline`
/// ends it as it ends a full run.
pub(crate) fn mark_refused(
    backend: &Backend,
    sessions: &[String],
    deadline: &Deadline<'_>,
) -> Report {
    deadline.bound(backend);
    let mut report = Report::default();
    let fresh = mark_unchecked(backend, sessions, &mut report);
    order(
        backend,
        sessions,
        &fresh,
        deadline,
        &mut report,
        &mut |child, climbed| on_unreached(child, climbed),
    );
    report
}

/// The missing-copy step alone, for one session:
/// `koto decisions backfill-copies`.
pub(crate) fn backfill_copies(
    backend: &Backend,
    store: &dyn CopyStore,
    session: &str,
    deadline: &Deadline<'_>,
) -> Report {
    run(
        backend,
        store,
        &[session.to_string()],
        deadline,
        false,
        &[&WriteMissing],
        &mut |child, climbed| on_unreached(child, climbed),
    )
}

/// Mark each of `sessions` that holds a copied record, or whose records
/// can't be listed, as unchecked. Returns the ones this run marked, leaving
/// out those an earlier run had.
fn mark_unchecked(backend: &Backend, sessions: &[String], report: &mut Report) -> BTreeSet<String> {
    let mut fresh = BTreeSet::new();
    for s in sessions {
        let listing = store::list_with(backend, s, false);
        if listing.problem.is_none() && !listing.found.iter().any(is_copied) {
            continue;
        }
        match unchecked::mark(local_of(backend), s) {
            Ok(true) => {
                fresh.insert(s.clone());
            }
            Ok(false) => {}
            Err(e) => report.failed.push((s.clone(), e)),
        }
    }
    fresh
}

/// Clear `session`'s unchecked mark, reporting one that won't go.
fn clear_unchecked(backend: &Backend, session: &str, report: &mut Report) {
    if let Err(e) = unchecked::clear(local_of(backend), session) {
        report.failed.push((session.to_string(), e));
    }
}

/// The sessions to visit, children first. A session's depth is how many
/// of the sessions above it, from its receiving session up, are in the set;
/// deeper sessions go first, then by name.
///
/// A session with nothing to land loses its unchecked mark here. One whose
/// chain is gone loses it only when this run made it (`fresh`) and its
/// records could be listed: a mark an earlier run left may mean its copies
/// were never checked while there was a session to copy them to, so it
/// stays, and only a person's force or a session that adopts the child
/// releases the path.
///
/// Finding the session responsible may ask the bucket, so the deadline
/// counts here too: a session it got to first keeps its mark and is unread.
fn order(
    backend: &Backend,
    sessions: &[String],
    fresh: &BTreeSet<String>,
    deadline: &Deadline<'_>,
    report: &mut Report,
    unreached: &mut dyn FnMut(&str, &[String]),
) -> Vec<Visit> {
    let set: BTreeSet<&str> = sessions.iter().map(String::as_str).collect();
    let placed = fan_out(sessions, AT_ONCE, |s| {
        let mut own = Report::default();
        let place = place(backend, s, &set, fresh.contains(s), deadline, &mut own);
        (own, place)
    });
    let mut visits = Vec::new();
    for (s, (own, place)) in sessions.iter().zip(placed) {
        report.absorb(own);
        match place {
            // A receiver whose header records another store isn't written:
            // the copy would land in a store that isn't its own. The session
            // goes to `failed` and the run exits 1.
            Placed::Visit(visit) => match receiver_mismatch(backend, &visit.receiving.receiver) {
                Some(why) => report.not_read(deadline, s, why),
                None => visits.push(visit),
            },
            Placed::Unreached { climbed } => {
                unreached(s, &climbed);
                report.unreached.push(s.clone());
            }
            Placed::Nowhere => {}
        }
    }
    visits.sort_by(|a, b| {
        b.depth
            .cmp(&a.depth)
            .then_with(|| a.session.cmp(&b.session))
    });
    visits
}

/// What [`order`] does with a session.
enum Placed {
    Visit(Visit),
    /// It holds what a copy would carry, and no session up its chain can be
    /// reached.
    Unreached {
        climbed: Vec<String>,
    },
    /// It has nothing to land, or `report` says why it isn't visited.
    Nowhere,
}

/// [`order`] for `session` alone. `set` is every session of the run, and
/// `fresh` whether this run marked it.
fn place(
    backend: &Backend,
    session: &str,
    set: &BTreeSet<&str>,
    fresh: bool,
    deadline: &Deadline<'_>,
    report: &mut Report,
) -> Placed {
    if report.late(deadline) {
        report.leave_unread(session);
        return Placed::Nowhere;
    }
    match children::reception(backend, session) {
        Err(e) => report.not_read(
            deadline,
            session,
            format!("the session responsible for it can't be read: {e}"),
        ),
        // A session that reports to no one (nothing to climb) has no
        // copies to land; only a child whose chain is gone, and that
        // holds a record a copy would carry, is handed on.
        Ok(Reception::Unplaced) => clear_unchecked(backend, session, report),
        Ok(Reception::Unreached { climbed }) if climbed.is_empty() => {
            clear_unchecked(backend, session, report);
        }
        Ok(Reception::Unreached { climbed }) => {
            let holds = holds_copies(backend, session);
            if fresh && holds.is_ok() {
                clear_unchecked(backend, session, report);
            }
            let holds = holds.unwrap_or_else(|e| {
                report.not_read(deadline, session, e);
                true
            });
            if holds {
                return Placed::Unreached { climbed };
            }
        }
        Ok(Reception::Receiving(receiving)) => match children::session_id_of(backend, session) {
            Ok(session_id) => {
                return Placed::Visit(Visit {
                    depth: receiving
                        .owner_chain
                        .iter()
                        .filter(|h| set.contains(h.name.as_str()))
                        .count(),
                    session: session.to_string(),
                    session_id,
                    receiving,
                })
            }
            Err(e) => report.not_read(deadline, session, e),
        },
    }
    Placed::Nowhere
}

/// Why `receiver` can't take copies from this process: its header, as this
/// host holds it, records a store other than the one this process resolved
/// ([`store_context::check_session_dir`]). `None` when it can.
fn receiver_mismatch(backend: &Backend, receiver: &Place) -> Option<String> {
    store_context::check_session_dir(&backend.session_dir(&receiver.name), &receiver.name)
        .err()
        .map(|m| {
            format!(
                "the receiving session '{}' belongs to another session store: {m}",
                receiver.name
            )
        })
}

/// Whether `session` owes a copy or holds a record in an area that is
/// copied: what an unreached child would have had copied. A session whose
/// id can't be read counts as holding one, so it is reported. `Err` when
/// its decisions can't all be listed and none of those listed is one. This
/// is wider than what `needed` keeps the path for: an owed copy, an open
/// item or an unchecked mark an earlier run left keeps it, a settled record
/// with no copy doesn't by itself.
fn holds_copies(backend: &Backend, session: &str) -> Result<bool, String> {
    match children::session_id_of(backend, session) {
        Ok(sid) if !spool::list(local_of(backend), &sid).is_empty() => return Ok(true),
        Ok(_) => {}
        Err(_) => return Ok(true),
    }
    let listing = store::list(backend, session);
    if listing.found.iter().any(is_copied) {
        return Ok(true);
    }
    match listing.problem {
        Some(problem) => Err(format!("its decisions can't be listed: {problem}")),
        None => Ok(false),
    }
}

/// Whether `found` is a record the record-time writer copies: a decision id
/// in an area that is copied.
fn is_copied(found: &Found) -> bool {
    children::area_of_root(&children::area_root(&found.area)).is_some()
        && is_decision_id(&found.name)
}

// ===== The default steps =====

/// Finish the successor start-copies `koto init --supersede` left owed among
/// `sessions` ([`start_copy::finish_with`]), before the walk.
///
/// This is a pass of its own rather than a [`Step`] because the walk visits
/// only sessions that report to someone, and a successor is often a
/// top-level coordinator that reports to no one. It runs ahead of the walk,
/// so the copies the predecessor held are in the successor before the steps
/// judge the successor's records and carry its area up. A session with no
/// owed mark costs one `stat`. Its puts go through `store` and the run's
/// deadline like every other put; an entry not copied stays owed and the
/// run exits 1, and a mark it couldn't act on is a failure.
pub(crate) fn finish_start_copies(
    backend: &Backend,
    store: &dyn CopyStore,
    sessions: &[String],
    deadline: &Deadline<'_>,
    owner_ended: bool,
) -> Report {
    deadline.bound(backend);
    let mut owed: Vec<&String> = sessions
        .iter()
        .filter(|s| start_copy::has_mark(local_of(backend), s))
        .collect();
    let mut report = Report::default();
    // A successor whose predecessor's own start-copy is owed waits for it
    // (`StartCopyError::Waiting`). The copies run side by side, so one
    // waiting on a copy this pass finished is run again, in rounds, while a
    // round finishes something: a line of runs each owing its copy is
    // finished in one pass, oldest first.
    for round in 0..crate::session::links::MAX_SUPERSEDE_HOPS {
        let outcomes = fan_out(&owed, AT_ONCE, |s| {
            let mut cx = Cx {
                backend,
                store,
                deadline,
                owner_ended,
                report: Report::default(),
            };
            if cx.late() {
                cx.report.leave_unread(s);
                return (cx.report, None, false);
            }
            let mut waiting = None;
            let mut finished = false;
            match start_copy::finish_with(backend, s, &mut cx, &|| deadline.passed()) {
                Ok(_) => finished = true,
                Err(start_copy::StartCopyError::Incomplete { failed }) => {
                    for (key, why) in failed {
                        cx.report.owed.push((s.to_string(), key, why));
                    }
                    cx.late();
                }
                Err(start_copy::StartCopyError::Waiting(why)) => waiting = Some(why),
                Err(e) => cx.not_read(s, format!("its start-copy isn't finished: {e}")),
            }
            (cx.report, waiting, finished)
        });
        let mut waiting: Vec<(&String, String)> = Vec::new();
        let mut progressed = false;
        for (s, (one, wait, finished)) in owed.iter().zip(outcomes) {
            report.absorb(one);
            progressed |= finished;
            if let Some(why) = wait {
                waiting.push((*s, why));
            }
        }
        let last = round + 1 == crate::session::links::MAX_SUPERSEDE_HOPS;
        if waiting.is_empty() || !progressed || last || deadline.passed() {
            for (s, why) in waiting {
                report.not_read(deadline, s, format!("its start-copy isn't finished: {why}"));
            }
            break;
        }
        owed = waiting.into_iter().map(|(s, _)| s).collect();
    }
    report
}

/// Retry the session's owed copies, under its lock once its records are
/// repaired, as its next decision command would: a spool whose record
/// never committed is discarded, and one re-aimed at the session now
/// responsible keeps its bytes. A copy the receiving session refuses isn't
/// reported here: the session is marked unchecked, and [`WriteMissing`]
/// judges the record next.
pub(crate) struct RetryOwed;

impl Step for RetryOwed {
    fn run(&self, cx: &mut Cx<'_>, visit: &Visit) {
        let backend = cx.backend;
        let (s, sid) = (visit.session.as_str(), visit.session_id.as_str());
        if spool::list(local_of(backend), sid).is_empty() {
            return;
        }
        let retried = store::under_lock_repaired(backend, s, || {
            children::retry_spooled_with(backend, s, sid, cx)
        });
        match retried {
            Ok(retried) => {
                for (key, why) in retried.owed {
                    cx.report.owed.push((s.to_string(), key, why));
                }
            }
            Err(e) => cx.not_read(s, e.message),
        }
    }
}

/// Carry a stopped session's reserved area up to the session responsible
/// for it ([`carry::carry_up`]): each entry the target doesn't hold yet is
/// put there as a carried envelope, and the mark advances to what it holds.
/// It runs after the copy steps, and a session's children are visited
/// before it, so their copies are in its area by then. A session still
/// running is passed over unless the owner ended; a top-level one writes
/// nothing. An entry not carried stays owed, and the run exits 1.
pub(crate) struct CarryUp;

impl Step for CarryUp {
    fn run(&self, cx: &mut Cx<'_>, visit: &Visit) {
        let (backend, deadline) = (cx.backend, cx.deadline);
        let s = visit.session.as_str();
        if !cx.owner_ended && !carry::stopped(backend, s) {
            return;
        }
        if cx.late() {
            cx.report.leave_unread(s);
            return;
        }
        match carry::carry_up(backend, s, cx, &|| deadline.passed()) {
            Ok(carried) => {
                for (key, why) in carried.failed() {
                    cx.report
                        .owed
                        .push((s.to_string(), key.clone(), why.clone()));
                }
                cx.late();
            }
            Err(e) => cx.not_read(s, e),
        }
    }
}

/// Write the copies the session's records are missing in its receiving
/// session: one LIST of the area they go in, then for each record with no
/// copy there and none owed, the copy the record-time writer builds,
/// marked under the session's lock and put once the lock is released. It
/// covers records written before copies existed, and records written while
/// no session was responsible. The session's unchecked mark goes once each
/// of its records has its copy there or spooled, and stays when the LIST or
/// the lock failed, the deadline passed, or a record couldn't be read or
/// spooled.
///
/// A copy counts as there only when the receiving session accepts it. So
/// the session is admitted first ([`children::admit`]), which writes its
/// delivery link when nothing vouches for it yet. When the receiving
/// session's own pointer names it, its listed copies are taken as they are;
/// when only its link does, each is judged by the reader's rule, and a
/// record whose copy isn't accepted gets a new one at the hash-suffixed key.
/// A session that can't be admitted keeps its mark and fails the run.
///
/// A writer that puts a record's copy between the LIST and the put leaves
/// two copies of one record, the second at its hash-suffixed key: the
/// bundle's write time differs. Nothing is lost or overwritten.
pub(crate) struct WriteMissing;

impl Step for WriteMissing {
    fn run(&self, cx: &mut Cx<'_>, visit: &Visit) {
        let backend = cx.backend;
        let s = visit.session.as_str();
        if cx.late() {
            cx.report.leave_unread(s);
            return;
        }
        let held = match held_copies(cx, visit) {
            Ok(held) => held,
            Err(e) => {
                cx.not_read(s, e);
                return;
            }
        };
        // Cleared under the same lock, so a copy refused meanwhile, which
        // marks the session under it, isn't forgotten.
        let locked = store::under_lock_repaired(backend, s, || {
            let (marked, all) = mark_missing(cx, visit, &held);
            if all {
                clear_unchecked(backend, s, &mut cx.report);
            }
            marked
        });
        let marked = match locked {
            Ok(marked) => marked,
            Err(e) => {
                cx.not_read(s, e.message);
                return;
            }
        };
        let sent = children::send_all_after_lock_with(backend, s, &marked, cx);
        for (prepared, sent) in marked.iter().zip(sent) {
            let key = prepared.target.key();
            match sent {
                Ok(Sent::Delivered(_)) => {}
                Ok(Sent::Refused(why)) => cx
                    .report
                    .failed
                    .push((s.to_string(), not_accepted(visit, key, &why))),
                Err(why) => cx.report.owed.push((s.to_string(), key.to_string(), why)),
            }
        }
    }
}

/// The failure line for what the visit's receiving session refuses.
fn not_accepted(visit: &Visit, what: &str, why: &str) -> String {
    format!(
        "{what} isn't accepted by the session responsible for it, '{}': {why}",
        visit.receiving.receiver.name
    )
}

/// The visit's records whose copy its receiving session already holds and
/// accepts, after one LIST of the area they go in. `Err` when that can't be
/// told, so nothing may be taken as held: a read failed, the session can't
/// be admitted, or the deadline passed.
fn held_copies(cx: &mut Cx<'_>, visit: &Visit) -> Result<BTreeSet<String>, String> {
    let (store, receiver) = (cx.store, &visit.receiving.receiver);
    let area = copy_area(&visit.receiving, &visit.session_id);
    let names = store.list_area(receiver, &area)?;
    let records = store::list_with(cx.backend, &visit.session, false);
    if records.problem.is_none() && !records.found.iter().any(is_copied) {
        return Ok(BTreeSet::new());
    }
    let position = &visit.receiving.position;
    let aim = Aim {
        receiver: receiver.clone(),
        position: Some(position.clone()),
    };
    match cx.admit(Some(&aim), receiver, position)? {
        Admission::Refused(why) => return Err(not_accepted(visit, "the session", &why)),
        Admission::Accepted(Voucher::Pointer) => {
            let mut held: BTreeSet<String> = names.iter().filter_map(|n| record_of(n)).collect();
            held.extend(held_under_predecessors(cx, visit)?);
            return Ok(held);
        }
        Admission::Accepted(Voucher::Link) => {}
    }
    // One read per copy, so the copies are shared out among the workers, each
    // with a judge of its own.
    let names: Vec<&String> = names.iter().collect();
    let shares: Vec<&[&String]> = names
        .chunks(names.len().div_ceil(OBJECT_WORKERS).max(1))
        .collect();
    let deadline = cx.deadline;
    let judged = fan_out(&shares, OBJECT_WORKERS, |share| {
        let source = store.source(receiver)?;
        let judge = Judge::new(source.as_ref());
        let mut held = BTreeSet::new();
        for name in *share {
            let Some(record) = record_of(name).filter(|r| !held.contains(r)) else {
                continue;
            };
            let Ok(key) = CopyKey::parse(&format!("{area}/{name}")) else {
                continue;
            };
            if deadline.passed() {
                return Err(STOPPED.to_string());
            }
            if judge
                .holds(&key)
                .map_err(|e| format!("its copy {name} can't be checked: {e}"))?
            {
                held.insert(record);
            }
        }
        Ok(held)
    });
    let mut held = BTreeSet::new();
    for share in judged {
        held.extend(share?);
    }
    held.extend(held_under_predecessors(cx, visit)?);
    Ok(held)
}

/// The visit's records its receiving session already holds nested under a
/// run it superseded: an accepted carried envelope at
/// `koto/children/<P-prefix>/<P>/<P-sid>/carried/<D>/<record>`.
///
/// A successor's start-copy moves the predecessor's copies there, and once
/// the predecessor is handed over the successor is responsible for the
/// child too. Without this, the copies under the child's own position would
/// read as missing and be written a second time, so the successor would
/// hold every record twice. Each predecessor's area is read with one LIST
/// and judged by the reader's rule, so only an envelope the successor
/// vouches for (through the link the start-copy writes) counts. A
/// predecessor whose id or prefix can't be read is passed over: the copy is
/// then written again, which loses nothing.
fn held_under_predecessors(cx: &Cx<'_>, visit: &Visit) -> Result<BTreeSet<String>, String> {
    let (store, backend, receiver) = (cx.store, cx.backend, &visit.receiving.receiver);
    let mut held = BTreeSet::new();
    let preds = crate::decisions::chain::run_predecessors_placed(local_of(backend), &receiver.name);
    if preds.is_empty() {
        return Ok(held);
    }
    let reads = crate::decisions::route::StoreReads::new(backend);
    let source = store.source(receiver)?;
    let judge = Judge::new(source.as_ref());
    for (pred, recorded) in preds {
        // The start-copy nests a predecessor's copies under the prefix it
        // was pulled from, which the continues link records, so that is the
        // one looked under. A link recording none (`null` under the local
        // backend, where the store's own prefix is the one used) or one that
        // can't be read leaves the predecessor's home prefix: no other record
        // of where it lived is kept.
        let place = match recorded {
            Some(prefix) => Place::new(prefix, pred.clone()),
            None => reads.local_place(&pred),
        };
        let (Some(prefix), Ok(pred_sid)) = (
            children::hex_prefix(backend, &place),
            children::session_id_of(backend, &pred),
        ) else {
            continue;
        };
        let area = format!(
            "{AREA}/{prefix}/{pred}/{pred_sid}/{}/{}",
            children::CARRIED,
            visit.session_id
        );
        for name in store.list_area(receiver, &area)? {
            let Some(record) = record_of(&name).filter(|r| !held.contains(r)) else {
                continue;
            };
            let Ok(key) = CopyKey::parse(&format!("{area}/{name}")) else {
                continue;
            };
            if cx.deadline.passed() {
                return Err(STOPPED.to_string());
            }
            if judge
                .holds(&key)
                .map_err(|e| format!("its copy {area}/{name} can't be checked: {e}"))?
            {
                held.insert(record);
            }
        }
    }
    Ok(held)
}

/// Mark the copy of each of the visit's records that `held` and the spool
/// lack: build it as the record-time writer does, then spool them all
/// before any is put. Run under the session's lock. Returns what it marked,
/// and whether every copied record now has its copy held or spooled; what
/// stopped one that hasn't is in the report.
fn mark_missing(cx: &mut Cx<'_>, visit: &Visit, held: &BTreeSet<String>) -> (Vec<Prepared>, bool) {
    let backend = cx.backend;
    let s = visit.session.as_str();
    let owed: BTreeSet<String> = spool::list(local_of(backend), &visit.session_id)
        .into_iter()
        .collect();
    let listing = store::list(backend, s);
    let mut all = true;
    if let Some(problem) = &listing.problem {
        all = false;
        cx.not_read(s, format!("its decisions can't be listed: {problem}"));
    }
    let mut built = Vec::new();
    for found in &listing.found {
        if !is_copied(found) || held.contains(&found.name) || owed.contains(&found.name) {
            continue;
        }
        // Before the bytes are looked at: the deadline may be why they
        // weren't read.
        if cx.late() {
            all = false;
            cx.report.leave_unread(s);
            break;
        }
        let read = match &found.bytes {
            Some(Ok(bytes)) => serde_json::from_slice::<DecisionBody>(bytes)
                .map(|body| (body, bytes))
                .map_err(|e| e.to_string()),
            Some(Err(e)) => Err(e.clone()),
            None => Err("its bytes weren't read".to_string()),
        };
        let (body, bytes) = match read {
            Ok(read) => read,
            Err(e) => {
                all = false;
                cx.report.failed.push((
                    s.to_string(),
                    format!("record {} can't be read to copy it: {e}", found.name),
                ));
                continue;
            }
        };
        match children::prepare(
            backend,
            s,
            &found.area,
            &body,
            bytes,
            None,
            &visit.receiving,
        ) {
            Ok(p) => built.push(p),
            Err(e) => {
                all = false;
                cx.report.failed.push(refused(s, &found.name, e));
            }
        }
    }
    let spooled = children::spool_all_prepared(backend, s, &built);
    let mut marked = Vec::new();
    for (prepared, spooled) in built.into_iter().zip(spooled) {
        match spooled {
            Ok(()) => marked.push(prepared),
            Err(e) => {
                all = false;
                let record = prepared.target.key().rsplit('/').next().unwrap_or_default();
                cx.report.failed.push(refused(s, record, e));
            }
        }
    }
    (marked, all)
}

/// A copy the step couldn't mark, as a failure line for `session`.
fn refused(session: &str, record: &str, e: crate::decisions::DecisionError) -> (String, String) {
    (
        session.to_string(),
        format!("record {record}'s copy: {}", e.message),
    )
}

#[cfg(test)]
mod tests;
