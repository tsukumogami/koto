//! Questions: the open reads, the report on `koto next`, and the one
//! read-time resolution every read and every writer applies.
//!
//! A question is an `escalate` decision with a typed recipient. Its
//! identity is the raising session's id with the decision's id, never the
//! session's name, so a later session that reuses the name raises
//! different questions. Every entry aimed at a question (an `answer` with
//! outcome `answered`, `settled` or `withdrawn`, or a `readdress`) is
//! recorded in the session it was given in, filed under that session's
//! `koto/aimed/<raiser's session id>/`; a settle or a withdrawal is given
//! in the raiser, so it sits in the raiser's own aimed area.
//!
//! Nothing records a question as closed. [`resolve`] works it out on every
//! read, in this order:
//!
//! 1. The addressee history: the recipient the question was raised with,
//!    then one per pass-up that moves it (the causal walk [`addressees`]
//!    describes), where a pass-up to a session or anchor must also name
//!    the dispatcher it recorded when it was written. A pass-up left out
//!    reads not counted.
//! 2. The closing entries, each judged against the addressee the question
//!    has now: a verified person answer always counts; a session's
//!    `answered` answer counts only from the session or anchor the
//!    question waits on, or a session continuing it, and never while it
//!    waits on a person; a `withdrawn` or `settled` entry counts only from
//!    the raiser or a session continuing it, by a decider that isn't a
//!    person, a withdrawal with a reason and a settle with the evidence
//!    its question needs. An entry that doesn't count is still returned,
//!    with the reason.
//! 3. The entry in effect: among counted verified person answers, the one
//!    no other cites, the later in time when several are uncited; with
//!    none, the earliest counted entry by time, then the recording
//!    session's name, then id.
//! 4. Open: a question in effect with no entry in effect.
//!
//! Every read looks only at the local store, the way [`Index::scan`] does
//! with `remote` unset: no lock, no pull, no bucket listing, no write.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::body::{DecisionBody, RaisedIn, Recipient, Target};
use super::chain;
use super::children::orphaned::{self, HeldCopies};
use super::read::{self, Entry};
use super::standing::{self, Index, QuestionIndex};
use super::FORMAT_VERSION;
use crate::home_id::HomeId;
use crate::session::Backend;

/// Set in a test to have `report` say on stderr when it scans the store.
pub const SCAN_PROBE_ENV: &str = "KOTO_TEST_QUESTIONS_SCAN_PROBE";

/// The most open questions one raising session, with the sessions it
/// continues, holds waiting on a person, across every handle.
pub const PERSON_LIMIT: usize = 20;

pub use koto_session_reader::decisions::questions::{
    addressed_to, addressees, adopted_closed, adopted_from, counts_as_person, counts_as_person_in,
    counts_as_question, destination_kept, destination_ok, gone_question_answer, history_labels,
    identity, is_lifecycle, is_program_answer, is_question, label, label_of, lifecycle_rule,
    may_pass, meaning_of, need_kind_anomaly, need_kind_of, need_of, options_of, person_handle,
    person_in_effect, question_of, raised_by, reasons, recipient_of, resolve, same_ask,
    sequence_of, settle_basis, settled, settled_by, standing_kind, unsettleable, waits_on_session,
    writer_of, Anomaly, Judged, NeedOption, QuestionHost, RaiserTree, Resolution, Runs, SettledBy,
    Takeovers, ROUTED_ON_TREE, STOOD_FOR,
};
pub(crate) use koto_session_reader::decisions::questions::{order_key, same, subject_str};

/// koto's host reads for the question rules: its run chain, its
/// host-local verified notes, and the raiser's place on the fleet tree.
impl QuestionHost for Backend {
    /// The run chain, then every name the session's header absorbed: a
    /// session a replace folded in is one the session stands for.
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        let mut out = chain::run_predecessors(self, session);
        for (name, _) in super::read::absorbed_pairs(self, session) {
            if name != session && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    fn takeovers(&self) -> Takeovers {
        let local = match self {
            Backend::Local(l) => l,
            Backend::Cloud(c) => c.local(),
        };
        chain::takeovers(local, &read::local_sessions(self)).1
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        standing::verified_in(self, holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        super::attest::verdict(self, body, question).verified()
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        use super::route::TreeReads;
        let reads = super::route::StoreReads::new(self);
        let start = reads.locate(raiser, &[]).ok().flatten()?;
        tree_at(&reads, &start)
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        use super::route::TreeReads;
        let reads = super::route::StoreReads::new(self);
        match reads.locate(raiser, &[]) {
            Ok(Some(start)) => in_tree_at(&reads, &start, name),
            _ => false,
        }
    }
}

/// koto's host reads over a listing of the local store the caller already
/// made: the takeovers are worked out from it, when a rule first needs
/// them, rather than from a second listing (koto#1007).
pub struct Listed<'a> {
    pub backend: &'a Backend,
    pub sessions: &'a [String],
}

impl QuestionHost for Listed<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        self.backend.run_predecessors(session)
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        self.backend.verified_in(holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        self.backend.attestation_verified(body, question)
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        self.backend.raiser_tree(raiser)
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        self.backend.in_raiser_tree(raiser, name)
    }

    fn takeovers(&self) -> Takeovers {
        let local = match self.backend {
            Backend::Local(l) => l,
            Backend::Cloud(c) => c.local(),
        };
        chain::takeovers(local, self.sessions).1
    }
}

/// koto's host reads with places to look for a raiser this host's store
/// doesn't hold: a raiser on another machine is found under the prefixes
/// of `near`, then among the children of each place of `near`
/// ([`super::route::TreeReads::locate`]), never by listing the bucket.
pub struct Placed<'a> {
    pub backend: &'a Backend,
    pub near: Vec<super::route::Place>,
}

impl QuestionHost for Placed<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        self.backend.run_predecessors(session)
    }

    fn takeovers(&self) -> Takeovers {
        self.backend.takeovers()
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        self.backend.verified_in(holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        self.backend.attestation_verified(body, question)
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        use super::route::TreeReads;
        let reads = super::route::StoreReads::new(self.backend);
        let start = reads.locate(raiser, &self.near).ok().flatten()?;
        tree_at(&reads, &start)
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        use super::route::TreeReads;
        let reads = super::route::StoreReads::new(self.backend);
        match reads.locate(raiser, &self.near) {
            Ok(Some(start)) => in_tree_at(&reads, &start, name),
            _ => false,
        }
    }
}

/// The place of `session` in this host's store, its position and the
/// chain above that position, nearest first, then every other session that
/// chain stands for through a supersede hop ([`super::route::standing_up`]):
/// where a writer looks for a raiser below it. A run that replaced a lane,
/// or one below such a run, looks below the lane it replaced too.
pub fn chain_places(backend: &Backend, session: &str) -> Vec<super::route::Place> {
    use super::route;
    let reads = route::StoreReads::new(backend);
    let start = reads.local_place(session);
    let mut out = vec![start.clone()];
    if let Ok((position, _)) = route::position_of(&reads, &start) {
        let chain = route::chain_up(&reads, &position).unwrap_or_else(|_| vec![position.clone()]);
        let standing = route::standing_up(&reads, &position).unwrap_or_default();
        for p in chain.into_iter().chain(standing) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The [`RaiserTree`] of the session at `start`, read through `reads`.
pub(crate) fn tree_at<R: super::route::TreeReads>(
    reads: &R,
    start: &super::route::Place,
) -> Option<RaiserTree> {
    use super::route;
    let (position, _) = route::position_of(reads, start).ok()?;
    let chain = route::chain_up(reads, &position).ok()?;
    let mut roots = Vec::new();
    for p in &chain {
        if let Ok(Some(seen)) = reads.read(p) {
            if seen.parents().is_empty() && !roots.contains(&p.name) {
                roots.push(p.name.clone());
            }
        }
    }
    Some(RaiserTree {
        position: position.name.clone(),
        above: chain.iter().skip(1).map(|p| p.name.clone()).collect(),
        roots,
    })
}

/// Whether `name` shares a root with the session at `start`.
pub(crate) fn in_tree_at<R: super::route::TreeReads>(
    reads: &R,
    start: &super::route::Place,
    name: &str,
) -> bool {
    use super::route;
    let Ok((position, _)) = route::position_of(reads, start) else {
        return false;
    };
    route::check_named(reads, &position, name).is_ok()
}

/// The dispatcher the destination rule accepts for a pass-up recorded in
/// `recorder`: the session its nearest dispatched-by link names, or, for a
/// successor with no link of its own, that of the nearest session it
/// continues that has one.
pub fn dispatcher_for(backend: &Backend, recorder: &str) -> Option<String> {
    chain::dispatcher(backend, recorder).or_else(|| {
        chain::run_predecessors(backend, recorder)
            .iter()
            .find_map(|p| chain::dispatcher(backend, p))
    })
}

/// The closing entry in effect on `question` (an `answered`, `settled` or
/// `withdrawn` answer that counts and wins under [`resolve`]), or `None`
/// while nothing closes it.
///
/// This is the public entry point for "what closes this question". Every
/// caller outside this module that needs it calls this, never its own
/// reading of the aimed entries: retention and cleanup call it, as the open
/// reads and the `koto next` report do. [`Index::answers_of`] returns every
/// entry aimed at a question, whatever its outcome and whether it counts,
/// so taking the first of them as closing is wrong.
pub fn answer_in_effect<'i>(
    index: &'i Index,
    runs: &Runs,
    question: &DecisionBody,
) -> Option<&'i DecisionBody> {
    resolve(index, runs, question).in_effect
}

/// koto's one test of open: `body` is a question (an `escalate` with a
/// typed recipient), it reads in effect, and [`answer_in_effect`] finds
/// nothing closing it.
///
/// This is the public entry point for "is this question open". The open
/// reads and the limit of twenty go through it, and retention and cleanup
/// call it rather than a test of their own, so the rule has one place to
/// change. The `koto next` report, which needs the closing entry itself,
/// calls [`answer_in_effect`].
pub fn is_open(index: &Index, runs: &Runs, body: &DecisionBody) -> bool {
    is_question(body)
        && index.status(body) == "in-effect"
        && answer_in_effect(index, runs, body).is_none()
}

