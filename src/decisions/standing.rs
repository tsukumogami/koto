//! Standing, refusals and racing reversals (PRD R17 to R21, R44;
//! DESIGN-decision-record.md, Decision 1's "Decide" step).
//!
//! - [`judge`] applies R17 to a reversal: where it is recorded (R4), its
//!   standing and the chain path that gave it, or the reason it is refused.
//! - [`Index`] holds every readable reversal in the local store, keyed by
//!   the decision it is aimed at, and computes each decision's status with
//!   R19's race: the earliest time wins, then the reverser session whose
//!   name sorts first by bytes, then the id that sorts first. Every reader
//!   builds one and applies the same rule, so they agree. [`list`] and
//!   [`show`] print decisions with the statuses it gives them.
//! - [`settle`] is R19's repeat check: every decision command that writes
//!   calls it for its session first, so a reversal entered through that
//!   session that has since lost gets a `refused` naming the winner there.
//!
//! Succession (R37, R39 to R41, R43): when neither the reverser nor its
//! anchor is on the original's chain, [`place`] looks for a chain session
//! whose confirmed supersede hops ([`chain::hops_to`]) reach one of them.
//! The one reached stands exactly in that session's position, R17's rules
//! apply as if the reversal were recorded there, and the path records each
//! hop. A reach that needs a hop koto can't confirm is refused
//! `supersede_unconfirmed`, never `asserted`. [`Index`] reads each fenced
//! session's marker and treats a decision there with an id above the
//! marker's `decisions_through` as written after the fence: `refused`,
//! with no standing and no win. The reversal read at `koto next` (R22) and
//! R42 aren't handled here.
//!
//! This module sits above [`store`] and [`read`]; neither calls into it.

use std::cell::OnceCell;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::body::{self, BasisRef, DecisionBody, PathStep, Refusal, Request, SessionRef, Target};
use super::decider::{Authority, Decider};
use super::read::{self, Entry};
use super::store::{self, Area};
use super::{
    chain, codes, marker, DecisionError, AIMED_AREA, DECISIONS_AREA, FORMAT_VERSION, PACKS_AREA,
};
use crate::session::{Backend, SessionBackend};

/// The standing a recorded reversal carries.
pub const VERIFIED: &str = "verified";
pub const ASSERTED: &str = "asserted";

/// The reasons a reversal is refused.
pub mod reasons {
    /// No decision of that id in that session.
    pub const NOT_FOUND: &str = "not_found";
    /// The decision is there but koto can't read it.
    pub const UNREADABLE: &str = "unreadable";
    /// The decision is itself a `reverse` (R18).
    pub const REVERSES_REVERSAL: &str = "reverses_reversal";
    /// The decision is a `refused` (R18).
    pub const REVERSES_REFUSAL: &str = "reverses_refusal";
    /// A winning reversal of it already exists (R18).
    pub const ALREADY_REVERSED: &str = "already_reversed";
    /// The reverser is on the chain but no R17 rule gives it standing.
    pub const NO_STANDING: &str = "no_standing";
    /// Neither the reverser's session nor its anchor is on the chain, and
    /// the chain is complete.
    pub const NOT_ON_CHAIN: &str = "not_on_chain";
    /// A competing reversal won R19's race.
    pub const LOST_RACE: &str = "lost_race";
    /// The reverser would stand on the chain only through a supersede hop
    /// koto can't confirm (R40).
    pub const SUPERSEDE_UNCONFIRMED: &str = "supersede_unconfirmed";
    /// The decision is an `answer`, which a reversal doesn't overrule.
    pub const REVERSES_ANSWER: &str = "reverses_answer";
    /// The decision is a `readdress`, which a reversal doesn't overrule.
    pub const REVERSES_READDRESS: &str = "reverses_readdress";
}

use koto_session_reader::decisions::index::{entered_through, same, Asked};
pub use koto_session_reader::decisions::index::{lost_message, winner, Maps, QuestionIndex};

fn reference(b: &DecisionBody) -> BasisRef {
    BasisRef {
        session: b.session.name.clone(),
        id: b.id.clone(),
    }
}

/// Every session in the local store's decisions, and the readable
/// reversals and answers among them keyed by `(target session id,
/// decision id)`.
pub struct Index {
    maps: Maps,
    /// Sessions this host holds no copy of, already read from the bucket:
    /// answered by [`Index::entries`], never folded, as before.
    extra: BTreeMap<String, Vec<Entry>>,
    /// Set on an index [`Index::printing`] builds: what it has read from
    /// the bucket so far, and what a lookup asked for beyond that.
    lazy: Option<Lazy>,
}

/// What a lazy index holds from the bucket, and the lookups that needed more.
struct Lazy {
    /// Sessions read from the bucket in full.
    full: std::collections::BTreeSet<String>,
    /// The aimed area of every local session not already read in full
    /// listed, so every target's records are held wherever they are.
    swept: bool,
    /// Targets whose holders the bucket's index named, each holder's
    /// aimed area listed.
    indexed: std::collections::BTreeSet<String>,
    /// Every local session read in full.
    all: bool,
    asked: std::cell::RefCell<Asked>,
}

/// What [`Index::printing_local`] read to reach its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LocalReads {
    /// Sessions whose decisions were read in full.
    pub sessions_read: usize,
    /// Whether a lookup needed every local session read in full.
    pub all: bool,
    /// Times `print` ran.
    pub passes: usize,
}

/// The bucket listings [`Index::printing`] has made so far.
#[derive(Default)]
struct Got {
    /// Each session read in full, by name: one listing of its three areas,
    /// or, for a session the sweep listed first, its `koto/decisions` and
    /// `koto/packs` listings, read beside the aimed one held in `aimed`.
    full: BTreeMap<String, Vec<store::Chunk>>,
    /// The `koto/aimed` listing of each local session the sweep listed
    /// (every one not read in full when it ran), or the index named as a
    /// holder, by session name.
    aimed: BTreeMap<String, store::Chunk>,
    swept: bool,
    /// Targets read through the bucket's index of aimed records.
    indexed: std::collections::BTreeSet<String>,
    /// Whether that index is complete, asked once per read.
    index_complete: Option<bool>,
    all: bool,
    /// Each local session's id, resolved at most once per read.
    ids: std::cell::RefCell<BTreeMap<String, Option<String>>>,
}

/// How many sessions [`Index::printing`] reads in full at once, so one read
/// doesn't send a store's worth of listings together. Each such read keeps
/// its own few requests in flight ([`super::OBJECT_WORKERS`]).
const SCAN_WORKERS: usize = 16;

/// How many `koto/aimed` listings the sweep of every local session makes at
/// once. Each is one listing of a usually empty area, and a store with
/// thousands of sessions lists one per session, so at [`SCAN_WORKERS`] a
/// distant bucket's round trips added up to most of a minute (koto#954).
const SWEEP_WORKERS: usize = 64;

