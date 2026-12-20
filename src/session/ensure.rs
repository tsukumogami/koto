//! `koto session ensure`: land the decision copies the sessions under a path
//! still owe, before `koto session needed` judges the path
//! (DESIGN-teardown-handoff.md, "Ensure").
//!
//! The walk visits the sessions `needed` reads for the path, children
//! before the sessions they report to, and runs a list of steps for each
//! under one deadline. The default steps retry the session's owed copies through the
//! spool routine its next decision command would use ([`RetryOwed`]), then
//! write the copies its records are missing, after one LIST of the receiving
//! session's area ([`WriteMissing`]). Later steps (a start-copy mark, the
//! carry-up of a holder's area) join the list through [`Step`].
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
    self, spool, unchecked, Admission, Aim, Deliver, Holder, Prepared, Put, Receiving, Reception,
    Sent, Target, AREA,
};
use crate::decisions::is_decision_id;
use crate::decisions::route::Place;
use crate::decisions::store::{self, key_path, Found};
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

/// The reason an owed copy carries when the deadline stopped its put.
const STOPPED: &str = "the run's deadline passed before it was put";

// ===== The clock and the deadline =====

/// Where a run reads the time: the system clock, or a test's.
pub trait Clock {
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
pub(crate) trait CopyStore {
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
        children::put_copy(self.0, target, bytes, None)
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

    /// The command's stdout: one JSON object of counts and keys.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "visited": self.visited,
            "written": self.written,
            "owed": self.owed.iter().map(|(s, k, _)| serde_json::json!({"session": s, "key": k})).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(s, _)| s).collect::<Vec<_>>(),
            "unreached": self.unreached,
            "unread": self.unread,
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
    }

    /// The command's exit code: 0 when everything landed, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        i32::from(!self.landed())
    }
}

/// A session the walk visits, with where its copies go.
pub(crate) struct Visit {
    pub session: String,
    pub session_id: String,
    pub receiving: Receiving,
}

/// What a step has to work with. Every put goes through [`Cx::put`], which
/// refuses once the deadline has passed.
pub(crate) struct Cx<'a> {
    pub backend: &'a Backend,
    pub store: &'a dyn CopyStore,
    pub deadline: &'a Deadline<'a>,
    /// The owner-ended signal, as the command was given it. The copy steps
    /// don't read it; the carry-up step treats a running raiser as released
    /// under it.
    #[allow(dead_code)]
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

/// The sends of one run, through its store. Once the deadline has passed
/// nothing is asked, linked or put, and the copy stays owed.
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

/// One thing the walk does for each session it visits.
pub(crate) trait Step {
    fn run(&mut self, cx: &mut Cx<'_>, visit: &Visit);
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
pub(crate) fn run(
    backend: &Backend,
    store: &dyn CopyStore,
    sessions: &[String],
    deadline: &Deadline<'_>,
    owner_ended: bool,
    steps: &mut [&mut dyn Step],
    unreached: &mut dyn FnMut(&str, &[String]),
) -> Report {
    deadline.bound(backend);
    let mut cx = Cx {
        backend,
        store,
        deadline,
        owner_ended,
        report: Report::default(),
    };
    let fresh = mark_unchecked(backend, sessions, &mut cx.report);
    let visits = order(
        backend,
        sessions,
        &fresh,
        deadline,
        &mut cx.report,
        unreached,
    );
    for visit in &visits {
        if cx.late() {
            cx.report.leave_unread(&visit.session);
            continue;
        }
        cx.report.visited.push(visit.session.clone());
        for step in steps.iter_mut() {
            step.run(&mut cx, visit);
        }
    }
    cx.report
}

/// [`run`] with the default steps over the command's store.
pub(crate) fn ensure(
    backend: &Backend,
    sessions: &[String],
    deadline: &Deadline<'_>,
    owner_ended: bool,
) -> Report {
    run(
        backend,
        &BackendStore(backend),
        sessions,
        deadline,
        owner_ended,
        &mut [&mut RetryOwed, &mut WriteMissing],
        &mut |child, climbed| on_unreached(child, climbed),
    )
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
        &mut [&mut WriteMissing],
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
    let mut visits: Vec<(usize, Visit)> = Vec::new();
    for s in sessions {
        if report.late(deadline) {
            report.leave_unread(s);
            continue;
        }
        match children::reception(backend, s) {
            Err(e) => report.not_read(
                deadline,
                s,
                format!("the session responsible for it can't be read: {e}"),
            ),
            // A session that reports to no one (nothing to climb) has no
            // copies to land; only a child whose chain is gone, and that
            // holds a record a copy would carry, is handed on.
            Ok(Reception::Unplaced) => clear_unchecked(backend, s, report),
            Ok(Reception::Unreached { climbed }) if climbed.is_empty() => {
                clear_unchecked(backend, s, report);
            }
            Ok(Reception::Unreached { climbed }) => {
                let holds = holds_copies(backend, s);
                if fresh.contains(s) && holds.is_ok() {
                    clear_unchecked(backend, s, report);
                }
                let holds = holds.unwrap_or_else(|e| {
                    report.not_read(deadline, s, e);
                    true
                });
                if holds {
                    unreached(s, &climbed);
                    report.unreached.push(s.clone());
                }
            }
            // A receiver whose header records another store isn't written:
            // the copy would land in a store that isn't its own. The session
            // goes to `failed` and the run exits 1.
            Ok(Reception::Receiving(receiving)) => {
                match receiver_mismatch(backend, &receiving.receiver)
                    .map_or_else(|| children::session_id_of(backend, s), Err)
                {
                    Ok(session_id) => {
                        let depth = receiving
                            .owner_chain
                            .iter()
                            .filter(|h| set.contains(h.name.as_str()))
                            .count();
                        visits.push((
                            depth,
                            Visit {
                                session: s.clone(),
                                session_id,
                                receiving,
                            },
                        ));
                    }
                    Err(e) => report.not_read(deadline, s, e),
                }
            }
        }
    }
    visits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.session.cmp(&b.1.session)));
    visits.into_iter().map(|(_, v)| v).collect()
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

/// Retry the session's owed copies, under its lock once its records are
/// repaired, as its next decision command would: a spool whose record
/// never committed is discarded, and one re-aimed at the session now
/// responsible keeps its bytes. A copy the receiving session refuses isn't
/// reported here: the session is marked unchecked, and [`WriteMissing`]
/// judges the record next.
pub(crate) struct RetryOwed;

impl Step for RetryOwed {
    fn run(&mut self, cx: &mut Cx<'_>, visit: &Visit) {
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
    fn run(&mut self, cx: &mut Cx<'_>, visit: &Visit) {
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
            return Ok(names.iter().filter_map(|n| record_of(n)).collect())
        }
        Admission::Accepted(Voucher::Link) => {}
    }
    let source = store.source(receiver)?;
    let judge = Judge::new(source.as_ref());
    let mut held = BTreeSet::new();
    for name in &names {
        let Some(record) = record_of(name).filter(|r| !held.contains(r)) else {
            continue;
        };
        let Ok(key) = CopyKey::parse(&format!("{area}/{name}")) else {
            continue;
        };
        cx.in_time()?;
        if judge
            .holds(&key)
            .map_err(|e| format!("its copy {name} can't be checked: {e}"))?
        {
            held.insert(record);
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