/// How a listing shows an `answer` or `readdress` entry: whether it counts
/// toward its question, the reason when it doesn't, and, on an answer,
/// whether it is the entry in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryJudgment {
    pub counted: bool,
    pub reason: Option<&'static str>,
    pub governs: Option<bool>,
}

/// Judge the stored `answer` or `readdress` `body` against its question as
/// the local store holds it now.
pub fn judge_entry(index: &Index, backend: &Backend, body: &DecisionBody) -> EntryJudgment {
    let answer = body.kind == "answer";
    if index.after_fence(body) {
        return EntryJudgment {
            counted: false,
            reason: Some(reasons::AFTER_FENCE),
            governs: answer.then_some(false),
        };
    }
    let lost = EntryJudgment {
        counted: false,
        reason: Some(reasons::NO_QUESTION),
        governs: answer.then_some(false),
    };
    let Some(target) = body.target.as_ref() else {
        return lost;
    };
    let Some(question) = question_of(index, target) else {
        // The question went with its raiser. The answer the precedent read
        // and a settle take as in effect reads that way here too, and a
        // verified person answer it replaced still counts without
        // governing, as it did while the raiser was there.
        let Some(w) = answer
            .then(|| gone_question_answer(index, backend, &target.id, &target.decision))
            .flatten()
        else {
            return lost;
        };
        let governs = same(w, body);
        return if governs || counts_as_person(index, backend, body) {
            EntryJudgment {
                counted: true,
                reason: Some(reasons::QUESTION_GONE),
                governs: Some(governs),
            }
        } else {
            lost
        };
    };
    if !is_question(question) {
        return lost;
    }
    let runs = Runs::new(backend);
    judge_resolved(index, body, &resolve(index, &runs, question))
}

/// [`judge_entry`] for an entry aimed at a question whose resolution the
/// caller already holds, so a read judging every entry about one question
/// resolves it once rather than once per entry. `r` must be the question's
/// resolution against the same `index`.
pub(crate) fn judge_resolved(index: &Index, body: &DecisionBody, r: &Resolution) -> EntryJudgment {
    let answer = body.kind == "answer";
    if index.after_fence(body) {
        return EntryJudgment {
            counted: false,
            reason: Some(reasons::AFTER_FENCE),
            governs: answer.then_some(false),
        };
    }
    if body.kind == "carried" {
        let anomaly = r.anomalies.iter().find(|a| same(a.entry, body));
        let applied = r.applied.iter().any(|p| same(p, body));
        return EntryJudgment {
            counted: anomaly.is_none() && applied,
            reason: (!applied).then_some(anomaly.map_or(reasons::SKIPPED, |a| a.reason)),
            governs: None,
        };
    }
    if answer || is_lifecycle(&body.kind) {
        let Some(j) = r.closing.iter().find(|j| same(j.entry, body)) else {
            return EntryJudgment {
                counted: false,
                reason: Some(reasons::NO_QUESTION),
                governs: Some(false),
            };
        };
        return EntryJudgment {
            counted: j.counted,
            reason: j.reason,
            governs: Some(r.in_effect.is_some_and(|w| same(w, body))),
        };
    }
    if r.applied.iter().any(|p| same(p, body)) {
        return EntryJudgment {
            counted: true,
            reason: None,
            governs: None,
        };
    }
    let destination = recipient_of(body).is_some_and(|to| !destination_kept(body, &to));
    EntryJudgment {
        counted: false,
        reason: Some(if destination {
            reasons::DESTINATION
        } else {
            reasons::SKIPPED
        }),
        governs: None,
    }
}

pub(crate) fn decisions(index: &Index) -> impl Iterator<Item = &DecisionBody> {
    index.sessions().values().flatten().filter_map(|e| match e {
        Entry::Decision(b) => Some(&**b),
        Entry::Unreadable { .. } => None,
    })
}

/// The open questions in the local store, each with its addressee
/// history, sorted by time, then the raising session's name, then id.
/// Open is [`is_open`]'s test.
fn open_questions<'i>(index: &'i Index, runs: &Runs) -> Vec<(&'i DecisionBody, Vec<Recipient>)> {
    let mut seen = BTreeSet::new();
    let mut found: Vec<(&DecisionBody, Vec<Recipient>)> = decisions(index)
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .filter(|b| is_open(index, runs, b))
        .map(|b| (b, addressees(index, runs, b)))
        .collect();
    found.sort_by(|(a, _), (b, _)| order_key(a).cmp(&order_key(b)));
    found
}

/// How many open questions ([`is_open`]) raised by the sessions whose ids
/// are in `raisers` wait on a person now, across every handle, leaving out
/// the question `except` names by `(raiser's session id, id)`.
pub fn open_to_person(
    index: &Index,
    runs: &Runs,
    raisers: &BTreeSet<String>,
    except: Option<(&str, &str)>,
) -> usize {
    let mut seen = BTreeSet::new();
    decisions(index)
        .filter(|b| raisers.contains(&b.session.id))
        .filter(|b| except != Some((b.session.id.as_str(), b.id.as_str())))
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .filter(|b| is_open(index, runs, b))
        .filter(|b| {
            matches!(
                addressees(index, runs, b).last(),
                Some(Recipient::Person(_))
            )
        })
        .count()
}

/// The run a question's raiser belongs to, as the limit of twenty counts
/// it: the session ids this host holds for the raiser, the sessions it
/// continues and the sessions that continue it, and the id of the run's
/// earliest session, which keys the run's lock.
pub struct Run {
    pub ids: Vec<String>,
    pub root: String,
}