/// Set once a read in this process swept every local session's aimed area
/// because the bucket's index of aimed records isn't marked complete.
static SWEPT_UNINDEXED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a read in this process had to sweep every local session's aimed
/// area for want of a complete index, so the command can start the
/// backfill that lets later reads skip the sweep (koto#954).
pub fn swept_without_index() -> bool {
    SWEPT_UNINDEXED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Run `jobs` with [`SCAN_WORKERS`] threads at most, returning each result
/// with its job, in the jobs' order. Each job is one session's bucket read,
/// so it also reports them to a read's deadline, which names the sessions
/// the bucket hadn't answered for when it passed; when no deadline is armed
/// that reporting does nothing.
fn concurrently<J: Sync, R: Send>(jobs: Vec<J>, run: impl Fn(&J) -> R + Sync) -> Vec<(J, R)> {
    concurrently_by(SCAN_WORKERS, jobs, run)
}

/// [`concurrently`] with `workers` threads at most.
fn concurrently_by<J: Sync, R: Send>(
    workers: usize,
    jobs: Vec<J>,
    run: impl Fn(&J) -> R + Sync,
) -> Vec<(J, R)> {
    crate::read_deadline::sessions_asked(jobs.len());
    let results = super::fan_out(&jobs, workers, |j| {
        let r = run(j);
        crate::read_deadline::session_answered();
        r
    });
    jobs.into_iter().zip(results).collect()
}

impl Index {
    /// Read every session in the local store. With `remote` set, under the
    /// cloud backend each session's bucket objects are listed too, once.
    /// Each session's supersede marker is read from its local copy.
    pub fn scan(backend: &Backend, remote: bool) -> Self {
        Self::scan_listed(backend, remote, read::local_sessions(backend))
    }

    /// [`Self::scan`] over `listed`, the local store's sessions as the
    /// caller already listed them, so it lists the store no more.
    pub fn scan_listed(backend: &Backend, remote: bool, listed: Vec<String>) -> Self {
        let mut cutoffs = BTreeMap::new();
        let sessions = listed
            .into_iter()
            .map(|s| {
                if let Ok(Some(m)) = marker::read(&backend.session_dir(&s).join("ctx")) {
                    cutoffs.insert(read::fence_key(backend, &s), m.decisions_through);
                }
                let entries = read::read_session_with(backend, &s, remote);
                (s, entries)
            })
            .collect();
        Self::from_sessions_cut(sessions, cutoffs).with_local_claims(backend)
    }

    /// [`Self::scan`] with `remote` unset, plus the sessions `more` adds
    /// given the local ones: records held on other machines, read from the
    /// bucket. What it gives for a name the local store holds joins the
    /// local copy's records, and is judged as they are.
    pub fn scan_then(
        backend: &Backend,
        more: impl FnOnce(&BTreeMap<String, Vec<Entry>>) -> Vec<(String, Vec<Entry>)>,
    ) -> Self {
        let mut cutoffs = BTreeMap::new();
        let mut sessions: BTreeMap<String, Vec<Entry>> = read::local_sessions(backend)
            .into_iter()
            .map(|s| {
                if let Ok(Some(m)) = marker::read(&backend.session_dir(&s).join("ctx")) {
                    cutoffs.insert(read::fence_key(backend, &s), m.decisions_through);
                }
                let entries = read::read_session_with(backend, &s, false);
                (s, entries)
            })
            .collect();
        for (name, entries) in more(&sessions) {
            sessions.entry(name).or_default().extend(entries);
        }
        Self::from_sessions_cut(sessions, cutoffs).with_local_claims(backend)
    }

    /// The index one question's writers read, with no store-wide read: the
    /// local sessions `sessions` names, and every local session holding a
    /// record aimed at one of `targets` (raisers' session ids). Under the
    /// cloud backend the holders come from the bucket's index of aimed
    /// records (one listing per target), which every writer since that
    /// index fills before its record lands; under the local backend, from
    /// the `koto/aimed/<target>/` directories beside each session, with no
    /// decision file read outside the holders. A pointer listing that fails
    /// falls back to [`Self::scan`], since a read that misses a holder could
    /// let a writer through that the full read refuses.
    pub fn bounded(backend: &Backend, sessions: &[String], targets: &[String]) -> Self {
        use std::collections::BTreeSet;
        let mut names: BTreeSet<String> = sessions.iter().cloned().collect();
        if let Backend::Cloud(cloud) = backend {
            // Until the bucket's index is complete, a holder written before
            // it may have no pointer.
            if !cloud.aimed_index_complete().unwrap_or(false) {
                return Self::scan(backend, false);
            }
        }
        for t in targets {
            match backend {
                Backend::Cloud(cloud) => match cloud.aimed_holders(t) {
                    Ok(holders) => names.extend(
                        holders
                            .into_iter()
                            .filter(|(prefix, h)| backend.exists(h) && cloud.holds_at(prefix, h))
                            .map(|(_, h)| h),
                    ),
                    Err(_) => return Self::scan(backend, false),
                },
                Backend::Local(l) => names.extend(read::local_aimed_holders(l.base_dir(), t)),
            }
        }
        let mut cutoffs = BTreeMap::new();
        let mut read_in: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
        for s in names {
            if !crate::session::SessionBackend::exists(backend, &s) {
                continue;
            }
            if let Ok(Some(m)) = marker::read(&backend.session_dir(&s).join("ctx")) {
                cutoffs.insert(read::fence_key(backend, &s), m.decisions_through);
            }
            let entries = read::read_session_with(backend, &s, false);
            read_in.insert(s, entries);
        }
        Self::from_sessions_cut(read_in, cutoffs).with_local_claims(backend)
    }

    /// What `print` makes of the index [`Self::scan`] with `remote` set
    /// would give it, reading from the bucket only what `print` looks up
    /// (koto#837). Under the cloud backend `print` first runs over the
    /// local copies; each session a lookup needs is then read from the
    /// bucket in full, and the first lookup of any target's reversals,
    /// answers or pass-ups sweeps every other local session's whole
    /// `koto/aimed/` area, one listing each however many targets are
    /// asked for, since such a record counts wherever it is held. A
    /// session swept and then needed in full has only its other two areas
    /// listed, so no area is listed twice and a call costs at most the
    /// full scan's listings, never more per target.
    /// `print` runs again until it asks for nothing more. On valid data
    /// its answer is the full scan's, with the exception
    /// [`Self::printing_local`] names; a session it reads only the aimed
    /// area of can't be marked unreadable by its other areas (a failed
    /// listing there, or an id duplicated across areas in the bucket),
    /// which the full scan would show. Each read happens once per call,
    /// [`SCAN_WORKERS`] at a time, and nothing is kept after it.
    ///
    /// The index's lookups (`entries`, `find`, `reversals_of`,
    /// `answers_of`, `readdresses_of`, `holders`, `sessions`) record what
    /// they lacked through the `need_*` hooks; a new lookup that reads the
    /// index's maps must call one too, or a lazy answer can miss records.
    pub fn printing<T>(backend: &Backend, print: impl Fn(&Index) -> T) -> T {
        let Backend::Cloud(cloud) = backend else {
            return print(&Self::scan(backend, true));
        };
        let local = read::local_sessions(backend);
        let mut cutoffs = BTreeMap::new();
        for s in &local {
            if let Ok(Some(m)) = marker::read(&backend.session_dir(s).join("ctx")) {
                cutoffs.insert(read::fence_key(backend, s), m.decisions_through);
            }
        }
        let mut got = Got::default();
        loop {
            let index = Self::assemble(&local, &cutoffs, &got, backend);
            let out = print(&index);
            let asked = index.lazy.map(|l| l.asked.into_inner()).unwrap_or_default();
            if asked.is_empty() {
                return out;
            }
            let before = (got.full.len(), got.swept, got.indexed.len(), got.all);
            let sessions: Vec<String> = if asked.all {
                got.all = true;
                local.iter().chain(&asked.sessions).cloned().collect()
            } else {
                asked.sessions.into_iter().collect()
            };
            let sessions: Vec<String> = sessions
                .into_iter()
                .filter(|s| !got.full.contains_key(s))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let fail = |e: anyhow::Error| format!("{e:#}");
            let aimed = &got.aimed;
            let listed = concurrently(sessions, |s| {
                if aimed.contains_key(s) {
                    // The sweep already listed its aimed area, so each
                    // session is listed at most once per area.
                    Vec::from(
                        [DECISIONS_AREA, PACKS_AREA]
                            .map(|a| cloud.area_objects(s, a).map_err(fail)),
                    )
                } else {
                    vec![cloud.decision_objects(s).map_err(fail)]
                }
            });
            got.full.extend(listed);
            if !asked.targets.is_empty() && !got.swept && !got.all {
                // A backfilled bucket names each target's holders, so only
                // those are listed; otherwise every local session is.
                if !Self::read_index(cloud, &local, &mut got, &asked.targets) {
                    got.swept = true;
                    SWEPT_UNINDEXED.store(true, std::sync::atomic::Ordering::Relaxed);
                    let jobs: Vec<String> = local
                        .iter()
                        .filter(|s| !got.full.contains_key(*s) && !got.aimed.contains_key(*s))
                        .cloned()
                        .collect();
                    let listed = concurrently_by(SWEEP_WORKERS, jobs, |s| {
                        cloud.area_objects(s, AIMED_AREA).map_err(fail)
                    });
                    got.aimed.extend(listed);
                }
            }
            // Each pass that asks for more grows one of these, and each
            // is bounded (every session read in full, the sweep done), so
            // the loop ends; a pass that grows none asked only for what
            // can't be read, and its answer is the last.
            if before == (got.full.len(), got.swept, got.indexed.len(), got.all) {
                return out;
            }
        }
    }

    /// What `print` makes of the index [`Self::scan`] gives over the local
    /// store, reading in full only the sessions its lookups need
    /// (koto#843). The first pass reads the sessions in `seed`; each later
    /// one adds what the last asked for through the `need_*` hooks: a
    /// session it looked up, the holders of the records aimed at a target
    /// it looked up (`holders_of`, from a light scan of each session's
    /// `koto/aimed/` listing, plus every local session `listed` says that
    /// scan could not list), or every local session. `print` runs again
    /// until it asks for nothing more, and a record the light scan can't
    /// place is read anyway. Every local session's supersede marker is
    /// read, as the full scan reads it, so a fence counts wherever its
    /// session is.
    ///
    /// On valid data its answer is the full scan's, with one exception: it
    /// doesn't search for a session under another name than the one on
    /// record. When an older question's session is no longer in the store
    /// under that name, it can read the newest question as open where the
    /// full scan finds the answer.
    pub fn printing_local<T>(
        backend: &Backend,
        seed: &std::collections::BTreeSet<String>,
        holders_of: impl Fn(&str) -> Vec<String>,
        listed: impl Fn(&str) -> bool,
        print: impl Fn(&Index) -> T,
    ) -> (T, LocalReads) {
        use std::collections::BTreeSet;
        let local = read::local_sessions(backend);
        let local_set: BTreeSet<&str> = local.iter().map(String::as_str).collect();
        let mut cutoffs = BTreeMap::new();
        for s in &local {
            if let Ok(Some(m)) = marker::read(&backend.session_dir(s).join("ctx")) {
                cutoffs.insert(read::fence_key(backend, s), m.decisions_through);
            }
        }
        let unlisted: Vec<String> = local.iter().filter(|s| !listed(s)).cloned().collect();
        let mut read_in_full: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
        let mut want: BTreeSet<String> = seed.clone();
        let mut indexed: BTreeSet<String> = BTreeSet::new();
        let mut all = false;
        let mut passes = 0;
        loop {
            passes += 1;
            for s in &want {
                if !read_in_full.contains_key(s) {
                    let entries = if local_set.contains(s.as_str()) {
                        read::read_session_with(backend, s, false)
                    } else {
                        read::read_session(backend, s)
                    };
                    read_in_full.insert(s.clone(), entries);
                }
            }
            // Every local session is in the index, the unread ones empty,
            // so a lookup of one asks for it as a lookup of a bucket
            // session a lazy cloud index hasn't listed does.
            let sessions = local
                .iter()
                .map(|s| (s.clone(), read_in_full.get(s).cloned().unwrap_or_default()))
                .collect();
            let mut index =
                Self::from_sessions_cut(sessions, cutoffs.clone()).with_local_claims(backend);
            index.extra = read_in_full
                .iter()
                .filter(|(s, _)| !local_set.contains(s.as_str()))
                .map(|(s, e)| (s.clone(), e.clone()))
                .collect();
            index.lazy = Some(Lazy {
                full: read_in_full.keys().cloned().collect(),
                swept: false,
                indexed: indexed.clone(),
                all,
                asked: Default::default(),
            });
            let out = print(&index);
            let asked = index.lazy.map(|l| l.asked.into_inner()).unwrap_or_default();
            let before = (want.len(), indexed.len(), all);
            want.extend(asked.sessions);
            for t in asked.targets {
                if indexed.insert(t.clone()) {
                    want.extend(holders_of(&t));
                    want.extend(unlisted.iter().cloned());
                }
            }
            if asked.all && !all {
                all = true;
                want.extend(local.iter().cloned());
            }
            if before == (want.len(), indexed.len(), all) {
                return (
                    out,
                    LocalReads {
                        sessions_read: read_in_full.len(),
                        all,
                        passes,
                    },
                );
            }
        }
    }

    /// Read `targets` through the bucket's index of aimed records
    /// (koto#841): one listing of each target's pointers, then one listing
    /// of the aimed area of each holder it names that is a local session
    /// not read in full and not listed yet. The sweep would list those
    /// areas among every other session's, and a session holding a record
    /// aimed at a target has its pointer, so what this lists is what the
    /// sweep finds for these targets. `false`, with nothing taken, when the
    /// index isn't complete or a pointer listing failed: the caller sweeps.
    fn read_index(
        cloud: &crate::session::cloud::CloudBackend,
        local: &[String],
        got: &mut Got,
        targets: &std::collections::BTreeSet<String>,
    ) -> bool {
        if !*got
            .index_complete
            .get_or_insert_with(|| cloud.aimed_index_complete().unwrap_or(false))
        {
            return false;
        }
        let mut holders = std::collections::BTreeSet::new();
        for t in targets.iter().filter(|t| !got.indexed.contains(*t)) {
            let Ok(named) = cloud.aimed_holders(t) else {
                return false;
            };
            holders.extend(named.into_iter().filter_map(|(prefix, name)| {
                let fresh = !got.full.contains_key(&name) && !got.aimed.contains_key(&name);
                (fresh && local.contains(&name) && cloud.holds_at(&prefix, &name)).then_some(name)
            }));
        }
        let fail = |e: anyhow::Error| format!("{e:#}");
        let listed = concurrently(holders.into_iter().collect(), |s| {
            cloud.area_objects(s, AIMED_AREA).map_err(fail)
        });
        got.aimed.extend(listed);
        got.indexed.extend(targets.iter().cloned());
        true
    }

    /// Every local session read from its local copy plus the bucket
    /// listings held so far, as a lazy index that records what its lookups
    /// ask for beyond them.
    fn assemble(
        local: &[String],
        cutoffs: &BTreeMap<String, Option<String>>,
        got: &Got,
        backend: &Backend,
    ) -> Self {
        let read = |s: &String, chunks: &[&store::Chunk]| {
            let listing = store::list_merged(backend, s, chunks);
            read::read_listed_as(backend, s, listing, || {
                if let Some(id) = got.ids.borrow().get(s) {
                    return id.clone();
                }
                let id = read::session_id(backend, s, true);
                got.ids.borrow_mut().insert(s.clone(), id.clone());
                id
            })
        };
        let sessions = local
            .iter()
            .map(|s| {
                // Merged in the full scan's area order, decisions, aimed
                // and packs, so the entries and any failure read as it
                // reads them.
                let chunks: Vec<&store::Chunk> = match (got.full.get(s), got.aimed.get(s)) {
                    (Some(full), Some(aimed)) => match full.as_slice() {
                        [decisions, packs] => vec![decisions, aimed, packs],
                        other => other.iter().collect(),
                    },
                    (Some(full), None) => full.iter().collect(),
                    (None, aimed) => aimed.into_iter().collect(),
                };
                (s.clone(), read(s, &chunks))
            })
            .collect();
        let mut index =
            Self::from_sessions_cut(sessions, cutoffs.clone()).with_local_claims(backend);
        index.extra = got
            .full
            .iter()
            .filter(|(s, _)| !local.contains(s))
            .map(|(s, c)| (s.clone(), read(s, &c.iter().collect::<Vec<_>>())))
            .collect();
        index.lazy = Some(Lazy {
            full: got.full.keys().cloned().collect(),
            swept: got.swept,
            indexed: got.indexed.clone(),
            all: got.all,
            asked: Default::default(),
        });
        index
    }
}

impl QuestionIndex for Index {
    fn maps(&self) -> &Maps {
        &self.maps
    }

    /// Note that a lookup needed `session` read from the bucket in full.
    fn need_session(&self, session: &str) -> bool {
        let Some(l) = &self.lazy else { return true };
        let read = l.full.contains(session);
        if !read {
            l.asked.borrow_mut().sessions.insert(session.to_string());
        }
        read
    }

    /// Note that a lookup needed every record aimed at `target` (a session
    /// id), wherever it is held.
    fn need_target(&self, target: &str) -> bool {
        let Some(l) = &self.lazy else { return true };
        // No area is kept for an id koto doesn't give a session.
        let kept = koto_session_reader::decisions::entry::is_target_id(target);
        let read = !kept || l.all || l.swept || l.indexed.contains(target);
        if !read {
            l.asked.borrow_mut().targets.insert(target.to_string());
        }
        read
    }

    /// Note that a lookup needed every local session read in full.
    fn need_all(&self) {
        if let Some(l) = &self.lazy {
            if !l.all {
                l.asked.borrow_mut().all = true;
            }
        }
    }
}

impl Index {
    /// An index over sessions already read.
    pub fn from_sessions(sessions: BTreeMap<String, Vec<Entry>>) -> Self {
        Self::from_sessions_cut(sessions, BTreeMap::new())
    }

    /// An index over sessions already read, with the `decisions_through`
    /// of each fenced one. A decision past its session's cutoff is never
    /// counted as a reversal.
    pub fn from_sessions_cut(
        sessions: BTreeMap<String, Vec<Entry>>,
        cutoffs: BTreeMap<String, Option<String>>,
    ) -> Self {
        Self {
            maps: Maps::new(sessions, cutoffs),
            extra: BTreeMap::new(),
            lazy: None,
        }
    }

    /// This index with the claims to absorbed ids that the local copies of
    /// its sessions make (DESIGN-session-replace.md, Security
    /// Considerations).
    fn with_local_claims(mut self, backend: &Backend) -> Self {
        let names: Vec<String> = self.maps.sessions.keys().cloned().collect();
        let claims = koto_session_reader::decisions::claims::resolve_logs(
            &names,
            |n| {
                backend
                    .session_dir(n)
                    .join(crate::session::state_file_name(n))
            },
            |_| {},
        );
        self.maps.claims = claims;
        self
    }

    /// `session`'s entries: from the scan, or read now (bucket included)
    /// for a session this host holds no copy of. A lazy index
    /// ([`Index::printing`]) holds only what it has read so far: it
    /// answers from that and reads the rest on its next pass.
    pub fn entries(&self, backend: &Backend, session: &str) -> Vec<Entry> {
        self.need_session(session);
        match self.maps.sessions.get(session).or(self.extra.get(session)) {
            Some(entries) => entries.clone(),
            // A lazy index reads it on its next pass.
            None if self.lazy.is_some() => Vec::new(),
            None => read::read_session(backend, session),
        }
    }

    /// An entry as `list` and `show` print it: the stored decision, its
    /// status, and what R20 and R21 add: the winning reversal of a reversed
    /// decision, the winner a refused reversal lost to, an escalation's
    /// effect, and the decisions whose `basis` names a reversed acceptance.
    /// `holder` is the session whose directory the entry was read from.
    pub fn entry_json(&self, holder: &str, entry: &Entry, scope: &Scope<'_>) -> Value {
        let mut out = entry.to_json();
        let Entry::Decision(body) = entry else {
            return out;
        };
        out["status"] = json!(self.status(body));
        if body.kind == "escalate" || body.kind == "readdress" {
            if let Some(r) = body.subject.get("recipient").and_then(Value::as_str) {
                out["recipient"] = body::Recipient::parse(r).to_json();
            }
            if body.subject.contains_key("packet") {
                out["prompt_header"] = json!(super::prompt::tag(&super::questions::identity(body)));
            }
        }
        if super::questions::is_question(body) {
            super::questions::add_need_fields(&mut out, body);
            super::questions::add_raised_in(&mut out, body);
        }
        if body.kind == "answer" {
            for f in ["option", "meaning"] {
                if let Some(v) = body.subject.get(f) {
                    out[f] = v.clone();
                }
            }
        }
        let by = super::questions::settled_by(body);
        let program = by.settled_by == super::questions::settled::PERSON_PROGRAM;
        if body.kind == "answer" {
            out["settled_by"] = json!(by.settled_by);
            if let Some(p) = by.program {
                out["program"] = json!(p);
            }
        }
        if program {
            // A program answer reads `program` whether or not this host's
            // note lists it: `counted` says whether it counts here.
            out["reading"] = json!(by.reading);
        }
        if let Some(p) = &body.prompt {
            out["evidence"] = json!(p.evidence());
        }
        if body.prompt.is_some() && !program {
            // The stored mark reads verified only in the session directory
            // of the host that checked the prompt; a copy that arrived by
            // import or by a pull, or under another name, reads it as a
            // remote session's answer. The record isn't opened. An answer
            // carrying an attestation reads by it instead, on any machine:
            // verified only when a key this machine trusts signed it.
            let verdict = super::attest::verdict_in(self, scope.backend, body);
            if body.kind == "answer" {
                out["attestation"] = super::attest::reading_json(body, &verdict);
            }
            let verified = match &body.attestation {
                Some(_) => verdict.verified(),
                None => verified_in(scope.backend, holder, body),
            };
            if verified {
                out["reading"] = json!(super::prompt::VERIFIED);
            } else {
                out["reading"] = json!(super::prompt::REMOTE_READING);
                out["decision"]["prompt"]["mark"] =
                    json!(super::decider::Sourced::observed(super::prompt::REMOTE));
            }
        }
        if body.kind == "answer" || body.kind == "readdress" {
            // Whether the entry counts toward its question, judged now
            // against the question's current history; the stored status
            // stays as it is.
            let judged = super::questions::judge_entry(self, scope.backend, body);
            out["counted"] = json!(judged.counted);
            if let Some(r) = judged.reason {
                out["reason"] = json!(r);
            }
            if let Some(g) = judged.governs {
                out["governs"] = json!(g);
            }
        }
        if self.after_fence(body) {
            // Written after the fence: it reads refused and nothing more.
            out["after_fence"] = json!(true);
            return out;
        }
        match body.kind.as_str() {
            "refused" => {}
            "reverse" => {
                let Some(t) = &body.target else { return out };
                let win = self.winner_of(&t.id, &t.decision);
                match win {
                    Some(w) if !same(w, body) => out["winner"] = json!(reference(w)),
                    _ => {
                        let original = match self.find(&t.name, &t.decision) {
                            Some(Entry::Decision(o)) if o.session.id == t.id => Some(o),
                            _ => None,
                        };
                        if original.is_some_and(|o| is_acceptance(o)) {
                            out["affected"] = json!(scope.dependents(self, &t.name, &t.decision));
                        }
                    }
                }
            }
            _ => {
                let Some(w) = self.winner_of(&body.session.id, &body.id) else {
                    return out;
                };
                out["reversed_by"] = reversal_json(w);
                if is_acceptance(body) {
                    out["affected"] = json!(scope.dependents(self, &body.session.name, &body.id));
                }
                if let Some(effect) = effect(body, w) {
                    out["effect"] = effect;
                }
            }
        }
        out
    }
}

fn is_acceptance(b: &DecisionBody) -> bool {
    b.kind == "accept" && b.outcome == "accepted"
}

/// The winning reversal as a reversed decision names it (R20, R44).
pub(crate) fn reversal_json(w: &DecisionBody) -> Value {
    let mut out = json!({
        "session": w.session.name,
        "id": w.id,
        "time": w.time,
        "decider": w.decider,
        "reason": w.reason,
        "standing": w.standing,
        "path": w.path,
    });
    if let Some(c) = &w.compensating {
        out["compensating"] = json!(c);
    }
    if let Some(r) = &w.replacement {
        out["replacement"] = json!(r);
    }
    out
}

/// What reversing an escalation means for its question (R21).
fn effect(body: &DecisionBody, w: &DecisionBody) -> Option<Value> {
    let question = body.subject.get("question")?.clone();
    match body.kind.as_str() {
        "escalate" => Some(json!({
            "question": question,
            "withdrawn": true,
            "recipient": body.subject.get("recipient"),
        })),
        "decline-escalation" => Some(json!({
            "question": question,
            "escalated_to": w.session.name,
        })),
        _ => None,
    }
}

/// The sessions R21's dependents are looked for in: the lister's own
/// session and every session below it, walked only when needed.
pub struct Scope<'a> {
    backend: &'a Backend,
    root: String,
    sessions: OnceCell<Vec<String>>,
}