/// The whole run of `raiser` (whose header id is `raiser_id`): its own
/// session id, those of the sessions it continues
/// ([`chain::run_predecessors`]) and those of the sessions that continue it
/// ([`chain::run_successors`]), as far as this host holds them. A pass-up
/// recorded by an addressee and an `escalate` recorded by a successor
/// therefore count the same questions and take the same lock.
pub fn run_ids(backend: &Backend, raiser: &str, raiser_id: &str) -> Run {
    let mut ids = vec![raiser_id.to_string()];
    let mut root = raiser_id.to_string();
    for p in chain::run_predecessors(backend, raiser) {
        if let Some(id) = read::local_session_id(backend, &p) {
            if !ids.contains(&id) {
                ids.push(id.clone());
            }
            root = id;
        }
    }
    for s in chain::run_successors(backend, raiser) {
        if let Some(id) = read::local_session_id(backend, &s) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    Run { ids, root }
}

/// The directory under the koto root that holds the limit's locks, one file
/// per run. The files are never removed: each holds only the stamp of the
/// last writer that took it, and one left by a run that has ended only
/// costs a directory entry.
pub const PERSON_LIMIT_LOCKS_DIR: &str = "person-limit";

/// How long a writer waits for another writer of the same run to release
/// the limit's lock before it refuses. A record that escalates to a person
/// holds this lock while it then waits on the session's manifest lock
/// ([`super::store::LOCK_WAIT`]), so the two waits add up, and together they
/// stay inside the ten seconds a caller such as `shirabe question attempt`
/// gives a write (koto#938).
pub const PERSON_LIMIT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The person-limit wait and the manifest-lock wait after it, end to end,
/// leave at least a second of a caller's ten for the write itself.
const _: () = assert!(
    PERSON_LIMIT_LOCK_WAIT.as_secs() + super::store::LOCK_WAIT.as_secs() <= 9,
    "the person-limit and manifest-lock waits must leave a second of a caller's ten"
);

/// The limit's lock on one run, held until dropped.
pub struct LimitLock {
    _file: std::fs::File,
}

/// Take the limit's lock for the run whose earliest session id is `root`
/// ([`Run::root`]), waiting at most [`PERSON_LIMIT_LOCK_WAIT`]. A writer
/// that would add a question waiting on a person holds it from the count to
/// the write, so two writers on this host can't both count nineteen and
/// both write. Every member of a run keys it by the same earliest session,
/// so a successor, the sessions it continues and an addressee passing up
/// one of their questions share it. It is a file under the koto root,
/// outside every session's synced files, and serializes writers on this
/// host only. A lock still held when the wait ends is an error of kind
/// `TimedOut` naming the file and, from the stamp its holder wrote when it
/// took it, the holder's pid and how long it has held it (koto#954).
pub fn lock_person_limit(home: &std::path::Path, root: &str) -> std::io::Result<LimitLock> {
    lock_person_limit_within(home, root, PERSON_LIMIT_LOCK_WAIT)
}

/// [`lock_person_limit`], waiting at most `wait`.
fn lock_person_limit_within(
    home: &std::path::Path,
    root: &str,
    wait: std::time::Duration,
) -> std::io::Result<LimitLock> {
    use sha2::{Digest, Sha256};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = home.join(PERSON_LIMIT_LOCKS_DIR);
    crate::koto_home::ensure_private_root(&dir)?;
    let path = dir.join(hex::encode(Sha256::digest(root.as_bytes())));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        // SAFETY: flock on a descriptor borrowed from `file`, which
        // outlives the call; the lock is released when `file` closes.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            // The stamp is a courtesy for a writer that has to wait: a
            // write that fails leaves the lock held and serializing all
            // the same.
            let _ = crate::lock_holder::stamp(&mut file);
            return Ok(LimitLock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        match err.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => {}
            _ => return Err(err),
        }
        if std::time::Instant::now() >= deadline {
            let holder = crate::lock_holder::describe(&path);
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "another koto command{holder} has held {} for more than {} seconds",
                    path.display(),
                    wait.as_secs_f64()
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// One element of an open read: the question, what it asks for, the
/// recipient it was raised with, the one it waits on now and every one it
/// has had.
fn element(b: &DecisionBody, history: &[Recipient]) -> Value {
    let mut e = json!({
        "identity": identity(b),
        "session": b.session.name,
        "id": b.id,
        "question": subject_str(b, "question"),
        "text": subject_str(b, "text"),
        "need": need_of(b),
        "recipient": recipient_of(b).map(|r| r.to_json()),
        "addressee": history.last().map(Recipient::to_json),
        "addressees": history.iter().map(Recipient::to_json).collect::<Vec<_>>(),
        "time": b.time,
    });
    // The workflow state and visit the question was raised in, only when
    // the escalate carries one, so an element for one raised without it
    // prints as it did before the field existed.
    if let Some(state) = subject_str(b, "state") {
        e["state"] = json!(state);
    }
    add_need_fields(&mut e, b);
    add_raised_in(&mut e, b);
    e
}

/// Add a question's need kind (`ask` for one raised without it) and, when
/// it offers them, its options to a read's element for it. A stored kind
/// that reads as `ask` instead of what it says ([`need_kind_anomaly`]) adds
/// an entry to the element's `anomalies`, created when the element has
/// none, so the read says why the need counts as a question.
pub(crate) fn add_need_fields(e: &mut Value, b: &DecisionBody) {
    e["need_kind"] = json!(need_kind_of(b));
    if let Some(options) = options_of(b) {
        e["options"] = Value::Array(options.iter().map(NeedOption::to_json).collect());
    }
    if let Some(anomaly) = need_kind_anomaly(b) {
        match e.get_mut("anomalies").and_then(Value::as_array_mut) {
            Some(list) => list.push(anomaly),
            None => e["anomalies"] = Value::Array(vec![anomaly]),
        }
    }
}

/// Where a question raised now is raised: this koto home's id, made when
/// the home has none yet, and the machine's name.
pub(crate) fn raised_in_now() -> Value {
    json!(RaisedIn {
        home_id: crate::home_id::ensure(),
        machine: crate::session::version::machine_name(),
    })
}

/// Add where question `b` was raised to a read's element for it: the
/// `raised_in` it carries, and whether that is this koto home in
/// `raised_in_this_home`. That is `null` when koto can't tell, with why in
/// `raised_in_this_home_reason`, as for a question that names a machine and
/// no home, whatever the machine.
pub(crate) fn add_raised_in(e: &mut Value, b: &DecisionBody) {
    let raised_in = b.raised_in();
    if let Some(raised_in) = &raised_in {
        e["raised_in"] = json!(raised_in);
    }
    let raised = raised_in.as_ref().and_then(|r| r.home_id.as_deref());
    match raised_here(raised, &crate::home_id::here()) {
        Ok(here) => e["raised_in_this_home"] = json!(here),
        Err(reason) => {
            e["raised_in_this_home"] = Value::Null;
            e["raised_in_this_home_reason"] = json!(reason);
        }
    }
}

/// Whether a question raised in the home `raised` was raised in `here`, or
/// why koto can't tell.
fn raised_here(raised: Option<&str>, here: &HomeId) -> Result<bool, &'static str> {
    let raised = raised.ok_or("question_has_no_home_id")?;
    match here {
        HomeId::Ok(id) | HomeId::NoSystemIdentifier(id) => Ok(raised == id),
        HomeId::None => Err("this_home_has_no_id"),
        HomeId::Unreadable(_) => Err("this_home_id_unreadable"),
        HomeId::Copied(_) => Err("this_home_copied"),
    }
}

/// `koto decisions open --person <handle>`: every open question in the
/// local store that waits on `person:<handle>` now, whoever it was raised
/// to. It walks no chain: a question is found wherever it was raised,
/// whatever links its session has or lacks.
pub fn open(backend: &Backend, person: &str) -> Value {
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    let want = Recipient::Person(person.to_string());
    let questions: Vec<Value> = open_questions(&index, &runs)
        .iter()
        .filter(|(_, h)| h.last() == Some(&want))
        .map(|(b, h)| element(b, h))
        .collect();
    json!({
        "v": FORMAT_VERSION,
        "person": person,
        "questions": questions,
    })
}

/// `koto decisions open --at <session-or-anchor>`: every open question in
/// the local store raised at the position, waiting on it now, or raised in
/// a session below it, each listed once with how the position stands to
/// it in `relation`.
///
/// The position is the named session or anchor together with what it took
/// over ([`chain::lane`]): the earlier members of its run, or of a run
/// below it (the sessions it continues through koto's confirmed
/// succession), and the anchor such a predecessor sat under when the
/// successor was opened under another. A coordinator's successor so holds
/// what was addressed to, raised in or raised below its predecessor's run
/// or anchor. "Below" is the downward walk of
/// [`crate::session::origin::below`] over every session in the local
/// store: a session is directly below the dispatcher `koto session origin`
/// names for it and below the anchor holding it, matched by name.
///
/// `relation` is `both` when the question was raised at the position and
/// waits on it, `raised` or `addressee` when only one holds, and `below`
/// when it was raised below the position and waits elsewhere.
///
/// Every question whose addressee now is a session superseding the
/// position (one whose run includes the position) is left out, whatever its
/// relation here would be: it waits on the run that replaced the position
/// and is listed there, as `addressee`.
pub fn open_at(backend: &Backend, position: &str) -> Value {
    // One listing of the store serves the index, the lane and the
    // takeovers.
    let sessions = read::local_sessions(backend);
    let index = Index::scan_listed(backend, false, sessions.clone());
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    // The position, the runs and anchors it took over, and what sits below
    // them (koto#1006).
    let (taken, takeovers) = chain::takeovers(local, &sessions);
    let chain::Lane { at, below } = chain::lane(local, &sessions, &taken, position);
    let runs = Runs::with_takeovers(backend, takeovers);
    let questions: Vec<Value> = open_questions(&index, &runs)
        .iter()
        .filter_map(|(b, h)| {
            let raised = at.contains(&b.session.name);
            let addressed = h
                .last()
                .is_some_and(|r| at.iter().any(|p| waits_on_session(r, p)));
            let superseded_here = !addressed
                && match h.last() {
                    Some(Recipient::Session(n) | Recipient::Anchor(n)) => {
                        chain::run_predecessors(backend, n)
                            .iter()
                            .any(|p| at.contains(p))
                    }
                    _ => false,
                };
            if superseded_here {
                return None;
            }
            let relation = match (raised, addressed) {
                (true, true) => "both",
                (true, false) => "raised",
                (false, true) => "addressee",
                (false, false) if below.contains(&b.session.name) => "below",
                (false, false) => return None,
            };
            let mut e = element(b, h);
            e["relation"] = json!(relation);
            Some(e)
        })
        .collect();
    json!({
        "v": FORMAT_VERSION,
        "at": position,
        "questions": questions,
    })
}

/// The decisions the run's decisions cite, as `(session id, id)` of the
/// cited body.
///
/// A basis entry names a session only by name, and a name can be reused
/// after its session is removed, so each citation is resolved by reading
/// the cited decision: it counts only when it was recorded no later than
/// the decision citing it. A later session that reuses the name, and an
/// id, therefore never stands in for the decision that was cited.
pub(crate) fn cited(index: &Index, decisions: &[&DecisionBody]) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for d in decisions {
        for c in &d.basis {
            if let Some(Entry::Decision(a)) = index.find(&c.session, &c.id) {
                if a.time <= d.time {
                    out.insert((a.session.id.clone(), a.id.clone()));
                }
            }
        }
    }
    out
}

/// The `questions` array `koto next <session>` carries, or `None` when it
/// carries none.
///
/// The questions reported are the ones raised in `session` or in an
/// earlier member of its run (its confirmed predecessors through koto's
/// succession) whose entry in effect is an `answered` answer that no
/// decision in the run cites yet: a decision whose `basis` names that
/// entry, recorded no later than that decision, ends the report. The
/// report follows the entry in effect, so a raiser that cited a session's
/// answer is told again when a person's answer later governs. A question
/// the run closed itself, by a `settled` or `withdrawn` entry, isn't
/// reported, and an entry that doesn't count never is.
///
/// The store is scanned whenever the run holds a question: one read of
/// every local session's decision directories per tick, since a person's
/// answer can arrive in any session at any time and replace the one in
/// effect. A run with no question, or with only untyped escalations,
/// costs a read of its own decision directories and its continues link,
/// and nothing more. The read never writes, never takes a lock and makes
/// no network call, so it never blocks the tick it rides on.
pub fn report(backend: &Backend, session: &str) -> Option<Value> {
    let run = run_of(backend, session);
    let entries: Vec<Entry> = run
        .iter()
        .flat_map(|s| read::read_session_with(backend, s, false))
        .collect();
    let own: Vec<&DecisionBody> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Decision(b) => Some(&**b),
            Entry::Unreadable { .. } => None,
        })
        .collect();
    if !own.iter().any(|b| is_question(b)) {
        return None;
    }
    if std::env::var_os(SCAN_PROBE_ENV).is_some() {
        eprintln!("koto: questions: store scanned");
    }
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    let cited = cited(&index, &own);
    let mut out = Vec::new();
    for q in own.iter().copied().filter(|q| is_question(q)) {
        if index.status(q) != "in-effect" {
            continue;
        }
        let Some(answer) = answer_in_effect(&index, &runs, q) else {
            continue;
        };
        if answer.outcome != "answered"
            || cited.contains(&(answer.session.id.clone(), answer.id.clone()))
        {
            continue;
        }
        let mut answer_json = json!({
            "session": answer.session.name,
            "id": answer.id,
            "text": subject_str(answer, "text"),
            "decider": answer.decider,
            "run_mode": answer.authority.run_mode,
            "time": answer.time,
        });
        if let Some(p) = answer
            .prompt
            .as_ref()
            .filter(|_| !is_program_answer(answer))
        {
            answer_json["evidence"] = json!(p.evidence());
            answer_json["attestation"] = super::attest::reading_json(
                answer,
                &super::attest::verdict_in(&index, backend, answer),
            );
        }
        super::attest::add_settled(&mut answer_json, &index, backend, answer);
        let mut element = json!({
            "identity": identity(q),
            "session": q.session.name,
            "id": q.id,
            "question": subject_str(q, "question"),
            "state": "answered",
            "answer": answer_json,
            "need_kind": need_kind_of(q),
        });
        add_raised_in(&mut element, q);
        add_choice(&mut element, q, answer);
        out.push(element);
    }
    (!out.is_empty()).then_some(Value::Array(out))
}

/// Add the option `answer` chose and the meaning question `q`'s need gives
/// it to a read's element. Both are read from the need for the label the
/// answer recorded, never from the answer's own copy of the meaning, so an
/// answer that chose no option, or a label the need doesn't offer, adds
/// neither.
fn add_choice(e: &mut Value, q: &DecisionBody, answer: &DecisionBody) {
    if let Some(option) = subject_str(answer, "option") {
        if let Some(meaning) = meaning_of(q, option) {
            e["option"] = json!(option);
            e["meaning"] = json!(meaning);
        }
    }
}

/// `koto decisions raised <session>`: every need raised in `session` or in
/// an earlier member of its run (the sessions it continues through koto's
/// confirmed succession), whatever became of it, as `{v, session, needs}`.
///
/// It walks the run and resolves each need the way [`report`] does, with
/// no citation filter: a need whose answer the run has cited still lists.
/// Each element carries the need's `identity`, `session`, `id`, `question`
/// and need fields ([`add_need_fields`]), and a `state` from the closing
/// entry [`answer_in_effect`] finds: `open` when none; `settled` for an
/// `answered` entry or the raiser's own `settled` close; `withdrawn` for
/// the raiser's `withdrawn`; and `moot` or `settled-on-intent` for a
/// lifecycle entry in effect. A closed need adds `closed_at`, the closing
/// entry's time. An `answered` entry adds its `decider` and, for a
/// person's answer, the same `reading` [`report`] gives; one that chose an
/// option adds `option` and `meaning` as [`report`] does. The raiser's own
/// settle by option adds `settled_by`, `option` and `meaning` the same
/// way, and no `decider`. A need no longer
/// in effect (reversed or superseded) isn't listed.
///
/// Like [`report`], it reads the local store only: no write, no lock, no
/// network call.
pub fn raised(backend: &Backend, session: &str) -> Value {
    let run = run_of(backend, session);
    let entries: Vec<Entry> = run
        .iter()
        .flat_map(|s| read::read_session_with(backend, s, false))
        .collect();
    let own: Vec<&DecisionBody> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Decision(b) if is_question(b) => Some(&**b),
            _ => None,
        })
        .collect();
    let mut needs = Vec::new();
    if !own.is_empty() {
        let index = Index::scan(backend, false);
        let runs = Runs::new(backend);
        for q in own {
            if index.status(q) != "in-effect" {
                continue;
            }
            let mut e = json!({
                "identity": identity(q),
                "session": q.session.name,
                "id": q.id,
                "question": subject_str(q, "question"),
            });
            add_need_fields(&mut e, q);
            match answer_in_effect(&index, &runs, q) {
                None => e["state"] = json!("open"),
                Some(closing) => {
                    e["state"] = json!(match closing.kind.as_str() {
                        "moot" => "moot",
                        "settled-on-intent" => "settled-on-intent",
                        _ if closing.outcome == "withdrawn" => "withdrawn",
                        _ => "settled",
                    });
                    e["closed_at"] = json!(closing.time);
                    if closing.kind == "answer" && closing.outcome == "answered" {
                        e["decider"] = json!(closing.decider);
                        super::attest::add_settled(&mut e, &index, backend, closing);
                        add_choice(&mut e, q, closing);
                    } else if closing.kind == "answer"
                        && closing.outcome == "settled"
                        && subject_str(closing, "option").is_some()
                    {
                        // The raiser's own settle by option: who settled,
                        // and the option and meaning, from the same fields
                        // a person's answer gives. A free-text settle adds
                        // neither.
                        super::attest::add_settled(&mut e, &index, backend, closing);
                        add_choice(&mut e, q, closing);
                    }
                }
            }
            needs.push(e);
        }
    }
    json!({
        "v": FORMAT_VERSION,
        "session": session,
        "needs": needs,
    })
}

/// The open typed needs raised in `session` or an earlier member of its run,
/// as `(identity, need kind)` in the order the run recorded them, for the
/// wait read's `needs` (PRD R12). A need is typed when it carries a
/// `need_kind`; its kind is [`need_kind_of`]'s reading. Open is
/// [`raised`]'s `open`: in effect, with no closing entry. Settled,
/// withdrawn, moot and reversed needs aren't listed.
///
/// `Err` names why the run's decisions couldn't all be read: an entry koto
/// can't read might be an open need, so the list would be incomplete. Like
/// [`raised`], it reads the local store only.
pub fn open_typed_needs(backend: &Backend, session: &str) -> Result<Vec<(String, String)>, String> {
    let run = run_of(backend, session);
    let entries: Vec<Entry> = run
        .iter()
        .flat_map(|s| read::read_session_with(backend, s, false))
        .collect();
    let mut typed = Vec::new();
    for entry in &entries {
        match entry {
            Entry::Unreadable {
                session, reason, ..
            } => {
                return Err(format!(
                    "the decisions of '{session}' could not be read: {reason}"
                ))
            }
            Entry::Decision(b) if is_question(b) && b.subject.contains_key("need_kind") => {
                typed.push(&**b)
            }
            Entry::Decision(_) => {}
        }
    }
    if typed.is_empty() {
        return Ok(Vec::new());
    }
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    Ok(typed
        .into_iter()
        .filter(|q| index.status(q) == "in-effect" && answer_in_effect(&index, &runs, q).is_none())
        .map(|q| (identity(q), need_kind_of(q).to_string()))
        .collect())
}

/// The earlier members of `session`'s run whose logs can say whether one of
/// `open`, the needs [`open_typed_needs`] lists for it, is marked blocking:
/// from the oldest member that raised one of them on, oldest first. A wait
/// names a need only once it was raised, so no log before that counts. Empty
/// when `session` raised them all itself, and for a session that absorbed
/// its earlier ones, whose own log carries their waits. A need whose raiser
/// isn't a member by its session id, as one an import carried, asks for the
/// logs of all of them.
pub fn members_since_raised(
    backend: &Backend,
    session: &str,
    open: &[(String, String)],
) -> Vec<String> {
    if open.is_empty() {
        return Vec::new();
    }
    // Newest first, `session` itself at the front.
    let mut run = run_of(backend, session);
    let ids: Vec<Option<String>> = run
        .iter()
        .map(|member| read::local_session_id(backend, member))
        .collect();
    let oldest = open
        .iter()
        .map(|(identity, _)| {
            let raiser = identity.split_once('/').map(|(id, _)| id);
            ids.iter()
                .position(|id| id.is_some() && id.as_deref() == raiser)
                .unwrap_or(run.len() - 1)
        })
        .max()
        .unwrap_or(0);
    run.truncate(oldest + 1);
    run.remove(0);
    run.reverse();
    run
}

/// What the local store says of a need a wait names, for the session that
/// declared the wait (PRD R6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedStanding {
    /// Open, and raised by the session or an earlier member of its run.
    Open,
    /// Raised in the run and closed: `settled`, `withdrawn`, `moot` or
    /// `settled-on-intent`, the state [`raised`] reports.
    Closed(&'static str),
    /// A question in effect that another session raised, by that
    /// session's name.
    Foreign(String),
    /// Nothing in effect in the local store by that identity.
    Unresolved,
}

/// The standing of each of `identities` for `session`, from one read of
/// the local store; every identity asked about has an entry. Like
/// [`raised`], it reads the local store only.
pub fn needs_standing(
    backend: &Backend,
    session: &str,
    identities: &[String],
) -> BTreeMap<String, NeedStanding> {
    let mut out: BTreeMap<String, NeedStanding> = identities
        .iter()
        .map(|i| (i.clone(), NeedStanding::Unresolved))
        .collect();
    if out.is_empty() {
        return out;
    }
    let run = run_of(backend, session);
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    for q in decisions(&index) {
        if !is_question(q) || index.status(q) != "in-effect" {
            continue;
        }
        let Some(slot) = out.get_mut(&identity(q)) else {
            continue;
        };
        *slot = if !run.contains(&q.session.name) {
            NeedStanding::Foreign(q.session.name.clone())
        } else {
            match answer_in_effect(&index, &runs, q) {
                None => NeedStanding::Open,
                Some(closing) => NeedStanding::Closed(match closing.kind.as_str() {
                    "moot" => "moot",
                    "settled-on-intent" => "settled-on-intent",
                    _ if closing.outcome == "withdrawn" => "withdrawn",
                    _ => "settled",
                }),
            }
        };
    }
    out
}

/// What a session holds that an open question depends on, or that keeps
/// it on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Held {
    /// It raised the question, which is open.
    Raised,
    /// It holds the answer in effect for the question.
    Answer,
    /// It holds a pass-up the question's current addressee rests on.
    PassUp,
    /// It holds a person's answer whose reading is `verified` on this host
    /// ([`verified_answers_in`]). It keeps the session whether or not the
    /// question is open and whether or not its raiser is still here.
    PersonAnswer,
    /// A later session of its run ([`Hold::by`]) holds the closing entry in
    /// effect for the question, and that entry counts only because the
    /// later session continues this one: removing it cuts the succession
    /// the entry counts through ([`succession_holds`]).
    ContinuedAnswer,
    /// A later session of its run ([`Hold::by`]) holds a pass-up or carry
    /// the open question's current addressee rests on, and it counts only
    /// because the later session continues this one.
    ContinuedPassUp,
}

impl Held {
    /// The `held` value a refusal and `orphaned_questions` print.
    pub fn as_str(self) -> &'static str {
        match self {
            Held::Raised => "raised",
            Held::Answer => "answer",
            Held::PassUp => "pass_up",
            Held::PersonAnswer => "person_answer",
            Held::ContinuedAnswer => "continued_answer",
            Held::ContinuedPassUp => "continued_pass_up",
        }
    }

    /// What removing the session loses for the question.
    pub fn loss(self) -> &'static str {
        match self {
            Held::Raised => "the question itself: no open read returns it once its raiser is gone",
            Held::Answer => "the answer in effect: the question reads open again",
            Held::PassUp => "a pass-up: the question waits on the addressee it had before it",
            Held::PersonAnswer => {
                "a person's answer that counts on this host only (verified against its prompt, \
                 or entered through a program and noted here): no other copy of it counts here"
            }
            Held::ContinuedAnswer => {
                "the succession that answer counts through: the question reads open again, \
                 waiting on this session, which is then gone, so the later sessions of its run \
                 are refused as not its addressee and only its raiser can close it or pass it \
                 to a person"
            }
            Held::ContinuedPassUp => {
                "the succession that pass-up counts through: the question waits on this \
                 session again, which is then gone, so the later sessions of its run are \
                 refused as not its addressee and only its raiser can close it or pass it to a \
                 person"
            }
        }
    }

    /// What the session holds of question `identity`, for a refusal's
    /// message: `it <describe>`.
    pub fn describe(self, identity: &str) -> String {
        match self {
            Held::Raised => format!("raised the open question {identity}"),
            Held::Answer => format!("holds the answer in effect for the question {identity}"),
            Held::PassUp => format!(
                "holds a pass-up that the current addressee of the question {identity} rests on"
            ),
            Held::PersonAnswer => {
                format!("holds a verified person answer to the question {identity}")
            }
            Held::ContinuedAnswer => format!(
                "is continued by the session holding the answer in effect for the question \
                 {identity}"
            ),
            Held::ContinuedPassUp => format!(
                "is continued by the session holding a pass-up that the current addressee of \
                 the question {identity} rests on"
            ),
        }
    }
}