impl<'a> Scope<'a> {
    pub fn new(backend: &'a Backend, root: &str) -> Self {
        Self {
            backend,
            root: root.to_string(),
            sessions: OnceCell::new(),
        }
    }

    fn sessions(&self) -> &[String] {
        self.sessions.get_or_init(|| {
            let mut all = vec![self.root.clone()];
            all.extend(read::sessions_below(self.backend, &self.root));
            all
        })
    }

    /// The decisions in scope whose `basis` names `session`'s `id`.
    pub fn dependents(&self, index: &Index, session: &str, id: &str) -> Vec<BasisRef> {
        let named = BasisRef {
            session: session.to_string(),
            id: id.to_string(),
        };
        let mut out = Vec::new();
        for s in self.sessions() {
            for entry in index.entries(self.backend, s) {
                if let Entry::Decision(b) = entry {
                    if b.basis.contains(&named) {
                        out.push(reference(&b));
                    }
                }
            }
        }
        out
    }
}

/// `koto decisions list <session> --format v1`, or with `below` the
/// decisions of every session below `session`. Each status comes from the
/// reversals found anywhere in the local store (R19, R20), read from the
/// bucket as far as the printed entries look ([`Index::printing`]).
pub fn list(backend: &Backend, session: &str, below: bool, filters: &read::Filters) -> Value {
    let sessions = if below {
        read::sessions_below(backend, session)
    } else {
        vec![session.to_string()]
    };
    Index::printing(backend, |index| {
        list_from(index, backend, session, &sessions, below, filters)
    })
}