/// One question a session holds something of, by its identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hold {
    pub identity: String,
    pub held: Held,
    /// The session directory that raised the question: the holder itself
    /// for [`Held::Raised`].
    pub raiser: String,
    /// For [`Held::PersonAnswer`], the answer: `<holder's session
    /// id>/<answer decision id>`. `None` for every other hold.
    pub answer: Option<String>,
    /// For [`Held::ContinuedAnswer`] and [`Held::ContinuedPassUp`], the
    /// later session of the run that holds the entry. `None` for every
    /// other hold.
    pub by: Option<String>,
}

impl Hold {
    /// Whether this is a [`Held::PersonAnswer`] the question's own raiser
    /// holds: the answer's session id is the question's. It was entered
    /// through a program, or given in the anchor that asked; every other
    /// answer sits in another session, the one it was given in.
    pub fn own_question(&self) -> bool {
        let sid = |s: &str| s.split('/').next().map(str::to_string);
        self.held == Held::PersonAnswer
            && self
                .answer
                .as_deref()
                .is_some_and(|a| sid(a) == sid(&self.identity))
    }

    /// What the session holds, for a message: `it <describe>`, sanitized,
    /// naming the answer of a [`Held::PersonAnswer`].
    pub fn describe(&self) -> String {
        use crate::session::hierarchy::sanitize;
        let identity = sanitize(&self.identity);
        if let Some(by) = &self.by {
            let (by, raiser) = (sanitize(by), sanitize(&self.raiser));
            return match self.held {
                Held::ContinuedPassUp => format!(
                    "is continued by {by}, which holds a pass-up or carry that the current \
                     addressee of the question {identity}, raised by {raiser}, rests on; that \
                     entry counts only through this session"
                ),
                _ => format!(
                    "is continued by {by}, which holds the answer in effect for the question \
                     {identity}, raised by {raiser}; that entry counts only through this session"
                ),
            };
        }
        match &self.answer {
            Some(a) if self.own_question() => format!(
                "holds the person's answer {} to its own question {identity}",
                sanitize(a)
            ),
            Some(a) => format!(
                "holds the verified person answer {} to the question {identity}",
                sanitize(a)
            ),
            None => self.held.describe(&identity),
        }
    }
}

/// The way out a refusal for `holds` names before `--force`: answering,
/// reversing or passing the question, except when every hold is a verified
/// person answer, which nothing but a forced removal ends. A hold through
/// the run's succession ([`Held::ContinuedAnswer`],
/// [`Held::ContinuedPassUp`]) isn't lifted by answering or passing the
/// question again, since what is written next counts through the same
/// succession: it lifts by itself once the raiser is removed, and a
/// continued pass-up also when the raiser withdraws the question, which a
/// closed question can't be.
pub fn way_out(holds: &[Hold]) -> String {
    if !holds.is_empty() && holds.iter().all(|h| h.held == Held::PersonAnswer) {
        return "A verified person answer is kept until its session is removed".to_string();
    }
    let answer = holds.iter().any(|h| h.held == Held::ContinuedAnswer);
    let pass_up = holds.iter().any(|h| h.held == Held::ContinuedPassUp);
    let other = holds.iter().any(|h| {
        !matches!(
            h.held,
            Held::ContinuedAnswer | Held::ContinuedPassUp | Held::PersonAnswer
        )
    });
    if !answer && !pass_up {
        return "Answer, reverse or pass the question first".to_string();
    }
    let mut text = String::new();
    if other {
        text.push_str("Answer, reverse or pass the other questions first. ");
    }
    text.push_str(
        "A hold through the run's succession lifts by itself once the question's raiser is \
         removed; answering or passing the question again doesn't lift it, since that counts \
         through the same succession",
    );
    if pass_up {
        text.push_str(
            "; the raiser withdrawing a question still open also lifts it, and the question \
             then reads withdrawn",
        );
    }
    if answer {
        text.push_str("; a question already answered can't be withdrawn");
    }
    text
}

/// Whether `b`, read from session directory `holder`, is a person's answer
/// that counts here: an answer aimed at a question that carries a prompt
/// (only a person's answer does), judged by its attestation when it carries
/// one and otherwise by [`standing::verified_in`] for `holder`, the test
/// `koto decisions show` prints `reading` from; or a program answer this
/// host's note in `holder` lists ([`counts_as_person_in`]).
fn person_answer_held(backend: &dyn QuestionHost, holder: &str, b: &DecisionBody) -> bool {
    b.kind == "answer"
        && b.target.is_some()
        && (b.prompt.is_some() || is_program_answer(b))
        && counts_as_person_in(None, backend, holder, b)
}

/// A person's answer a session holds whose reading is `verified` here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct VerifiedAnswer {
    /// The question it answers: `<raiser's session id>/<question id>`.
    pub question: String,
    /// The answer: `<holder's session id>/<answer decision id>`.
    pub answer: String,
    /// The raiser's session name, as the answer names it.
    pub raiser: String,
}

fn own_decisions(entries: &[Entry]) -> impl Iterator<Item = &DecisionBody> {
    entries.iter().filter_map(|e| match e {
        Entry::Decision(b) => Some(&**b),
        Entry::Unreadable { .. } => None,
    })
}

fn verified_among<'e>(
    backend: &Backend,
    session: &str,
    entries: impl Iterator<Item = &'e DecisionBody>,
) -> Vec<VerifiedAnswer> {
    let mut out: Vec<VerifiedAnswer> = entries
        .filter(|b| person_answer_held(backend, session, b))
        .filter_map(|b| {
            let t = b.target.as_ref()?;
            Some(VerifiedAnswer {
                question: format!("{}/{}", t.id, t.decision),
                answer: identity(b),
                raiser: t.name.clone(),
            })
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The person's answers session directory `session` holds whose reading
/// is `verified` on this host, whatever their questions read and whether
/// their raisers are still here. Read from the session's own decisions; a
/// host-local note is read only for an entry carrying a prompt.
pub fn verified_answers_in(backend: &Backend, session: &str) -> Vec<VerifiedAnswer> {
    let own = read::read_session_with(backend, session, false);
    verified_among(backend, session, own_decisions(&own))
}

/// The readable decisions the scan read in session directory `session`.
fn decisions_in<'i>(index: &'i Index, session: &str) -> impl Iterator<Item = &'i DecisionBody> {
    index
        .session_entries(session)
        .into_iter()
        .flatten()
        .filter_map(|e| match e {
            Entry::Decision(b) => Some(&**b),
            Entry::Unreadable { .. } => None,
        })
}

/// The question `target` names, when the local store holds it and it is
/// a question: [`question_of`], narrowed to questions.
fn aimed_question<'i>(index: &'i Index, target: &Target) -> Option<&'i DecisionBody> {
    question_of(index, target).filter(|q| is_question(q))
}

/// The identities of the open questions ([`is_open`]) raised in session
/// directory `session`, in the order it recorded them.
pub fn raised_open(index: &Index, runs: &Runs, session: &str) -> Vec<String> {
    decisions_in(index, session)
        .filter(|b| is_open(index, runs, b))
        .map(identity)
        .collect()
}

/// Every question session directory `session` holds something of that its
/// removal would lose: an open question it raised ([`is_open`]), the entry
/// [`answer_in_effect`] names for a question whose raiser is in the store,
/// and a counted pass-up (one [`resolve`] applied) the current addressee
/// of an open question rests on. An entry that doesn't count, or that a
/// person's answer outranks, holds nothing. A person's answer whose reading
/// is `verified` here holds as [`Held::PersonAnswer`] instead, whatever its
/// question reads and whether or not its raiser is in the store. Each is matched by identity,
/// never by name, so an answer aimed at a removed session's id holds
/// nothing once that session is gone, whatever now carries its name.
///
/// A person's answer a program entered is recorded in the raiser itself
/// (or the newest session continuing it), and one given in the anchor that
/// asked is recorded in that anchor: the entries aimed at a
/// question that sit in the asker's own aimed area and aren't the raiser's
/// settle or withdrawal. Counted, it holds the raiser as
/// [`Held::PersonAnswer`] with the raiser as its own `raiser`
/// ([`Hold::own_question`]): no hold of the holder on itself apart from
/// that. Uncounted (no note line on this host), it holds nothing, as the
/// raiser's own entries never do.
pub fn holds_of(index: &Index, runs: &Runs, session: &str) -> Vec<Hold> {
    let mut out: Vec<Hold> = raised_open(index, runs, session)
        .into_iter()
        .map(|identity| Hold {
            identity,
            held: Held::Raised,
            raiser: session.to_string(),
            answer: None,
            by: None,
        })
        .collect();
    for b in decisions_in(index, session) {
        let Some(t) = &b.target else { continue };
        // A person's answer that reads verified here holds on its own,
        // whatever its question reads and wherever its raiser is.
        if person_answer_held(runs.backend(), session, b) {
            out.push(Hold {
                identity: format!("{}/{}", t.id, t.decision),
                held: Held::PersonAnswer,
                raiser: t.name.clone(),
                answer: Some(identity(b)),
                by: None,
            });
            continue;
        }
        // By kind alone: whether the entry is the answer in effect, or a
        // pass-up in the question's history, is the shared computation's
        // to say.
        let held = match b.kind.as_str() {
            "answer" => Held::Answer,
            "readdress" => Held::PassUp,
            _ => continue,
        };
        let Some(q) = aimed_question(index, t) else {
            continue;
        };
        let holds = match held {
            // The entry in effect, whatever its outcome, for a question in
            // effect: an entry that doesn't count, or one outranked by a
            // person's answer, holds nothing. A settle or a withdrawal the
            // raiser recorded in its own directory goes with the question,
            // so it holds nothing apart from it. A counted program answer in
            // the raiser held above as a person's answer; an uncounted one
            // goes with the raiser like its settles.
            Held::Answer => {
                b.session.id != q.session.id
                    && index.status(q) == "in-effect"
                    && answer_in_effect(index, runs, q).is_some_and(|a| same(a, b))
            }
            // A counted pass-up (one the resolution applied to build the
            // addressee history) of a question that is still open.
            Held::PassUp => {
                is_open(index, runs, q)
                    && resolve(index, runs, q).applied.iter().any(|r| same(r, b))
            }
            Held::Raised | Held::PersonAnswer | Held::ContinuedAnswer | Held::ContinuedPassUp => {
                false
            }
        };
        if holds {
            out.push(Hold {
                identity: identity(q),
                held,
                raiser: q.session.name.clone(),
                answer: None,
                by: None,
            });
        }
    }
    out.sort();
    out.dedup();
    out
}

/// koto's host reads as they would be once session directory `gone` is
/// removed: every run chain ends before it, since each supersede hop from
/// it or through it is confirmed by its marker, and the takeovers lose the
/// names that stood for an anchor only through it (`gone`, the later
/// members of its run, and the anchors holding those). Everything else is
/// the store's own read. Only the succession is taken away: the decisions
/// `gone` holds stay in the index, as [`holds_of`] counts those itself.
struct Without<'a> {
    backend: &'a Backend,
    gone: &'a str,
    takeovers: Takeovers,
}

impl<'a> Without<'a> {
    fn new(backend: &'a Backend, gone: &'a str, later: &[String]) -> Self {
        let local = match backend {
            Backend::Local(l) => l,
            Backend::Cloud(c) => c.local(),
        };
        // The anchors whose takeover goes through `gone`: those holding it
        // or a run it continues.
        let mut through: BTreeSet<String> = chain::held_by(local, gone);
        for p in chain::run_predecessors(backend, gone) {
            through.extend(chain::held_by(local, &p));
        }
        let cut = standing_through(local, gone, later);
        let mut takeovers = backend.takeovers();
        for (anchor, names) in takeovers.now.iter_mut().chain(takeovers.once.iter_mut()) {
            if through.contains(anchor) {
                names.retain(|n| !cut.contains(n));
            }
        }
        Without {
            backend,
            gone,
            takeovers,
        }
    }
}

/// The names whose entries count for `gone`'s run only through `gone`:
/// itself, the later members of its run and the anchors holding those.
fn standing_through(
    local: &crate::session::local::LocalBackend,
    gone: &str,
    later: &[String],
) -> BTreeSet<String> {
    let mut cut: BTreeSet<String> = BTreeSet::from([gone.to_string()]);
    for s in later {
        cut.insert(s.clone());
        cut.extend(chain::held_by(local, s));
    }
    cut
}

impl QuestionHost for Without<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        let mut out = chain::run_predecessors(self.backend, session);
        if let Some(at) = out.iter().position(|p| p == self.gone) {
            out.truncate(at);
        }
        for (name, _) in super::read::absorbed_pairs(self.backend, session) {
            if name != session && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    fn takeovers(&self) -> Takeovers {
        self.takeovers.clone()
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        self.backend.verified_in(holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        self.backend.attestation_verified(body, question)
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        self.backend.raiser_tree(raiser)
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        self.backend.in_raiser_tree(raiser, name)
    }
}

/// The questions an explicit removal of session directory `session` would
/// change through its run alone (koto#1101): a later session of its run
/// ([`chain::run_successors`]) holds an entry aimed at the question that
/// counts only because it continues `session`, the way an answer to a
/// question waiting on a superseded run, or on an anchor its run took
/// over, counts from the successor. Removing `session` cuts that
/// succession, so the question would read open again
/// ([`Held::ContinuedAnswer`]), or an open one would go back to the
/// addressee it had before a later member's pass-up or carry
/// ([`Held::ContinuedPassUp`]). Each question a later member aimed an entry
/// at is resolved twice, with the store as it is and as [`Without`] reads
/// it, and only a question in effect that `session` didn't raise is
/// judged. A session no later session continues pays one look for its
/// supersede marker and reads nothing else. Read from the local store only.
pub fn succession_holds(backend: &Backend, index: &Index, runs: &Runs, session: &str) -> Vec<Hold> {
    let later = chain::run_successors(backend, session);
    if later.is_empty() {
        return Vec::new();
    }
    let mut questions: Vec<&DecisionBody> = Vec::new();
    for s in &later {
        for b in decisions_in(index, s) {
            let Some(q) = b.target.as_ref().and_then(|t| aimed_question(index, t)) else {
                continue;
            };
            if q.session.name != session
                && index.status(q) == "in-effect"
                && !questions.iter().any(|seen| same(seen, q))
            {
                questions.push(q);
            }
        }
    }
    if questions.is_empty() {
        return Vec::new();
    }
    let without = Without::new(backend, session, &later);
    let cut = Runs::with_takeovers(&without, without.takeovers.clone());
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    let members = standing_through(local, session, &later);
    let mut out = Vec::new();
    for q in questions {
        let now = resolve(index, runs, q);
        let then = resolve(index, &cut, q);
        let held = match (now.in_effect, then.in_effect) {
            (Some(_), None) => Held::ContinuedAnswer,
            (None, None) if now.history.last() != then.history.last() => Held::ContinuedPassUp,
            _ => continue,
        };
        // The hold rests on the first entry a later member of the run wrote
        // that stops counting: an answer in effect written by a session the
        // member passed the question up to rests on the member's pass-up.
        let lost: Vec<&DecisionBody> = now
            .applied
            .iter()
            .copied()
            .chain(now.in_effect)
            .filter(|e| {
                !then.applied.iter().any(|b| same(e, b))
                    && then.in_effect.is_none_or(|b| !same(e, b))
            })
            .collect();
        let Some(entry) = lost
            .iter()
            .find(|e| members.contains(&e.session.name))
            .or(lost.first())
        else {
            continue;
        };
        out.push(Hold {
            identity: identity(q),
            held,
            raiser: q.session.name.clone(),
            answer: None,
            by: Some(entry.session.name.clone()),
        });
    }
    out.sort();
    out.dedup();
    out
}

/// Whether `b` could make a hold [`holds_of`] counts: a question, or an
/// answer or pass-up aimed at one.
fn may_count(b: &DecisionBody) -> bool {
    is_question(b) || (b.target.is_some() && matches!(b.kind.as_str(), "answer" | "readdress"))
}

/// What keeps a finished session for the questions it holds, at its
/// terminal tick and in a parent's sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickHold {
    /// The identities of the open questions it raised.
    Open(Vec<String>),
    /// The person's answers it holds whose reading is `verified` here.
    PersonAnswers(Vec<VerifiedAnswer>),
    /// The undecided items of removed children it holds the only copies
    /// of, the copies it owes, or what couldn't be read to tell.
    Copies(HeldCopies),
}

/// What keeps session `session` at its terminal tick for its questions:
/// the open questions it raised, else the person's answers it holds that
/// read verified here, else the copies it holds of removed children's
/// undecided items ([`orphaned::held`]), else nothing. One read of its own
/// decisions: the store is scanned only when it raised a question, a
/// host-local note is read only when it holds an answer carrying a prompt,
/// and the copies only when it holds any, so a session with none of them
/// pays that read and one look for the copies' directory.
///
/// A raiser holding a counted program answer to its own question keeps it
/// as [`TickHold::PersonAnswers`] (retention `person_answer`), never as an
/// open question: the need it answers is closed.
///
/// Only the open asks it raised hold it ([`counts_as_question`]): an open
/// `action`, `check` or `review` need leaves its raiser's terminal tick as
/// though it weren't there. A parent's sweep of its finished children asks
/// [`sweep_hold`] instead, which keeps a child for every open need. A copy
/// of a removed child's item holds it whatever the item's kind, at both:
/// no other record of it is left to settle.
pub fn tick_hold(backend: &Backend, session: &str) -> Option<TickHold> {
    hold_for(backend, session, true)
}

/// What keeps a finished child in its parent's sweep for the questions it
/// holds: [`tick_hold`]'s answer, but held by every open need it raised,
/// whatever its kind, so a sweep never removes a child whose pending need
/// could still be settled and read back.
pub fn sweep_hold(backend: &Backend, session: &str) -> Option<TickHold> {
    hold_for(backend, session, false)
}

fn hold_for(backend: &Backend, session: &str, asks_only: bool) -> Option<TickHold> {
    let own = read::read_session_with(backend, session, false);
    if own_decisions(&own).any(is_question) {
        let index = Index::scan(backend, false);
        let runs = Runs::new(backend);
        let open: Vec<String> = decisions_in(&index, session)
            .filter(|b| !asks_only || counts_as_question(b))
            .filter(|b| is_open(&index, &runs, b))
            .map(identity)
            .collect();
        if !open.is_empty() {
            return Some(TickHold::Open(open));
        }
    }
    let answers = verified_among(backend, session, own_decisions(&own));
    if !answers.is_empty() {
        return Some(TickHold::PersonAnswers(answers));
    }
    let copies = orphaned::held(backend, session);
    copies.keeps().then_some(TickHold::Copies(copies))
}

/// What an explicit removal of a session would orphan, and what couldn't
/// be read to tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Orphans {
    /// [`holds_of`] the session.
    pub holds: Vec<Hold>,
    /// What couldn't be read, one line each: the session's own decision
    /// directory or files, and each question one of its aimed answers or
    /// pass-ups points at that sits in a session in the store but can't be
    /// read. Either could hide a hold, so an explicit removal is refused
    /// for them as it is for a hold.
    pub unreadable: Vec<String>,
    /// The undecided items of removed children the session holds the only
    /// copies of and the copies it owes ([`orphaned::held`]), and what
    /// couldn't be read to tell.
    pub copies: HeldCopies,
}