fn list_from(
    index: &Index,
    backend: &Backend,
    session: &str,
    sessions: &[String],
    below: bool,
    filters: &read::Filters,
) -> Value {
    let mut entries: Vec<(String, Entry)> = sessions
        .iter()
        .flat_map(|s| {
            index
                .entries(backend, s)
                .into_iter()
                .map(move |e| (s.clone(), e))
        })
        .filter(|(_, e)| match e {
            Entry::Decision(body) => filters.matches(body),
            Entry::Unreadable { .. } => true,
        })
        .collect();
    entries.sort_by_key(|(_, e)| read::sort_key(e));
    let scope = Scope::new(backend, session);
    let mut out = json!({
        "v": FORMAT_VERSION,
        "session": session,
        "decisions": entries
            .iter()
            .map(|(holder, e)| index.entry_json(holder, e, &scope))
            .collect::<Vec<_>>(),
    });
    if below {
        out["below"] = json!(true);
        out["sessions"] = json!(sessions);
    }
    out
}

/// `koto decisions show <session> <id>`: the entry for `id`, or `None`
/// when the session holds no file of that name in either area.
pub fn show(backend: &Backend, session: &str, id: &str) -> Option<Value> {
    let local = OnceCell::new();
    Index::printing(backend, |index| {
        show_from(index, &local, backend, session, id)
    })
}

fn show_from(
    index: &Index,
    local: &OnceCell<Index>,
    backend: &Backend,
    session: &str,
    id: &str,
) -> Option<Value> {
    let entries = index.entries(backend, session);
    let found = entries.iter().find(|e| match e {
        Entry::Decision(body) => body.id == id,
        Entry::Unreadable { id: Some(i), .. } => i == id,
        Entry::Unreadable { id: None, .. } => false,
    });
    let whole_session_unreadable = entries
        .iter()
        .find(|e| matches!(e, Entry::Unreadable { id: None, .. }));
    let entry = found.or(whole_session_unreadable)?;
    let mut out = index.entry_json(session, entry, &Scope::new(backend, session));
    out["v"] = json!(FORMAT_VERSION);
    out["id"] = json!(id);
    if let Entry::Decision(body) = entry {
        if super::attempts::is_provisional(body) {
            // The review comes from the local store, as `decisions
            // attempts` reads it, so the two never disagree; whether it is
            // reversed follows the `status` this response prints.
            let reading = if matches!(backend, Backend::Cloud(_)) {
                local.get_or_init(|| Index::scan(backend, false))
            } else {
                index
            };
            out["review"] = super::attempts::review(backend, index, reading, body);
        }
    }
    Some(out)
}

/// Whether this host checked the prompt of answer `body`, as held in
/// session `holder`'s directory: the host-local note there lists it,
/// sealed to this host's identity (DESIGN-decision-record.md, "A person's
/// answer and the question content area").
pub fn verified_in(backend: &Backend, holder: &str, body: &DecisionBody) -> bool {
    super::prompt::verified_here(
        crate::koto_home::koto_home().as_deref(),
        &crate::session::SessionBackend::session_dir(backend, holder),
        holder,
        body,
    )
}

/// Where a reversal is recorded and the standing it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub session: String,
    pub standing: &'static str,
    pub path: Vec<PathStep>,
}

/// Whether `session` is the original's deciding session or on the chain
/// the original recorded.
fn on_chain(original: &DecisionBody, session: &str) -> bool {
    session == original.session.name || above(original, session)
}

fn above(original: &DecisionBody, session: &str) -> bool {
    original.chain.links.iter().any(|l| l.session == session)
}

/// R17's rules, for a reversal recorded in `recorded_in` by `decider`.
fn rule_matches(original: &DecisionBody, recorded_in: &str, decider: &Decider) -> bool {
    if recorded_in == original.session.name {
        return match (&original.decider, decider) {
            (Decider::Session { .. }, Decider::Session { .. }) => true,
            (Decider::Check { name: a, .. }, Decider::Check { name: b, .. }) => a.value == b.value,
            (Decider::Person { .. }, Decider::Person { .. }) => true,
            _ => false,
        };
    }
    if !above(original, recorded_in) {
        return false;
    }
    // From above: a person through the session for any original, and the
    // session alone for an original decided by a session or a check.
    matches!(
        (&original.decider, decider),
        (_, Decider::Person { .. })
            | (
                Decider::Session { .. } | Decider::Check { .. },
                Decider::Session { .. }
            )
    )
}