impl Orphans {
    /// Whether an explicit removal is refused without `--force`.
    pub fn refuses(&self) -> bool {
        !self.holds.is_empty() || !self.unreadable.is_empty() || self.copies.keeps()
    }
}

/// One unreadable entry of `session`, as a line of [`Orphans::unreadable`].
fn unreadable_line(session: &str, id: Option<&str>, reason: &str) -> String {
    match id {
        Some(id) => format!("decision {id} of '{session}': {reason}"),
        None => format!("the decisions of '{session}': {reason}"),
    }
}

/// The session in the store, other than `except`, whose state-file header
/// names session id `session_id`.
fn session_with_id(
    backend: &Backend,
    index: &Index,
    session_id: &str,
    except: &str,
) -> Option<String> {
    let by_header = index.sessions().keys().find_map(|s| {
        if s == except {
            return None;
        }
        let path = crate::session::SessionBackend::session_dir(backend, s)
            .join(crate::session::state_file_name(s));
        let id = crate::session::links::LinkHints::from_state_file(&path).session_id;
        (id.as_deref() == Some(session_id)).then(|| s.clone())
    });
    // A sealed source still carries the id in its header; the session
    // holding it under the claim rules stands for it instead.
    match index.maps().claims.get(session_id) {
        Some(koto_session_reader::decisions::claims::IdClaim::Held(holder)) if holder != except => {
            Some(holder.clone())
        }
        Some(_) => None,
        None => by_header,
    }
}

/// What an explicit removal of session `session` would orphan
/// ([`holds_of`], and [`succession_holds`] for what a later session of its
/// run holds through it) and what couldn't be read to tell, from the local
/// store only: nothing, at the cost of a read of its own decisions, a look
/// for its supersede marker and a look for the copies' directory, when
/// every entry of its own reads, none is a question or an aimed answer or
/// pass-up, no later session continues it, and it holds no copy of a
/// child's record.
pub fn orphans(backend: &Backend, session: &str) -> Orphans {
    let own = read::read_session_with(backend, session, false);
    let mut out = Orphans {
        unreadable: own
            .iter()
            .filter_map(|e| match e {
                Entry::Unreadable { id, reason, .. } => {
                    Some(unreadable_line(session, id.as_deref(), reason))
                }
                Entry::Decision(_) => None,
            })
            .collect(),
        copies: orphaned::held(backend, session),
        ..Orphans::default()
    };
    let counts = own.iter().any(|e| match e {
        Entry::Decision(b) => may_count(b),
        Entry::Unreadable { .. } => false,
    });
    if !counts && chain::run_successors(backend, session).is_empty() {
        return out;
    }
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    out.holds = holds_of(&index, &runs, session);
    out.holds
        .extend(succession_holds(backend, &index, &runs, session));
    out.holds.sort();
    out.holds.dedup();
    // An aimed entry whose question can't be read, in the session the store
    // holds under that question's session id, may rest on an open question.
    for b in decisions_in(&index, session) {
        let Some(t) = &b.target else { continue };
        if !matches!(b.kind.as_str(), "answer" | "readdress") || aimed_question(&index, t).is_some()
        {
            continue;
        }
        let Some(raiser) = session_with_id(backend, &index, &t.id, session) else {
            continue;
        };
        for e in index.sessions().get(&raiser).into_iter().flatten() {
            if let Entry::Unreadable { id, reason, .. } = e {
                if id.as_deref().is_none_or(|id| id == t.decision) {
                    out.unreadable
                        .push(unreadable_line(&raiser, id.as_deref(), reason));
                }
            }
        }
    }
    out.unreadable.sort();
    out.unreadable.dedup();
    out
}

/// The members of `removing` a by-rule removal keeps for the questions they
/// hold, each with the holds whose raiser isn't removed with it: a holder
/// of the answer in effect or of a pass-up goes only with the raiser of
/// that question ([`holds_of`]), and a member kept here keeps the holders
/// that rest on it, to a fixed point. Asker and answerer removed together
/// both go. A holder of a person's answer that reads verified here
/// ([`Held::PersonAnswer`]) is kept whatever is removed with it. A
/// superseded run a later member of its run counts an entry through
/// ([`succession_holds`]) is kept while both the question's raiser and that
/// later member stay, as an explicit removal refuses it (koto#1101).
/// `may_hold` says which members could hold anything (those with an aimed
/// answer or pass-up), and `continued` which a later session continues;
/// when none could, nothing is read. Read from the local store only.
pub fn kept_for_raisers(
    backend: &Backend,
    removing: &BTreeSet<String>,
    may_hold: impl Fn(&str) -> bool,
    continued: impl Fn(&str) -> bool,
) -> BTreeMap<String, Vec<Hold>> {
    let holders: Vec<&String> = removing
        .iter()
        .filter(|n| may_hold(n) || continued(n))
        .collect();
    let mut kept: BTreeMap<String, Vec<Hold>> = BTreeMap::new();
    if holders.is_empty() {
        return kept;
    }
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    let holds: Vec<(&String, Vec<Hold>)> = holders
        .into_iter()
        .map(|h| {
            let mut held = if may_hold(h) {
                holds_of(&index, &runs, h)
            } else {
                Vec::new()
            };
            if continued(h) {
                held.extend(succession_holds(backend, &index, &runs, h));
            }
            (h, held)
        })
        .filter(|(_, holds)| !holds.is_empty())
        .collect();
    loop {
        let mut changed = false;
        for (holder, held) in &holds {
            if kept.contains_key(*holder) {
                continue;
            }
            let apart: Vec<Hold> = held
                .iter()
                .filter(|h| {
                    let stays = |n: &String| !removing.contains(n) || kept.contains_key(n);
                    match &h.by {
                        // A succession hold needs the later member holding
                        // the entry as well as the raiser.
                        Some(by) => stays(&h.raiser) && stays(by),
                        None => h.held == Held::PersonAnswer || stays(&h.raiser),
                    }
                })
                .cloned()
                .collect();
            if !apart.is_empty() {
                kept.insert((*holder).clone(), apart);
                changed = true;
            }
        }
        if !changed {
            return kept;
        }
    }
}

/// The detail a by-rule removal prints for a member [`kept_for_raisers`]
/// keeps.
pub fn kept_for_raisers_text(holds: &[Hold]) -> String {
    use crate::session::hierarchy::sanitize;
    let each: Vec<String> = holds
        .iter()
        .map(|h| match h.held {
            // The raiser holding the person's answer to its own question:
            // there is no other raiser to stay or go.
            Held::PersonAnswer if h.own_question() => format!(
                "it {}, which keeps it (removing it would lose {})",
                h.describe(),
                h.held.loss()
            ),
            Held::PersonAnswer => format!(
                "it {}, which keeps it whether or not its raiser {} stays (removing it would \
                 lose {})",
                h.describe(),
                sanitize(&h.raiser),
                h.held.loss()
            ),
            _ => format!(
                "it {}, and its raiser {} isn't removed with it (removing it would lose {})",
                h.describe(),
                sanitize(&h.raiser),
                h.held.loss()
            ),
        })
        .collect();
    format!("kept: {}", each.join("; "))
}

/// The part a session plays in a carry's standing across a supersede hop:
/// one of the hop's ends, or a session the tree test climbs through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopRole {
    /// The fenced session, whose supersede marker confirms the hop.
    Predecessor,
    /// The superseding session, whose continues link names the
    /// predecessor.
    Successor,
    /// The carry's destination, or a session either climb of the tree test
    /// passes through between the raiser or the destination and the
    /// session where they meet.
    Climbed,
}

/// A session kept because an open question's carry stands on a supersede
/// hop and the session plays a part in that standing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopHold {
    /// The question's identity.
    pub identity: String,
    /// The session directory that raised the question.
    pub raiser: String,
    /// The part the kept session plays.
    pub role: HopRole,
    /// For an end, the hop's other end; for [`HopRole::Climbed`], the
    /// carry's destination.
    pub other: String,
}

/// Every session an open question's counted carry stands on through a
/// supersede hop, with the part it plays ([`HopRole`]). Read once per
/// prune; [`kept_for_hops`] picks what a removal keeps from it.
///
/// A carry counts only while its destination is in the raiser's tree, and
/// its writer on the raiser's chain ([`lifecycle_rule`]). Since a
/// superseding session stands for the session it superseded, either can
/// hold only through a confirmed hop, and confirming one needs both ends:
/// the predecessor's supersede marker and the successor's continues link.
/// The tree test also climbs dispatcher chains from the raiser and the
/// destination up to where they meet, so the destination and every session
/// on those climbs count too: removing one cuts a chain the test reads.
/// Removing any of them would make the carry stop counting, and the
/// question would go back to an earlier addressee. Only what
/// [`route::named_standing`] finds for the destination (nothing when the
/// direct chains meet) and, for a writer that isn't on the raiser's chain
/// itself, the hops from the writer to the sessions it superseded, count.
///
/// `carriers` are the sessions that hold a `carried` decision; when there
/// are none, nothing is read. Read from the local store only.
pub fn hop_holds(backend: &Backend, carriers: &[String]) -> Vec<(String, HopHold)> {
    use super::route::{self, TreeReads};
    let mut out: Vec<(String, HopHold)> = Vec::new();
    if carriers.is_empty() {
        return out;
    }
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    let reads = route::StoreReads::new(backend);
    for carrier in carriers {
        for b in decisions_in(&index, carrier) {
            if b.kind != "carried" {
                continue;
            }
            let Some(t) = &b.target else { continue };
            let Some(q) = aimed_question(&index, t) else {
                continue;
            };
            let raiser = q.session.name.as_str();
            if !is_open(&index, &runs, q) {
                continue;
            }
            if !resolve(&index, &runs, q).applied.iter().any(|r| same(r, b)) {
                continue;
            }
            let mut hops: Vec<(String, String)> = Vec::new();
            let mut held: Vec<(HopRole, String, String)> = Vec::new();
            if let Some(Recipient::Session(to) | Recipient::Anchor(to)) =
                subject_str(b, "to").map(Recipient::parse)
            {
                if let Ok(Some(start)) = reads.locate(raiser, &[]) {
                    if let Ok((position, _)) = route::position_of(&reads, &start) {
                        let standing =
                            route::named_standing(&reads, &position, &to).unwrap_or_default();
                        hops.extend(standing.hops.into_iter().map(|(s, p)| (s.name, p.name)));
                        held.extend(
                            standing
                                .visited
                                .into_iter()
                                .map(|p| (HopRole::Climbed, p.name, to.clone())),
                        );
                    }
                }
            }
            let writer = writer_of(b);
            let stands = runs.stands_for(writer);
            let direct = runs
                .raiser_tree(raiser)
                .is_some_and(|t| t.position == writer || t.above.iter().any(|a| a == writer));
            if !direct {
                // `stands_for` lists the writer, then each session it
                // continues, nearest first: each pair is (successor,
                // predecessor).
                for w in stands.windows(2) {
                    hops.push((w[0].clone(), w[1].clone()));
                }
            }
            // An end of a hop is named for the hop, ahead of its place on a
            // climb.
            let mut ends: Vec<(HopRole, String, String)> = Vec::new();
            for (succ, pred) in hops {
                ends.push((HopRole::Predecessor, pred.clone(), succ.clone()));
                ends.push((HopRole::Successor, succ, pred));
            }
            held.retain(|(_, name, _)| !ends.iter().any(|(_, n, _)| n == name));
            ends.extend(held);
            for (role, name, other) in ends {
                let hold = HopHold {
                    identity: identity(q),
                    raiser: raiser.to_string(),
                    role,
                    other,
                };
                if !out.iter().any(|(n, h)| *n == name && *h == hold) {
                    out.push((name, hold));
                }
            }
        }
    }
    out
}

/// The members of `removing` a by-rule removal keeps for [`hop_holds`]'s
/// `holds`: each hold whose question's raiser isn't removed with them.
pub fn kept_for_hops(
    holds: &[(String, HopHold)],
    removing: &BTreeSet<String>,
) -> BTreeMap<String, Vec<HopHold>> {
    let mut kept: BTreeMap<String, Vec<HopHold>> = BTreeMap::new();
    for (name, hold) in holds {
        if removing.contains(name) && !removing.contains(&hold.raiser) {
            kept.entry(name.clone()).or_default().push(hold.clone());
        }
    }
    kept
}

/// Why [`kept_for_hops`] keeps a member, one reason per hold joined by
/// "; ", with no "kept: " prefix so a caller can add it to another
/// holder's detail.
pub fn kept_for_hops_reasons(holds: &[HopHold]) -> String {
    use crate::session::hierarchy::sanitize;
    let each: Vec<String> = holds
        .iter()
        .map(|h| {
            let what = match h.role {
                HopRole::Predecessor => format!(
                    "the predecessor end of the supersede hop ({} superseding it)",
                    sanitize(&h.other)
                ),
                HopRole::Successor => format!(
                    "the successor end of the supersede hop (it superseding {})",
                    sanitize(&h.other)
                ),
                HopRole::Climbed => format!(
                    "on the dispatcher chains the tree test climbs to reach {}, the destination",
                    sanitize(&h.other)
                ),
            };
            format!(
                "it is {what} of a carry that open question {}, raised by {}, stands on \
                 (removing it would send the question back to an earlier addressee)",
                sanitize(&h.identity),
                sanitize(&h.raiser),
            )
        })
        .collect();
    each.join("; ")
}

/// The open questions each of `sessions` raised, as [`open_by_session`]
/// reads them, but reading in full only what deciding them needs
/// ([`Index::printing_local`], with its `holders_of` and `listed`), and
/// what that took; sessions that raised none are left out.
pub fn open_among(
    backend: &Backend,
    sessions: &BTreeSet<String>,
    holders_of: impl Fn(&str) -> Vec<String>,
    listed: impl Fn(&str) -> bool,
) -> (BTreeMap<String, Vec<String>>, standing::LocalReads) {
    Index::printing_local(backend, sessions, holders_of, listed, |index| {
        let runs = Runs::new(backend);
        sessions
            .iter()
            .filter_map(|s| {
                let open = raised_open(index, &runs, s);
                (!open.is_empty()).then(|| (s.clone(), open))
            })
            .collect()
    })
}

/// The open questions each session directory in the local store raised,
/// for the retention engine; sessions that raised none are left out.
pub fn open_by_session(backend: &Backend) -> BTreeMap<String, Vec<String>> {
    let index = Index::scan(backend, false);
    let runs = Runs::new(backend);
    index
        .sessions()
        .keys()
        .filter_map(|s| {
            let open = raised_open(&index, &runs, s);
            (!open.is_empty()).then(|| (s.clone(), open))
        })
        .collect()
}

/// The sessions whose records stand for `session`'s run: itself, then its
/// supersede predecessors. A session that absorbed earlier ones holds
/// their records itself, so it is read alone, from its header
/// (DESIGN-session-replace.md, Decision 2).
fn run_of(backend: &Backend, session: &str) -> Vec<String> {
    let mut run = vec![session.to_string()];
    if read::absorbed_pairs(backend, session).is_empty() {
        run.extend(chain::run_predecessors(backend, session));
    }
    run
}

#[cfg(test)]
mod orphaned_copy_tests {
    use super::*;
    use crate::decisions::children::orphaned::tests::{dismiss, parent, plant_copy, plant_need};

    const ID: &str = "000000000001";

    fn copies_of(hold: Option<TickHold>) -> HeldCopies {
        match hold {
            Some(TickHold::Copies(held)) => held,
            other => panic!("not held for its copies: {other:?}"),
        }
    }

    /// A removed child's open question or need keeps a holder with no open
    /// decision of its own at its tick and at a parent's sweep, and an
    /// explicit removal names it, until the item is dismissed.
    #[test]
    fn a_removed_childs_open_item_holds_at_the_tick_the_sweep_and_cleanup() {
        for plant in [plant_copy, plant_need] {
            let (host, ctx) = parent();
            assert!(tick_hold(&host.backend, "parent").is_none());
            assert!(sweep_hold(&host.backend, "parent").is_none());
            assert!(!orphans(&host.backend, "parent").refuses());

            let identity = plant(&ctx, "child", ID);
            let want = vec![identity];
            let tick = copies_of(tick_hold(&host.backend, "parent"));
            assert_eq!(tick.identities(), want);
            let sweep = copies_of(sweep_hold(&host.backend, "parent"));
            assert_eq!(sweep.identities(), want);
            let removal = orphans(&host.backend, "parent");
            assert!(removal.refuses());
            assert_eq!(removal.copies.identities(), want);
            assert!(removal.holds.is_empty() && removal.unreadable.is_empty());

            dismiss(&host, &ctx, ID);
            assert!(tick_hold(&host.backend, "parent").is_none());
            assert!(sweep_hold(&host.backend, "parent").is_none());
            assert!(!orphans(&host.backend, "parent").refuses());
        }
    }

    /// A copy the session owes, and the mark of copies never checked, hold
    /// it at all three, with no undecided item of its own or anyone's.
    #[test]
    fn what_a_session_owes_holds_at_the_tick_the_sweep_and_cleanup() {
        use crate::decisions::children::owed::tests::plant_owed;
        use crate::decisions::children::unchecked;
        for mark in [false, true] {
            let (host, _) = parent();
            let want = if mark {
                unchecked::mark(host.local(), "parent").unwrap();
                Vec::new()
            } else {
                vec![plant_owed(host.local(), "parent", ID)]
            };
            let removal = orphans(&host.backend, "parent");
            assert!(removal.refuses());
            for held in [
                copies_of(tick_hold(&host.backend, "parent")),
                copies_of(sweep_hold(&host.backend, "parent")),
                removal.copies,
            ] {
                assert!(held.orphaned.is_empty() && held.unreadable.is_empty());
                assert_eq!(held.owed.copies, want);
                assert_eq!(held.owed.unchecked, mark);
            }
        }
    }

    /// Copies that can't be read keep the holder at all three, saying why.
    #[test]
    fn copies_that_cant_be_read_hold_too() {
        let (host, ctx) = parent();
        let area = ctx.join(crate::decisions::children::AREA);
        std::fs::create_dir_all(area.parent().unwrap()).unwrap();
        std::fs::write(&area, b"a file").unwrap();
        for held in [
            copies_of(tick_hold(&host.backend, "parent")),
            copies_of(sweep_hold(&host.backend, "parent")),
            orphans(&host.backend, "parent").copies,
        ] {
            assert!(held.orphaned.is_empty(), "{held:?}");
            assert!(held.unreadable[0].contains("can't be read"), "{held:?}");
        }
    }
}

#[cfg(test)]
mod limit_lock_tests {
    use super::*;

    /// A writer that can't take the lock names the file, the pid that
    /// holds it and how long it has held it.
    #[test]
    fn a_held_limit_lock_names_its_holder() {
        let home = tempfile::tempdir().unwrap();
        let _held = lock_person_limit(home.path(), "run-root").unwrap();
        let err = match lock_person_limit_within(
            home.path(),
            "run-root",
            std::time::Duration::from_millis(100),
        ) {
            Err(e) => e,
            Ok(_) => panic!("a second take of a held lock succeeded"),
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        let message = err.to_string();
        assert!(
            message.contains(&format!("(pid {}, ", std::process::id()))
                && message.contains("holding it for "),
            "{message}"
        );
        assert!(message.contains(PERSON_LIMIT_LOCKS_DIR), "{message}");
    }

    /// Once the holder drops the lock, the next writer takes it and its
    /// own stamp replaces the last one.
    #[test]
    fn a_released_limit_lock_is_taken_and_restamped() {
        let home = tempfile::tempdir().unwrap();
        drop(lock_person_limit(home.path(), "run-root").unwrap());
        let _again = lock_person_limit(home.path(), "run-root").unwrap();
        let dir = home.path().join(PERSON_LIMIT_LOCKS_DIR);
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let holder = crate::lock_holder::read(&file).expect("a stamp");
        assert_eq!(holder.pid, std::process::id());
        assert!(holder.held_secs < 60);
    }
}