/// Judge a reversal of `original` by `decider`, whose session is
/// `reverser` and whose anchor, if any, is `anchor`. Returns where it is
/// recorded and its standing, or the reason it is refused.
pub fn judge(
    store: &dyn SessionBackend,
    original: &DecisionBody,
    reverser: &str,
    decider: &Decider,
    anchor: Option<&str>,
) -> Result<Placement, &'static str> {
    let live = Live {
        path_to: &|to: &str| chain::path(store, &original.session.name, to),
        chain_incomplete: &|| chain::snapshot(store, &original.session.name).incomplete,
        reverser_below: &|| {
            chain::snapshot(store, reverser)
                .links
                .iter()
                .any(|l| l.session == original.session.name)
        },
        hops_to: &|from: &str, to: &str| chain::hops_to(store, from, to),
    };
    place(original, reverser, decider, anchor, &live)
}

/// What [`place`] reads from the links as they stand now, each asked only
/// when needed.
pub struct Live<'a> {
    /// The steps the walk from the original's session takes to reach a
    /// session, or `None` when it doesn't reach it.
    pub path_to: &'a dyn Fn(&str) -> Option<Vec<PathStep>>,
    /// Whether the walk from the original's session is incomplete now.
    pub chain_incomplete: &'a dyn Fn() -> bool,
    /// Whether the original's deciding session is on the reverser's chain.
    pub reverser_below: &'a dyn Fn() -> bool,
    /// How the supersede hops followed forward from a chain session reach
    /// a session ([`chain::hops_to`]).
    pub hops_to: &'a dyn Fn(&str, &str) -> chain::Reach,
}

/// What following supersede hops from the original's chain found for a
/// reverser off it (R39, R40).
enum Succession {
    /// A confirmed reach with a rule that matches and a live path.
    Placed(Placement),
    /// A rule would match only through a hop koto can't confirm.
    Unconfirmed,
    /// A confirmed reach, but no rule gives standing.
    NoRule,
    /// A reach only through a hop koto can't confirm, where no rule would
    /// give standing either: refused, and never asserted (R40).
    UnconfirmedNoRule,
    /// No hop from the chain reaches it.
    Off,
}

/// Look for a session on the original's chain (its own session, then its
/// recorded links in order) whose supersede hops reach the reverser, or
/// else its anchor. The one reached stands exactly in that session's
/// position: R17's rules apply as if the reversal were recorded there, and
/// the path is the live walk from the original to it plus one step per
/// hop. The reversal is recorded in the session reached. The successor's
/// own links are never followed.
fn succession(
    original: &DecisionBody,
    reverser: &str,
    decider: &Decider,
    anchor: Option<&str>,
    live: &Live<'_>,
) -> Succession {
    let chain_sessions: Vec<&str> = std::iter::once(original.session.name.as_str())
        .chain(original.chain.links.iter().map(|l| l.session.as_str()))
        .collect();
    let mut found = Succession::Off;
    for cand in std::iter::once(reverser).chain(anchor) {
        for &c in &chain_sessions {
            if c == cand {
                continue;
            }
            match (live.hops_to)(c, cand) {
                chain::Reach::No => {}
                chain::Reach::Unconfirmed => {
                    if rule_matches(original, c, decider) {
                        found = Succession::Unconfirmed;
                    } else if matches!(found, Succession::Off | Succession::NoRule) {
                        found = Succession::UnconfirmedNoRule;
                    }
                }
                chain::Reach::Confirmed(hops) => {
                    if !rule_matches(original, c, decider) {
                        if matches!(found, Succession::Off) {
                            found = Succession::NoRule;
                        }
                        continue;
                    }
                    let base = if c == original.session.name {
                        Some(Vec::new())
                    } else {
                        (live.path_to)(c)
                    };
                    if let Some(mut path) = base {
                        path.extend(hops);
                        return Succession::Placed(Placement {
                            session: cand.to_string(),
                            standing: VERIFIED,
                            path,
                        });
                    }
                    if matches!(found, Succession::Off) {
                        found = Succession::NoRule;
                    }
                }
            }
        }
    }
    found
}

/// [`judge`] over facts already read.
///
/// A reversal is `verified` only when an R17 rule matches and, for a
/// session above, the live walk from the original reaches the recording
/// session, so the path it records is one the links hold now. When the
/// recorded chain lists a session the live walk no longer reaches, no
/// rule gives standing: the reversal is `asserted` if the chain, recorded
/// or live, is incomplete and the reverser isn't below the original, and
/// refused otherwise.
///
/// A reverser (or anchor) off the chain that a chain session's confirmed
/// supersede hops reach is judged in that session's position (R39, R43),
/// and one reached only through an unconfirmed hop is refused
/// `supersede_unconfirmed` before the asserted fallback is considered
/// (R40).
pub fn place(
    original: &DecisionBody,
    reverser: &str,
    decider: &Decider,
    anchor: Option<&str>,
    live: &Live<'_>,
) -> Result<Placement, &'static str> {
    let recorded_in = if on_chain(original, reverser) {
        Some(reverser)
    } else {
        anchor.filter(|a| on_chain(original, a))
    };
    if let Some(r) = recorded_in {
        if rule_matches(original, r, decider) {
            let path = if r == original.session.name {
                Some(Vec::new())
            } else {
                (live.path_to)(r)
            };
            if let Some(path) = path {
                return Ok(Placement {
                    session: r.to_string(),
                    standing: VERIFIED,
                    path,
                });
            }
        }
    }
    // Off the chain: a later member of a chain session's run stands in
    // its position (R39). An unconfirmed hop gives no standing and is
    // never asserted (R40), so it is refused before the fallback below.
    let mut through_hop = false;
    if recorded_in.is_none() {
        match succession(original, reverser, decider, anchor, live) {
            Succession::Placed(p) => return Ok(p),
            Succession::Unconfirmed => return Err(reasons::SUPERSEDE_UNCONFIRMED),
            Succession::UnconfirmedNoRule => return Err(reasons::NO_STANDING),
            Succession::NoRule => through_hop = true,
            Succession::Off => {}
        }
    }
    // No rule gave standing. Beyond a broken chain the reversal is
    // asserted, unless the reverser sits below the original's deciding
    // session.
    if reverser != original.session.name
        && (original.chain.incomplete || (live.chain_incomplete)())
        && !(live.reverser_below)()
    {
        return Ok(Placement {
            session: reverser.to_string(),
            standing: ASSERTED,
            path: Vec::new(),
        });
    }
    Err(if recorded_in.is_some() || through_hop {
        reasons::NO_STANDING
    } else {
        reasons::NOT_ON_CHAIN
    })
}

/// What a decision written in `session` stamps from its state file.
pub struct Stamp {
    pub session: SessionRef,
    pub state: String,
    pub log_seq: u64,
    /// The writer koto stamps (`written_by`): [`super::route::writer_anchor`].
    pub written_by: String,
}

/// Read `session`'s header id, current state and last log sequence.
pub fn stamp(backend: &Backend, session: &str) -> Result<Stamp, DecisionError> {
    let (header, events) = backend.read_events(session).map_err(|e| {
        DecisionError::new(
            "decision_write_failed",
            format!("'{session}' can't be read: {e}"),
        )
    })?;
    Ok(Stamp {
        session: SessionRef {
            name: session.to_string(),
            id: header.session_id,
        },
        state: crate::engine::persistence::derive_state_from_log(&events).unwrap_or_default(),
        log_seq: events.last().map(|e| e.seq).unwrap_or(0),
        written_by: super::route::writer_anchor(backend, session),
    })
}

/// What a `refused` reversal records beyond its decider.
pub struct RefusedReversal {
    /// `<session>:<id>` of the decision the reversal was aimed at.
    pub aimed_at: String,
    pub target: Option<Target>,
    pub reason: String,
    pub refusal: Refusal,
}

/// The body of a `refused` reversal with id `id` in `stamp`'s session.
pub fn refused_body(
    id: &str,
    stamp: &Stamp,
    decider: Decider,
    authority: Authority,
    chain: chain::ChainSnapshot,
    what: RefusedReversal,
) -> Result<DecisionBody, DecisionError> {
    let subject = body::validate(&Request {
        kind: "refused".to_string(),
        outcome: "refused".to_string(),
        subject: vec![
            ("kind".to_string(), "reverse".to_string()),
            ("subject".to_string(), what.aimed_at),
        ],
        reason: Some(what.reason.clone()),
        ..Request::default()
    })?;
    Ok(DecisionBody {
        v: FORMAT_VERSION,
        id: id.to_string(),
        session: stamp.session.clone(),
        time: crate::engine::types::now_iso8601(),
        state: stamp.state.clone(),
        log_seq: stamp.log_seq,
        kind: "refused".to_string(),
        outcome: "refused".to_string(),
        subject,
        decider,
        authority,
        chain,
        basis: Vec::new(),
        evidence: Vec::new(),
        reason: Some(what.reason),
        tool_call: None,
        target: what.target,
        standing: None,
        path: None,
        compensating: None,
        replacement: None,
        refusal: Some(what.refusal),
        prompt: None,
        attestation: None,
        unsigned: None,
        raised_in: None,
        written_by: Some(stamp.written_by.clone()),
    })
}

/// Whether `session` already holds a `refused` for its reversal `lost`.
fn refusal_recorded(entries: &[Entry], lost: &BasisRef) -> bool {
    entries.iter().any(|e| match e {
        Entry::Decision(b) => b
            .refusal
            .as_ref()
            .is_some_and(|r| r.reversal.as_ref() == Some(lost)),
        _ => false,
    })
}

/// Record in `session` the `refused` for its reversal `lost`, which lost
/// to `winner`, unless one is already there. The decider and authority
/// are the losing reversal's.
pub fn record_lost(
    backend: &Backend,
    session: &str,
    lost: &DecisionBody,
    winner: &DecisionBody,
) -> Result<Option<DecisionBody>, DecisionError> {
    let lost_ref = reference(lost);
    let stamp = stamp(backend, session)?;
    let target = lost.target.clone();
    let aimed_at = target
        .as_ref()
        .map(|t| format!("{}:{}", t.name, t.decision))
        .unwrap_or_default();
    let written = store::write_in(backend, session, &Area::Decisions, |id| {
        if refusal_recorded(&read::read_session_with(backend, session, false), &lost_ref) {
            return Err(DecisionError::new(
                codes::DECISION_EXISTS,
                "already recorded",
            ));
        }
        refused_body(
            id,
            &stamp,
            lost.decider.clone(),
            lost.authority.clone(),
            chain::snapshot(backend, session),
            RefusedReversal {
                aimed_at: aimed_at.clone(),
                target: target.clone(),
                reason: format!("{} (aimed at {aimed_at})", lost_message(lost, winner)),
                refusal: Refusal {
                    reason: reasons::LOST_RACE.to_string(),
                    winner: Some(reference(winner)),
                    reversal: Some(lost_ref.clone()),
                },
            },
        )
    });
    match written {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.code == codes::DECISION_EXISTS => Ok(None),
        Err(e) => Err(e),
    }
}

/// R19's repeat check: for each reversal entered through `session` that
/// now loses to another reversal on this host, record in `session` the
/// `refused` naming the winner, once.
///
/// A reversal entered through `session` sits in `session` itself, or in
/// the anchor it was recorded in when `session` was off the original's
/// chain (R4). So the check looks in `session`, in the sessions on its
/// chain (its own anchor among them) and in the anchor `KOTO_ANCHOR`
/// names, keeping the reversals whose decider entered through `session`.
/// The refusal always goes in `session`: R19 puts it in the losing
/// reverser's own session, where its next decision command finds it.
///
/// Every command that writes a decision calls it for its session before
/// writing. It reads local copies only. A failure is reported on stderr
/// and otherwise dropped: the check runs before an unrelated decision and
/// must not block it.
pub fn settle(backend: &Backend, session: &str) {
    let own = read::read_session_with(backend, session, false);
    let mut holders: Vec<String> = chain::snapshot(backend, session)
        .links
        .into_iter()
        .map(|l| l.session)
        .collect();
    if let Some(anchor) = crate::session::anchor::anchor_from_env()
        .filter(|a| crate::session::anchor::is_anchor(backend, a))
    {
        holders.push(anchor);
    }
    holders.sort();
    holders.dedup();
    holders.retain(|h| h != session);
    let held: Vec<Entry> = holders
        .iter()
        .flat_map(|h| read::read_session_with(backend, h, false))
        .collect();
    let pending: Vec<&DecisionBody> = own
        .iter()
        .chain(held.iter())
        .filter_map(|e| match e {
            Entry::Decision(b) if b.kind == "reverse" => Some(&**b),
            _ => None,
        })
        .filter(|b| entered_through(&b.decider) == session)
        .filter(|b| !refusal_recorded(&own, &reference(b)))
        .collect();
    if pending.is_empty() {
        return;
    }
    let index = Index::scan(backend, false);
    for lost in pending {
        let Some(t) = &lost.target else { continue };
        if let Some(w) = index.winner_of(&t.id, &t.decision) {
            if !same(w, lost) {
                if let Err(e) = record_lost(backend, session, lost, w) {
                    eprintln!(
                        "koto: couldn't record in '{session}' that reversal {}:{} lost: {e}",
                        lost.session.name, lost.id
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decisions::chain::{ChainLink, ChainSnapshot};
    use crate::decisions::decider::{Entering, Source, Sourced};

    /// koto#846: the deadline's counting inside `concurrently` changes
    /// neither what it returns nor the order, and counts nothing when no
    /// deadline is armed (no unit test arms one).
    #[test]
    fn concurrently_keeps_its_results_and_order_and_counts_nothing_unarmed() {
        let jobs: Vec<usize> = (0..40).collect();
        let out = concurrently(jobs.clone(), |j| {
            // Later jobs finish first, so the threads complete out of order.
            std::thread::sleep(std::time::Duration::from_micros((40 - *j as u64) * 50));
            j * 3
        });
        let expected: Vec<(usize, usize)> = jobs.iter().map(|j| (*j, j * 3)).collect();
        assert_eq!(out, expected);
        assert_eq!(concurrently(vec![7usize], |j| j + 1), vec![(7, 8)]);
        assert!(concurrently(Vec::<usize>::new(), |j| *j).is_empty());
        assert_eq!(crate::read_deadline::counts(), (0, 0));
    }

    fn session_decider(s: &str) -> Decider {
        Decider::Session {
            session: Sourced::observed(s),
            harness: Sourced::observed(""),
            anchor: Sourced::observed(""),
            agent: Sourced::observed("unknown"),
            defaulted: false,
            unestablished: false,
            note: None,
        }
    }

    fn person(handle: &str, through: &str) -> Decider {
        Decider::Person {
            handle: Sourced::handed(handle),
            surface: "terminal".to_string(),
            link: None,
            entering: Entering {
                session: Sourced::observed(through),
                harness: Sourced::observed(""),
                anchor: Sourced::observed(""),
            },
            program: None,
        }
    }

    fn check(name: &str, session: &str) -> Decider {
        Decider::Check {
            name: Sourced::handed(name),
            session: Sourced::observed(session),
        }
    }

    fn body(session: &str, id: &str, kind: &str, decider: Decider, chain: &[&str]) -> DecisionBody {
        DecisionBody {
            v: FORMAT_VERSION,
            id: id.to_string(),
            session: SessionRef {
                name: session.to_string(),
                id: format!("{session}-id"),
            },
            time: "2026-11-10T00:00:00.000Z".to_string(),
            state: String::new(),
            log_seq: 0,
            kind: kind.to_string(),
            outcome: body::outcomes_of(kind).unwrap()[0].to_string(),
            subject: Default::default(),
            decider,
            authority: Authority {
                kind: "dispatch".to_string(),
                level: None,
                grants: Vec::new(),
                source: Source::Handed,
                dispatcher: "none".to_string(),
                run_mode: Sourced::observed("unknown"),
            },
            chain: ChainSnapshot {
                links: chain
                    .iter()
                    .map(|s| ChainLink {
                        session: s.to_string(),
                        via: "init".to_string(),
                    })
                    .collect(),
                incomplete: false,
            },
            basis: Vec::new(),
            evidence: Vec::new(),
            reason: None,
            tool_call: None,
            target: None,
            standing: None,
            path: None,
            compensating: None,
            replacement: None,
            refusal: None,
            prompt: None,
            attestation: None,
            unsigned: None,
            raised_in: None,
            written_by: None,
        }
    }

    fn reversal(session: &str, id: &str, time: &str, of: &DecisionBody) -> DecisionBody {
        let mut b = body(session, id, "reverse", session_decider(session), &[]);
        b.time = time.to_string();
        b.target = Some(Target {
            name: of.session.name.clone(),
            id: of.session.id.clone(),
            decision: of.id.clone(),
        });
        b.standing = Some(VERIFIED.to_string());
        b.path = Some(Vec::new());
        b
    }

    #[test]
    fn the_same_decider_and_a_session_above_have_standing() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["c"],
        );
        assert!(rule_matches(&w, "w", &session_decider("w")));
        assert!(rule_matches(&w, "c", &session_decider("c")));
        assert!(rule_matches(&w, "c", &person("dana", "c")));
        assert!(!rule_matches(&w, "x", &session_decider("x")));
        assert!(!rule_matches(&w, "w", &person("dana", "w")));

        let v = body("g", "000000000001", "verdict", check("grader", "g"), &["c"]);
        assert!(rule_matches(&v, "g", &check("grader", "g")));
        assert!(!rule_matches(&v, "g", &check("other", "g")));
    }

    #[test]
    fn a_session_alone_cannot_reverse_a_person() {
        let d = body(
            "d",
            "000000000001",
            "judgment",
            person("ana", "d"),
            &["top"],
        );
        assert!(!rule_matches(&d, "top", &session_decider("top")));
        assert!(rule_matches(&d, "top", &person("bea", "top")));
        assert!(rule_matches(&d, "d", &person("bea", "d")));
        assert!(!rule_matches(&d, "d", &session_decider("d")));
    }

    fn live<'a>(
        path_to: &'a dyn Fn(&str) -> Option<Vec<PathStep>>,
        chain_incomplete: &'a dyn Fn() -> bool,
    ) -> Live<'a> {
        Live {
            path_to,
            chain_incomplete,
            reverser_below: &|| false,
            hops_to: &|_, _| chain::Reach::No,
        }
    }

    #[test]
    fn a_session_above_is_verified_only_when_the_live_walk_reaches_it() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["c"],
        );
        let reached = |to: &str| Some(vec![PathStep::link("w", "init", to)]);
        let p = place(
            &w,
            "c",
            &session_decider("c"),
            None,
            &live(&reached, &|| false),
        )
        .unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert_eq!(p.session, "c");
        assert_eq!(p.path.len(), 1);

        // The recorded chain lists c, but the links no longer reach it.
        let unreached = |_: &str| None;
        assert_eq!(
            place(
                &w,
                "c",
                &session_decider("c"),
                None,
                &live(&unreached, &|| false)
            ),
            Err(reasons::NO_STANDING),
            "a complete chain that no longer reaches the reverser gives no standing"
        );
        let p = place(
            &w,
            "c",
            &session_decider("c"),
            None,
            &live(&unreached, &|| true),
        )
        .unwrap();
        assert_eq!(
            p.standing, ASSERTED,
            "past a broken live chain it is asserted"
        );
        assert_eq!(p.session, "c");
        assert!(p.path.is_empty());

        // The same session needs no walk.
        let p = place(
            &w,
            "w",
            &session_decider("w"),
            None,
            &live(&unreached, &|| false),
        )
        .unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert!(p.path.is_empty());
    }

    fn hop(fenced: &str, successor: &str) -> PathStep {
        PathStep {
            session: fenced.to_string(),
            via: chain::VIA_SUPERSEDE.to_string(),
            to: successor.to_string(),
            successor_id: Some(format!("{successor}-id")),
            actor: Some(crate::engine::types::SupersedeActor {
                claude_session: None,
                host: Some("h".to_string()),
                user: Some("u".to_string()),
            }),
            time: Some("2026-11-10T00:00:05.000Z".to_string()),
        }
    }

    fn never() -> bool {
        false
    }

    fn always() -> bool {
        true
    }

    static LINK_TO: fn(&str) -> Option<Vec<PathStep>> = link_to;
    static P_TO_S: fn(&str, &str) -> chain::Reach = p_to_s;
    static NEVER: fn() -> bool = never;
    static ALWAYS: fn() -> bool = always;

    /// Facts where the live walk reaches every session it is asked for
    /// with one link step and supersede hops reach as `hops_to` says.
    fn hops_live<'a>(
        hops_to: &'a dyn Fn(&str, &str) -> chain::Reach,
        chain_incomplete: &'a dyn Fn() -> bool,
    ) -> Live<'a> {
        Live {
            path_to: &LINK_TO,
            chain_incomplete,
            reverser_below: &NEVER,
            hops_to,
        }
    }

    fn p_to_s(from: &str, to: &str) -> chain::Reach {
        match (from, to) {
            ("p", "s") => chain::Reach::Confirmed(vec![hop("p", "s")]),
            ("p", "s2") => chain::Reach::Confirmed(vec![hop("p", "s"), hop("s", "s2")]),
            _ => chain::Reach::No,
        }
    }

    fn link_to(to: &str) -> Option<Vec<PathStep>> {
        Some(vec![PathStep::link("w", "leg", to)])
    }

    #[test]
    fn a_successor_stands_in_the_fenced_sessions_position() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["p", "x"],
        );
        let live = hops_live(&P_TO_S, &NEVER);
        let p = place(&w, "s", &session_decider("s"), None, &live).unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert_eq!(p.session, "s", "the reversal is recorded in the successor");
        assert_eq!(p.path, vec![PathStep::link("w", "leg", "p"), hop("p", "s")]);
        assert!(p.path[1].is_hop());
        assert_eq!(p.path[1].successor_id.as_deref(), Some("s-id"));
        assert!(p.path[1].actor.is_some() && p.path[1].time.is_some());

        // Two hops: both are named, in order.
        let p = place(&w, "s2", &session_decider("s2"), None, &live).unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert_eq!(
            p.path,
            vec![
                PathStep::link("w", "leg", "p"),
                hop("p", "s"),
                hop("s", "s2")
            ]
        );
    }

    #[test]
    fn a_successor_reverses_the_fenced_sessions_own_session_decision() {
        let own = body(
            "p",
            "000000000001",
            "judgment",
            session_decider("p"),
            &["x"],
        );
        let live = hops_live(&P_TO_S, &NEVER);
        let p = place(&own, "s", &session_decider("s"), None, &live).unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert_eq!(p.session, "s");
        assert_eq!(p.path, vec![hop("p", "s")]);
    }

    #[test]
    fn succession_does_not_change_who_may_reverse_a_person() {
        let persons = body("p", "000000000001", "judgment", person("ana", "p"), &["x"]);
        let live = hops_live(&P_TO_S, &NEVER);
        assert_eq!(
            place(&persons, "s", &session_decider("s"), None, &live),
            Err(reasons::NO_STANDING),
            "a later member, as a session, can't reverse a person"
        );
        let p = place(&persons, "s", &person("bea", "s"), None, &live).unwrap();
        assert_eq!(p.standing, VERIFIED);
        assert_eq!(p.session, "s");
        assert_eq!(p.path, vec![hop("p", "s")]);

        // Entered through the person's own session's successor from
        // above, too.
        let w_persons = body("w", "000000000002", "judgment", person("ana", "w"), &["p"]);
        assert_eq!(
            place(&w_persons, "s", &session_decider("s"), None, &live),
            Err(reasons::NO_STANDING)
        );
        let p = place(&w_persons, "s", &person("bea", "s"), None, &live).unwrap();
        assert_eq!(p.path.last(), Some(&hop("p", "s")));
    }

    #[test]
    fn a_successor_gains_nothing_beside_or_above_the_fenced_session() {
        let live = hops_live(&P_TO_S, &NEVER);
        // A sibling of P under X: no hop from Q's chain reaches S.
        let sibling = body(
            "q",
            "000000000001",
            "judgment",
            session_decider("q"),
            &["x"],
        );
        assert_eq!(
            place(&sibling, "s", &session_decider("s"), None, &live),
            Err(reasons::NOT_ON_CHAIN)
        );
        // The session above P.
        let above_p = body("x", "000000000001", "judgment", session_decider("x"), &[]);
        assert_eq!(
            place(&above_p, "s", &session_decider("s"), None, &live),
            Err(reasons::NOT_ON_CHAIN)
        );
    }

    #[test]
    fn an_unconfirmed_hop_is_refused_and_never_asserted() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["p"],
        );
        let unconfirmed = |from: &str, to: &str| match (from, to) {
            ("p", "s") => chain::Reach::Unconfirmed,
            _ => chain::Reach::No,
        };
        // A broken chain would assert a reverser off it; an unconfirmed
        // hop comes first.
        for incomplete in [&NEVER, &ALWAYS] {
            let live = hops_live(&unconfirmed, incomplete);
            assert_eq!(
                place(&w, "s", &session_decider("s"), None, &live),
                Err(reasons::SUPERSEDE_UNCONFIRMED)
            );
        }
        let mut broken = w.clone();
        broken.chain.incomplete = true;
        let live = hops_live(&unconfirmed, &ALWAYS);
        assert_eq!(
            place(&broken, "s", &session_decider("s"), None, &live),
            Err(reasons::SUPERSEDE_UNCONFIRMED)
        );
        // Where no rule would match even through the hop (a session alone
        // against a person's decision), the reversal is still never
        // asserted, however broken the chain.
        let mut ruling = body("w", "000000000002", "judgment", person("ana", "w"), &["p"]);
        ruling.chain.incomplete = true;
        assert_eq!(
            place(&ruling, "s", &session_decider("s"), None, &live),
            Err(reasons::NO_STANDING)
        );
    }

    #[test]
    fn a_decision_past_the_fences_cutoff_reads_refused_and_wins_nothing() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["p"],
        );
        let before = body("p", "000000000001", "judgment", session_decider("p"), &[]);
        let after = body("p", "000000000002", "judgment", session_decider("p"), &[]);
        let late = reversal("p", "000000000003", "2026-11-10T00:00:01.000Z", &w);
        let sessions: BTreeMap<String, Vec<Entry>> = [
            ("w".to_string(), vec![Entry::Decision(Box::new(w.clone()))]),
            (
                "p".to_string(),
                [&before, &after, &late]
                    .into_iter()
                    .map(|b| Entry::Decision(Box::new(b.clone())))
                    .collect(),
            ),
        ]
        .into_iter()
        .collect();
        let cut = |through: Option<&str>| {
            Index::from_sessions_cut(
                sessions.clone(),
                [("p".to_string(), through.map(str::to_string))]
                    .into_iter()
                    .collect(),
            )
        };
        let index = cut(Some("000000000001"));
        assert_eq!(index.status(&before), "in-effect");
        assert_eq!(index.status(&after), "refused");
        assert_eq!(index.status(&late), "refused");
        assert!(index.winner_of("w-id", "000000000001").is_none());
        assert_eq!(
            index.status(&w),
            "in-effect",
            "a late reversal blocks nothing"
        );

        let index = cut(None);
        assert_eq!(index.status(&before), "refused", "a null cutoff saw none");

        // Without a marker the same reversal wins.
        let index = Index::from_sessions(sessions.clone());
        assert_eq!(index.status(&w), "reversed");
        assert_eq!(index.status(&after), "in-effect");
    }

    #[test]
    fn the_fenced_filter_keeps_reversals_with_a_hop_from_that_session() {
        let w = body(
            "w",
            "000000000001",
            "judgment",
            session_decider("w"),
            &["p"],
        );
        let mut through = reversal("s", "000000000001", "2026-11-10T00:00:01.000Z", &w);
        through.path = Some(vec![PathStep::link("w", "leg", "p"), hop("p", "s")]);
        let mut direct = reversal("p", "000000000001", "2026-11-10T00:00:01.000Z", &w);
        direct.path = Some(vec![PathStep::link("w", "leg", "p")]);
        let filters = read::Filters {
            fenced: Some("p".to_string()),
            ..read::Filters::default()
        };
        assert!(filters.matches(&through));
        assert!(!filters.matches(&direct), "a link step from p isn't a hop");
        assert!(!filters.matches(&w));
        let other = read::Filters {
            fenced: Some("s".to_string()),
            ..read::Filters::default()
        };
        assert!(!other.matches(&through));

        // A body written before hops were recorded still parses.
        let old = r#"{"session":"w","via":"leg","to":"p"}"#;
        let step: PathStep = serde_json::from_str(old).unwrap();
        assert_eq!(step, PathStep::link("w", "leg", "p"));
        assert!(!serde_json::to_string(&step).unwrap().contains("actor"));
    }

    #[test]
    fn the_earliest_reversal_wins_then_the_session_name_then_the_id() {
        let o = body(
            "c",
            "000000000001",
            "judgment",
            session_decider("c"),
            &["a", "b"],
        );
        let a = reversal("a", "000000000001", "2026-11-10T00:00:02.000Z", &o);
        let b = reversal("b", "000000000001", "2026-11-10T00:00:01.000Z", &o);
        assert!(same(winner([&a, &b]).unwrap(), &b));
        assert!(same(winner([&b, &a]).unwrap(), &b));
        let b = reversal("b", "000000000001", "2026-11-10T00:00:02.000Z", &o);
        assert!(same(winner([&b, &a]).unwrap(), &a));
        let a2 = reversal("a", "000000000002", "2026-11-10T00:00:02.000Z", &o);
        assert!(same(winner([&a2, &b, &a]).unwrap(), &a));
    }

    #[test]
    fn statuses_follow_the_race() {
        let o = body(
            "c",
            "000000000001",
            "judgment",
            session_decider("c"),
            &["a", "b"],
        );
        let a = reversal("a", "000000000001", "2026-11-10T00:00:02.000Z", &o);
        let b = reversal("b", "000000000001", "2026-11-10T00:00:01.000Z", &o);
        let sessions = [("a", &a), ("b", &b), ("c", &o)]
            .into_iter()
            .map(|(s, b)| (s.to_string(), vec![Entry::Decision(Box::new(b.clone()))]))
            .collect();
        let index = Index::from_sessions(sessions);
        assert_eq!(index.status(&o), "reversed");
        assert_eq!(index.status(&b), "in-effect");
        assert_eq!(index.status(&a), "refused");
    }

    #[test]
    fn equal_times_go_to_the_reverser_name_not_the_holder() {
        let o = body(
            "c",
            "000000000001",
            "judgment",
            session_decider("c"),
            &["anchor-a", "anchor-b"],
        );
        let time = "2026-11-10T00:00:01.000Z";
        // Held in anchors whose names sort the other way round from the
        // sessions that entered the reversals through them.
        let mut by_zed = reversal("anchor-a", "000000000001", time, &o);
        by_zed.decider = session_decider("zed");
        let mut by_amy = reversal("anchor-b", "000000000001", time, &o);
        by_amy.decider = person("dana", "amy");
        for order in [[&by_zed, &by_amy], [&by_amy, &by_zed]] {
            assert!(same(winner(order).unwrap(), &by_amy));
        }
        let sessions = [("anchor-a", &by_zed), ("anchor-b", &by_amy), ("c", &o)]
            .into_iter()
            .map(|(s, b)| (s.to_string(), vec![Entry::Decision(Box::new(b.clone()))]))
            .collect();
        let index = Index::from_sessions(sessions);
        assert!(same(
            index.winner_of("c-id", "000000000001").unwrap(),
            &by_amy
        ));
        assert_eq!(index.status(&o), "reversed");
        assert_eq!(index.status(&by_amy), "in-effect");
        assert_eq!(index.status(&by_zed), "refused");
        assert!(lost_message(&by_zed, &by_amy).contains("reverser session name"));
    }

    #[test]
    fn equal_names_and_ids_in_two_sessions_are_two_decisions() {
        let moved = body("cp", "000000000001", "judgment", session_decider("cp"), &[]);
        let mut new = moved.clone();
        new.session.id = "cp-new-id".to_string();
        assert!(!same(&moved, &new));
        assert!(same(&moved, &moved.clone()));
        // A fence on the moved session doesn't cut off the new one's.
        let index = Index::from_sessions_cut(
            [("cp_r1", &moved), ("cp", &new)]
                .into_iter()
                .map(|(s, b)| (s.to_string(), vec![Entry::Decision(Box::new(b.clone()))]))
                .collect(),
            [("cp-id".to_string(), None)].into_iter().collect(),
        );
        assert_eq!(index.status(&moved), "refused");
        assert_eq!(index.status(&new), "in-effect");
    }

    /// Whose a stored body is: the session's id decides, and the name only
    /// when there is no id to compare.
    #[test]
    fn a_body_is_the_sessions_own_by_id_whatever_its_name() {
        use koto_session_reader::decisions::entry::{
            read_listed_owned, Area, Found, Listing, OwnIds,
        };
        let b = body("cp", "000000000001", "judgment", session_decider("cp"), &[]);
        let bytes = serde_json::to_vec(&b).unwrap();
        let absorbing = |session: &str, header: Option<&str>, absorbed: &[(&str, &str)]| {
            let pair = |(name, id): &(&str, &str)| (name.to_string(), id.to_string());
            let listing = Listing {
                found: vec![Found {
                    area: Area::Decisions,
                    name: b.id.clone(),
                    bytes: Some(Ok(bytes.clone())),
                }],
                ..Default::default()
            };
            let own = OwnIds {
                header: header.map(str::to_string),
                absorbed: absorbed.iter().map(pair).collect(),
                imported: None,
            };
            match read_listed_owned(session, listing, || own).remove(0) {
                Entry::Decision(_) => Ok(()),
                Entry::Unreadable { reason, .. } => Err(reason),
            }
        };
        let read = |session: &str, header| absorbing(session, header, &[]);
        assert_eq!(read("cp", Some("cp-id")), Ok(()));
        assert_eq!(read("cp_r1", Some("cp-id")), Ok(()));
        let err = read("cp", Some("another-id")).unwrap_err();
        assert!(err.contains("session id isn't the session's"), "{err}");
        assert_eq!(read("cp", None), Ok(()));
        let err = read("cp_r1", None).unwrap_err();
        assert!(err.contains("names another session"), "{err}");

        // A session a replace took over counts by its id too, since it may
        // have been moved aside before; its name alone makes nothing one's own.
        for name in ["cp", "cp_r1"] {
            let pair = [(name, "cp-id")];
            assert_eq!(absorbing("cp_r1", Some("new-id"), &pair), Ok(()));
            assert_eq!(absorbing("cp_r1", None, &pair), Ok(()));
        }
        let err = absorbing("cp_r1", Some("new-id"), &[("cp", "old-id")]).unwrap_err();
        assert!(err.contains("session id isn't the session's"), "{err}");
        let err = absorbing("cp_r1", None, &[("cp", "old-id")]).unwrap_err();
        assert!(err.contains("names another session"), "{err}");
    }

    /// Only koto's own rename carries this host's notes, and only the lines
    /// that check out under the old name.
    #[test]
    fn a_rename_carries_the_hosts_notes_and_a_hand_copy_gains_none() {
        use crate::decisions::prompt::{carry_verified_here, note_verified_here, verified_here};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("koto");
        let dir = tmp.path().join("cp_r1");
        let b = body("cp", "000000000001", "judgment", session_decider("cp"), &[]);
        let area = dir.join("ctx/koto/decisions");
        std::fs::create_dir_all(&area).unwrap();
        std::fs::write(area.join(&b.id), serde_json::to_vec(&b).unwrap()).unwrap();
        note_verified_here(&home, &dir, "cp", &b).unwrap();
        let reads = |name: &str| verified_here(Some(&home), &dir, name, &b);
        assert!(!reads("cp_r1"));

        carry_verified_here(&home, &dir, "copy", "copy_r1").unwrap();
        assert!(!reads("copy_r1"));

        carry_verified_here(&home, &dir, "cp", "cp_r1").unwrap();
        assert!(reads("cp_r1"));
        assert!(reads("cp"), "a rename undone reads as it did");
    }

    /// A note koto finished is only added to. One cut short keeps its piece
    /// on a line of its own, and the lines before and after it are read.
    #[test]
    fn a_note_cut_short_hides_no_other() {
        use crate::decisions::prompt::{
            carry_verified_here, note_verified_here, verified_here, VERIFIED_HERE_FILE,
        };
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("koto");
        let dir = tmp.path().join("cp_r1");
        let area = dir.join("ctx/koto/decisions");
        std::fs::create_dir_all(&area).unwrap();
        let note = dir.join(VERIFIED_HERE_FILE);
        let answers = ["000000000001", "000000000002", "000000000003"]
            .map(|id| body("cp", id, "judgment", session_decider("cp"), &[]));
        // The line koto writes for each, in a file of its own.
        let lines = answers.each_ref().map(|b| {
            std::fs::write(area.join(&b.id), serde_json::to_vec(b).unwrap()).unwrap();
            std::fs::write(&note, "").unwrap();
            note_verified_here(&home, &dir, "cp", b).unwrap();
            std::fs::read_to_string(&note).unwrap()
        });
        assert!(lines.iter().all(|l| l.find('\n') == Some(l.len() - 1)));
        let noted = || std::fs::read_to_string(&note).unwrap();
        let reads = |name: &str| {
            let read = |b| verified_here(Some(&home), &dir, name, b);
            answers.each_ref().map(read)
        };

        std::fs::remove_file(&note).unwrap();
        note_verified_here(&home, &dir, "cp", &answers[0]).unwrap();
        note_verified_here(&home, &dir, "cp", &answers[1]).unwrap();
        assert_eq!(noted(), lines[..2].concat());

        let piece = &lines[1][..lines[1].len() / 2];
        std::fs::write(&note, format!("{}{piece}", lines[0])).unwrap();
        assert_eq!(reads("cp"), [true, false, false]);
        note_verified_here(&home, &dir, "cp", &answers[2]).unwrap();
        assert_eq!(noted(), format!("{}{piece}\n{}", lines[0], lines[2]));
        assert_eq!(reads("cp"), [true, false, true]);

        std::fs::write(&note, format!("{}{}{piece}", lines[0], lines[2])).unwrap();
        carry_verified_here(&home, &dir, "cp", "cp_r1").unwrap();
        assert_eq!(reads("cp_r1"), [true, false, true]);
        assert_eq!(reads("cp"), [true, false, true]);
    }
}
