//! The item rule of `koto session needed`: a path stays needed while a
//! session anchored under it holds an undecided item, whatever the
//! session's kind or status and whatever `--owner-ended` says.
//!
//! An item is any of these, for a session `S` under the path:
//!
//! - an open question or need `S` raised, or one its run's predecessors
//!   raised ([`chain::run_predecessors`]);
//! - an open question some other session raised that names `S` as its
//!   recipient, or that was passed up or carried to `S` since, whoever
//!   recorded that. Both routes find it by reading every session that holds
//!   decision areas ([`asked`]);
//! - a copy still owed from `S` (`fleet/owed-copies/<S's session id>/`
//!   holds a file, the directory the record-time writer spools into), or
//!   the mark `koto session ensure` leaves in `S` until it has checked that
//!   each of `S`'s records has its copy ([`unchecked`]): a run that stopped
//!   before that can't say which copies are missing. Both are read through
//!   [`owed`], as every place that keeps a session reads them;
//! - an accepted open copy in `S`'s reserved area (`ctx/koto/children/`),
//!   whether or not its child is still there. A copy that fails the
//!   membership check keeps nothing, but a record in it that koto refuses,
//!   or a copy that doesn't check out itself, still counts as said below.
//!
//! An item is closed by what `is_open` reads (an answer, a withdrawal, a
//! settle, an adoption whose original was answered). For an item read from
//! a session's own records, whichever session on this host recorded it
//! counts, unless that session recorded it after being superseded, and then
//! only on a question it raised itself after that. An item read from a copy
//! is judged without that rule, and only on the copies its holder accepted
//! and the holder's own entries: an answer that is in neither doesn't close
//! it.
//!
//! An item is closed also by an inherit or dismissal: a `moot` with a
//! disposition, aimed at the item, in the aimed entries of the session
//! responsible for `S`, or, for a copy, of the one responsible for the child
//! it came from. It counts there whenever it was recorded. A person's answer
//! read from an accepted copy closes the copy's item too, though the copy
//! shows it as attested: the bucket is trusted for consistency, not as a
//! security boundary, and a child whose original is gone would otherwise
//! be held until a person forced it.
//!
//! A question looks closed only as far as the records about it can be read.
//! When one of the sessions holding them, or a session under the path, is
//! damaged or half replaced, the verdict is that nothing can be decided,
//! unless something else keeps the path. A record koto refuses whose format
//! version it knows, and which names the question it is about, counts as
//! damage for that question alone ([`Refused`]), whether the question or the
//! refused record is read from a session's own records or from a copy
//! ([`Copied`]). A copy that doesn't check out itself, or sits at a key koto
//! can't read, can't be taken at its word, so it counts for every question.
//! The question rules also ask the store who continues, sits above or took
//! over whom, and pass over in silence what they can't read there. When they
//! read a question as closed, the files behind what they asked have to read
//! too, and every record about the question has to have reached them
//! ([`left_out`]). Otherwise nothing can be decided. The same goes for a
//! signed answer they passed over because the session that asked its question
//! isn't here, whatever it would have changed, unless every copied question
//! that reads as closed was dismissed or inherited ([`Copied::closed`]).
//! A record deleted outright leaves no trace to notice.
//!
//! A session outside the path whose records can't be read may have asked, or
//! moved a question to, anybody. Then nothing can be decided either, for any
//! path with a session under it that nothing else keeps, unless the refused
//! record shows it names nobody under the path. A session `koto session
//! replace` sealed is passed over only as far as a successor here holds the
//! same records ([`asked`]).
//!
//! Every read here is local. In this rule each session's decision areas, its spool
//! listing, its unchecked mark, its reserved area, and each responsible
//! session's entries are read at most once per call. A debug build prints
//! one stderr line for each of those under `KOTO_TEST_NEEDED_READ_PROBE`,
//! which the read-once tests count. The decision areas of a session that
//! succeeds one `koto session replace` sealed are listed again to compare the
//! two. When a question is judged, the names of
//! the directories the sessions' aimed records sit in are listed once too,
//! and the check of a question that looks closed ([`left_out`]) may read a
//! session's log, links, supersede marker and decisions again; none of these
//! prints a line. Nothing is written. Under the cloud backend a
//! session's reserved area is in the bucket, not here; the last look of
//! [`super::copies`] reads it there, when nothing found here keeps the path,
//! also when what is here leaves it undecided.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod asked;
pub(super) mod left_out;

use left_out::{anchors_of, fate, Broken, Fate, Noted};

use crate::decisions::body::{outcomes_of, DecisionBody, Target, MAX_BODY_BYTES};
use crate::decisions::children::orphaned::{
    disposed, open_copies, what_of, OpenCopies, OpenCopy, Source,
};
use crate::decisions::children::owed::{self, OwedRead};
use crate::decisions::children::read::{
    parse_copy, CopyKey, CopySource, PointerRead, Refusal, MAX_KEY_DEPTH,
};
use crate::decisions::children::settlers::Settlers;
use crate::decisions::children::{self, carry, unchecked, Decider, Kind, RecordPart};
use crate::decisions::marker;
use crate::decisions::questions::{self, Runs};
use crate::decisions::read::{self, fence_key, Entry};
use crate::decisions::route::{responsible_for, Responsible, StoreReads};
use crate::decisions::standing::{Index, QuestionIndex};
use crate::decisions::store::{is_target_id, Area, Found, Listing};
use crate::decisions::{is_decision_id, AIMED_AREA, COPIES_AREA, FORMAT_VERSION, REPLACED_PROBLEM};
use crate::session::hierarchy::is_session_entry;
use crate::session::local::LocalBackend;
use crate::session::path_index::Wait;
use crate::session::Backend;
use koto_session_reader::decisions::entry::{read_listed_owned, OwnIds};

/// The environment variable that turns the read probe on in a debug build.
pub const READ_PROBE_ENV: &str = "KOTO_TEST_NEEDED_READ_PROBE";

/// The kind of item a session's reserved area keeps while its entries
/// aren't all carried up to the session responsible for it.
pub const UNCARRIED: &str = "uncarried copies";

/// One undecided item that keeps the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// The session under the path the item belongs to.
    pub session: String,
    /// `question`, `need`, `owed copy` for a spooled copy and for copies
    /// not checked yet, or [`UNCARRIED`] for reserved-area entries not
    /// carried up yet.
    pub what: &'static str,
    /// `<raiser's session id>/<decision id>`, the spool file's name,
    /// [`unchecked::MARK`], or [`carry::MARK_KEY`].
    pub identity: String,
}

/// What the item rule found for the sessions under a path.
#[derive(Debug, Default)]
pub struct Verdict {
    /// The items that keep the path, in session order.
    pub kept: Vec<Kept>,
    /// The first read the rule needed but couldn't make, in the words of
    /// the line.
    pub unread: Option<String>,
    /// How many reads the rule couldn't make.
    pub unread_count: usize,
}

fn probe(what: &str, session: &str) {
    if cfg!(debug_assertions) && std::env::var_os(READ_PROBE_ENV).is_some() {
        eprintln!("koto: needed: read {what} {session}");
    }
}

/// A decision, as (its session's id, its own id).
type Key = (String, String);

/// A stored record koto refuses, and the decisions it says it is about.
pub(super) struct Refused {
    /// Its file name, when that is a decision id.
    id: Option<String>,
    /// Why koto refuses it.
    reason: String,
    /// `None` when what it is about can't be told, so it may be about any
    /// question.
    about: Option<Vec<Named>>,
    /// The sessions and anchors it may make a question wait on, or `None`
    /// when that can't be told ([`asked::may_name`]). Read, like
    /// `recorders`, only for a record that isn't `copied`.
    names: Option<BTreeSet<String>>,
    /// The session ids it gives for the session that recorded it, with
    /// `None` for a file that gives none.
    recorders: BTreeSet<Option<String>>,
    /// Whether its format version is one only a newer koto knows.
    newer: bool,
    /// Whether it was read from a copy: its number is then its recorder's,
    /// not one of the session holding the copy.
    copied: bool,
}

/// What a refused record can still be trusted to say of itself.
struct Named {
    target: Key,
    /// The name and session id it gives for the session that recorded it.
    recorder: (Option<String>, Option<String>),
    /// What is wrong with it and what helps, for the line.
    fault: Option<&'static str>,
}

/// What the refused record in `file` names, or `None` when it can't be
/// taken at its word: bytes that aren't JSON, a format version koto doesn't
/// know, where the fields may mean something else, no target, a body over
/// the size limit, or a name or target other than where it is filed. A question
/// is about itself, whatever it names, so one koto refuses isn't either.
fn named(file: &Found) -> Option<Named> {
    let bytes = file.bytes.as_ref()?.as_ref().ok()?;
    if bytes.len() > MAX_BODY_BYTES {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
    if body["v"].as_u64() != Some(u64::from(FORMAT_VERSION))
        || body["id"].as_str() != Some(file.name.as_str())
    {
        return None;
    }
    let kind = body["kind"].as_str().filter(|k| *k != "escalate")?;
    let target = (
        text(&body["target"]["id"]).filter(|t| is_target_id(t))?,
        text(&body["target"]["decision"]).filter(|d| is_decision_id(d))?,
    );
    if matches!(&file.area, Area::Aimed(dir) if *dir != target.0) {
        return None;
    }
    let recorder = (text(&body["session"]["name"]), text(&body["session"]["id"]));
    let fault = match (outcomes_of(kind), &file.area) {
        (None, _) => Some("has a kind this koto doesn't know; a newer koto may"),
        (Some(known), _) if !body["outcome"].as_str().is_some_and(|o| known.contains(&o)) => {
            Some("has an outcome this koto doesn't know; a newer koto may")
        }
        (_, Area::Copies(dir)) if recorder.1.as_ref() != Some(dir) => {
            Some("is filed under an id that it doesn't name; koto can't fix it")
        }
        _ => None,
    };
    Some(Named {
        target,
        recorder,
        fault,
    })
}

/// Whether the record in `file` gives a format version above koto's own.
fn newer_format(file: &Found) -> bool {
    let bytes = file.bytes.as_ref().and_then(|b| b.as_ref().ok());
    bytes
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
        .and_then(|body| body["v"].as_u64())
        .is_some_and(|v| v > u64::from(FORMAT_VERSION))
}

/// The entries among `entries` koto refuses, with what the files they were
/// read from, among `found`, say they are about. Two files can share an id,
/// and an entry doesn't say which it is, so it is about what either names;
/// a file koto read as one of `entries` isn't the refused one, unless the
/// same record is also filed where it doesn't belong.
fn refused_among(entries: &[Entry], found: &[Found]) -> Vec<Refused> {
    let accepted = |f: &Found| {
        let bytes = f.bytes.as_ref().and_then(|b| b.as_ref().ok());
        bytes
            .and_then(|b| DecisionBody::parse(b).ok())
            .is_some_and(|body| {
                let in_place = match &f.area {
                    Area::Copies(dir) => body.session.id == *dir,
                    _ => true,
                };
                in_place
                    && entries.iter().any(|e| match e {
                        Entry::Decision(b) => b.id == f.name && **b == body,
                        Entry::Unreadable { .. } => false,
                    })
            })
    };
    entries
        .iter()
        .filter_map(|e| match e {
            Entry::Unreadable { id, reason, .. } => {
                let files: Vec<&Found> = found
                    .iter()
                    .filter(|f| Some(&f.name) == id.as_ref() && !accepted(f))
                    .collect();
                let about = files.iter().map(|f| named(f));
                let names = files.iter().map(|f| asked::may_name(f));
                Some(Refused {
                    id: id.clone(),
                    reason: reason.clone(),
                    about: about
                        .collect::<Option<Vec<Named>>>()
                        .filter(|a| !a.is_empty()),
                    names: names
                        .collect::<Option<Vec<_>>>()
                        .filter(|n| !n.is_empty())
                        .map(|n| n.into_iter().flatten().collect()),
                    recorders: files.iter().map(|f| asked::recorder_of(f)).collect(),
                    newer: files.iter().any(|f| newer_format(f)),
                    copied: false,
                })
            }
            Entry::Decision(_) => None,
        })
        .collect()
}

/// The record `part` of a copy of `decider`'s, or what it says it is about
/// when koto refuses it. The copy reader takes records the store refuses,
/// and drops an aimed entry it can't match to the decider, so a record that
/// keeps a question open could be passed over without this check. It is the
/// store's own, made as if `decider` held the record, and the name must be
/// the decider's too, as the copy reader asks.
fn copied_record(part: &RecordPart, decider: &Decider) -> Result<DecisionBody, Box<Refused>> {
    let refused = |reason: String, file: Option<&Found>| {
        Box::new(Refused {
            id: Some(part.id.clone()).filter(|id| is_decision_id(id)),
            reason,
            about: file.and_then(named).map(|n| vec![n]),
            names: None,
            recorders: BTreeSet::new(),
            newer: file.is_some_and(newer_format),
            copied: true,
        })
    };
    let Some(area) = children::area_of_root(&part.area) else {
        return Err(refused("its area isn't one koto knows".to_string(), None));
    };
    let file = Found {
        area,
        name: part.id.clone(),
        bytes: Some(Ok(part.body.as_bytes().to_vec())),
    };
    let listing = Listing {
        found: vec![file.clone()],
        problem: None,
    };
    let own = || OwnIds {
        header: Some(decider.session_id.clone()),
        ..OwnIds::default()
    };
    let reason = match read_listed_owned(&decider.name, listing, own).pop() {
        Some(Entry::Decision(body)) if body.session.name == decider.name => return Ok(*body),
        Some(Entry::Decision(_)) => "the body names another session".to_string(),
        Some(Entry::Unreadable { reason, .. }) => reason,
        None => "it can't be read".to_string(),
    };
    Err(refused(reason, Some(&file)))
}

/// The copy at `key` as a refused record, when `bytes` don't check out as
/// one. The copy reader says so only while something vouches for the copy,
/// and what it is about can't be told.
fn refused_copy(key: &CopyKey, bytes: &[u8]) -> Option<Refused> {
    let reason = match parse_copy(key, bytes).err()? {
        Refusal::Invalid(why) => why.to_string(),
        Refusal::Unlinked(why) | Refusal::Unread(why) | Refusal::Unreadable(why) => why,
    };
    let version = match key.kind() {
        Kind::Bundle => children::BUNDLE_VERSION,
        Kind::Envelope => children::ENVELOPE_VERSION,
    };
    let newer = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .is_some_and(|copy| {
            let above = |v: &serde_json::Value, known: u32| {
                v.as_u64().is_some_and(|v| v > u64::from(known))
            };
            above(&copy["v"], version) || above(&copy["bundle"]["v"], children::BUNDLE_VERSION)
        });
    Some(Refused {
        id: Some(key.record_id.clone()),
        reason,
        about: None,
        names: None,
        recorders: BTreeSet::new(),
        newer,
        copied: true,
    })
}

/// A session's reserved area, keeping the records of the copies read
/// through it, so that what they hold is known without a second read: the
/// open-copy rule hands back the open ones alone. A copy the membership
/// check turns down is kept too, which can only leave more undecided.
pub(super) struct Copied<'a> {
    source: &'a dyn CopySource,
    records: RefCell<Vec<DecisionBody>>,
    /// The questions and needs copied, open or not.
    questions: RefCell<Vec<OpenCopy>>,
    /// The names at and above each decider's place, as its copy gives them.
    places: RefCell<BTreeSet<String>>,
    refused: RefCell<Vec<Refused>>,
}

impl<'a> Copied<'a> {
    pub(super) fn new(source: &'a dyn CopySource) -> Self {
        Copied {
            source,
            records: RefCell::new(Vec::new()),
            questions: RefCell::default(),
            places: RefCell::default(),
            refused: RefCell::new(Vec::new()),
        }
    }

    /// The anchors whose takeover may decide the copies read: those the
    /// copied records name, those `own`, the holder's entries, name about
    /// them (it may have passed a copied question up itself), and any at or
    /// above a decider's place, which the rules take from the copy and not
    /// from the store.
    pub(super) fn anchors(&self, own: &[Entry]) -> BTreeSet<String> {
        let records = self.records.borrow();
        let raisers: BTreeSet<&str> = records.iter().map(|b| b.session.id.as_str()).collect();
        let about = own.iter().filter_map(|e| match e {
            Entry::Decision(b) => {
                let to = b.target.as_ref()?;
                raisers.contains(to.id.as_str()).then_some(&**b)
            }
            _ => None,
        });
        let mut anchors = anchors_of(records.iter().chain(about));
        anchors.extend(self.places.borrow().iter().cloned());
        anchors
    }

    /// The questions copied that `judged`, the open-copy rule's answer,
    /// doesn't give as open, and `own`, the holder's entries, didn't dismiss
    /// or inherit. A signed answer passed over may be what would open one of
    /// these. One the rule gives as open keeps the path by itself, until the
    /// session responsible dismisses it, which counts whatever answers it.
    pub(super) fn closed(
        &self,
        judged: &Result<OpenCopies, String>,
        own: &[Entry],
    ) -> Vec<OpenCopy> {
        let open: BTreeSet<&str> = judged
            .iter()
            .flat_map(|copies| &copies.open)
            .map(|copy| copy.identity.as_str())
            .collect();
        let mut closed = self.questions.borrow().clone();
        closed.retain(|c| !open.contains(c.identity.as_str()) && !disposed(own, &c.identity));
        closed
    }

    /// The records of the copies read: each copied decision, and its
    /// decider's own entries aimed at it that were copied along. Those koto
    /// refuses come second.
    pub(super) fn into_records(self) -> (Vec<DecisionBody>, Vec<Refused>) {
        (self.records.into_inner(), self.refused.into_inner())
    }
}

impl CopySource for Copied<'_> {
    fn list(&self) -> Result<Vec<String>, String> {
        let keys = self.source.list()?;
        let unread = keys.iter().filter_map(|key| {
            Some(Refused {
                id: None,
                reason: CopyKey::parse(key).err()?.to_string(),
                about: None,
                names: None,
                recorders: BTreeSet::new(),
                newer: false,
                copied: true,
            })
        });
        self.refused.borrow_mut().extend(unread);
        Ok(keys)
    }

    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String> {
        let got = self.source.get_copy(key)?;
        let unsound = got.as_ref().and_then(|bytes| refused_copy(key, bytes));
        self.refused.borrow_mut().extend(unsound);
        let bundle = got.as_ref().and_then(|bytes| match key.kind() {
            Kind::Bundle => children::parse_bundle(bytes).ok(),
            Kind::Envelope => children::parse_envelope(bytes).ok()?.inner().ok(),
        });
        if let Some(bundle) = bundle {
            let above = bundle.decider.owner_chain.iter().map(|h| &h.name);
            self.places
                .borrow_mut()
                .extend(above.chain([&bundle.position.name]).cloned());
            let parts = std::iter::once(&bundle.record).chain(&bundle.aimed);
            for part in parts {
                match copied_record(part, &bundle.decider) {
                    Ok(body) => {
                        if questions::is_question(&body) {
                            let raiser = bundle.decider.clone();
                            self.questions.borrow_mut().push(OpenCopy {
                                identity: questions::identity(&body),
                                what: what_of(&body),
                                source: Source {
                                    prefix: raiser.prefix.clone(),
                                    name: raiser.name.clone(),
                                    session_id: raiser.session_id.clone(),
                                },
                                raiser,
                            });
                        }
                        self.records.borrow_mut().push(body);
                    }
                    Err(refused) => self.refused.borrow_mut().push(*refused),
                }
            }
        }
        Ok(got)
    }

    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead {
        self.source.get_pointer(child_prefix, child)
    }

    fn get_link(&self, child_prefix: &str, child: &str, session_id: &str) -> PointerRead {
        self.source.get_link(child_prefix, child, session_id)
    }

    fn get_mark(&self) -> PointerRead {
        self.source.get_mark()
    }
}

/// What the verdict on the questions judged rests on.
#[derive(Default)]
pub(super) struct Grounds {
    /// The questions, and every decision followed from them.
    followed: BTreeSet<Key>,
    /// Those of them that are questions, for the line.
    questions: BTreeSet<Key>,
    /// The decisions their records cite, as (session name, decision id).
    cited: BTreeSet<Key>,
    /// The copied records that are aimed at a decision, with that decision:
    /// no session here need hold them.
    aimed: BTreeSet<(Key, Key)>,
}

impl Grounds {
    /// Add the questions among `copied`, the records of the copies a
    /// session holds, and what they rest on among those copies and in
    /// `read`, the entries of the sessions relied on. [`judge_items`] follows
    /// the same relations from the questions on this host, session by
    /// session; one added there belongs here too.
    fn add_copied(&mut self, copied: &[DecisionBody], read: &[DecisionBody]) {
        let key = |b: &DecisionBody| (b.session.id.clone(), b.id.clone());
        let target = |b: &DecisionBody| {
            let t = b.target.as_ref()?;
            Some((t.id.clone(), t.decision.clone()))
        };
        let questions = copied.iter().filter(|b| questions::is_question(b));
        let mut follow: Vec<Key> = questions.map(key).collect();
        self.questions.extend(follow.iter().cloned());
        self.aimed
            .extend(copied.iter().filter_map(|b| Some((key(b), target(b)?))));
        let mut seen: BTreeSet<Key> = BTreeSet::new();
        while let Some(at) = follow.pop() {
            if !seen.insert(at.clone()) {
                continue;
            }
            for b in copied.iter().chain(read) {
                let to = target(b);
                if key(b) != at && to.as_ref() != Some(&at) {
                    continue;
                }
                follow.extend(to);
                follow.extend(
                    koto_session_reader::decisions::questions::adopted_from(b)
                        .map(|(sid, id)| (sid.into(), id.into())),
                );
                for c in &b.basis {
                    self.cited.insert((c.session.clone(), c.id.clone()));
                    let cites = |d: &&DecisionBody| d.id == c.id && d.session.name == c.session;
                    follow.extend(copied.iter().chain(read).filter(cites).map(key));
                }
            }
        }
        self.followed.extend(seen);
    }
}

/// The reads the rule makes, each at most once per call but for the
/// successors of a replaced session, which [`Reads::heirs`] and
/// [`Reads::read_replaced`] list again.
pub(super) struct Reads<'a> {
    backend: &'a Backend,
    entries: BTreeMap<String, Result<Vec<Entry>, String>>,
    /// The records in `entries` koto refuses, and those in the copies a
    /// session holds, by that session.
    refused: BTreeMap<String, Vec<Refused>>,
    /// What the sessions `koto session replace` sealed held. For one outside
    /// the path, `entries` gets what no successor holds
    /// ([`Reads::read_replaced`]).
    sealed: BTreeMap<String, Vec<Found>>,
    /// The sessions a verdict that a question is closed rests on, whose
    /// [`Reads::damage`] keeps it from being given.
    relied: BTreeSet<String>,
    /// The sessions of this host by the ids each one's records may carry,
    /// listed on first ask ([`by_id`]).
    holders: Option<BTreeMap<String, Vec<String>>>,
}

impl<'a> Reads<'a> {
    pub(super) fn new(backend: &'a Backend) -> Self {
        Reads {
            backend,
            entries: BTreeMap::new(),
            refused: BTreeMap::new(),
            sealed: BTreeMap::new(),
            relied: BTreeSet::new(),
            holders: None,
        }
    }

    /// `session`'s decision entries, read on first ask. `Err` when one of
    /// its decision areas exists and can't be listed; the line starts with
    /// the session's name, which a cut at the end leaves whole. For a session
    /// `koto session replace` sealed it is `Err` until [`asked::look`] has
    /// read it as one outside the path, and then what no successor holds.
    pub(super) fn entries(&mut self, session: &str) -> Result<&[Entry], String> {
        if !self.entries.contains_key(session) {
            probe("decisions", session);
            let listing = crate::decisions::store::list_with(self.backend, session, false);
            let ctx = local_of(self.backend).ctx_path(session);
            let read = match &listing.problem {
                None if listing.found.is_empty() && leads_nowhere(&ctx) => Err(format!(
                    "session {session}'s decisions can't be read; make its ctx/koto readable or \
                     restore it: {} is a link to nothing",
                    ctx.display()
                )),
                // The store looks for the seal last, after listing every
                // area, so this is all the session held.
                Some(problem) if problem == REPLACED_PROBLEM => {
                    self.sealed.insert(session.to_string(), listing.found);
                    Err(format!(
                        "session {session}'s decision areas can't be read: {REPLACED_PROBLEM}"
                    ))
                }
                Some(problem) => Err(format!(
                    "session {session}'s decisions can't be read; make its ctx/koto readable or \
                     restore it: {problem}"
                )),
                None => Ok(self.read_listed(session, listing)),
            };
            self.entries.insert(session.to_string(), read);
        }
        match &self.entries[session] {
            Ok(entries) => Ok(entries),
            Err(e) => Err(e.clone()),
        }
    }

    /// The entries of `listing`, `session`'s, keeping those koto refuses.
    fn read_listed(&mut self, session: &str, listing: Listing) -> Vec<Entry> {
        let found = listing.found.clone();
        let entries = read::read_listed(self.backend, session, listing, false);
        let refused = refused_among(&entries, &found);
        if !refused.is_empty() {
            self.refused.insert(session.to_string(), refused);
        }
        entries
    }

    /// Count `refused`, from the copies `session` holds, among the records
    /// of its koto refuses. Its entries are read first.
    pub(super) fn add_refused(&mut self, session: &str, refused: Vec<Refused>) {
        self.refused
            .entry(session.to_string())
            .or_default()
            .extend(refused);
    }

    /// Read `session` as one the verdict rests on.
    pub(super) fn rely(&mut self, session: &str) {
        let _ = self.entries(session);
        self.relied.insert(session.to_string());
    }

    /// [`Reads::rely`] on a name a record gives, if this host holds it.
    fn rely_if_held(&mut self, session: &str) {
        if crate::session::validate::validate_session_id(session).is_ok()
            && crate::session::SessionBackend::exists(local_of(self.backend), session)
        {
            self.rely(session);
        }
    }

    /// [`Reads::rely`] on the session that made the decision `target` names:
    /// the one of that name, and when that isn't the session `target` means,
    /// every session here that holds its records under another name.
    fn rely_on_target(&mut self, target: &Target) {
        self.rely_if_held(&target.name);
        let backend = self.backend;
        let named = crate::session::validate::validate_session_id(&target.name).is_ok()
            && read::local_session_id(backend, &target.name).as_ref() == Some(&target.id);
        if named {
            return;
        }
        let holders = self.holders.get_or_insert_with(|| by_id(backend));
        for s in holders.get(&target.id).cloned().unwrap_or_default() {
            self.rely(&s);
        }
    }

    /// Why what `session` recorded about the questions `grounds` rests on
    /// isn't all known, if it isn't.
    fn damage(&mut self, session: &str, grounds: &Grounds) -> Option<String> {
        let dir = crate::session::SessionBackend::session_dir(self.backend, session);
        if crate::session::tombstone::is_replaced(&dir, session) && !self.left_behind(session) {
            let lost = self.lost_successor(session);
            return lost.or_else(|| self.refused_on(session, grounds));
        }
        if !is_session_entry(local_of(self.backend).base_dir(), session) {
            return Some(format!("session {session} has a directory but no log"));
        }
        if let Err(why) = marker::read(&dir.join("ctx")) {
            return Some(format!("session {session} can't be read: {why}"));
        }
        if let Err(why) = self.entries(session) {
            return Some(why);
        }
        self.refused_on(session, grounds)
    }

    /// The line for the first record `session` holds that koto refuses and
    /// that may change what the questions `grounds` rests on read as.
    fn refused_on(&self, session: &str, grounds: &Grounds) -> Option<String> {
        let refused = self.refused.get(session)?;
        refused.iter().find_map(|r| self.bears(session, r, grounds))
    }

    /// Add to `grounds` the questions `copied` holds.
    fn ground_copies(&self, grounds: &mut Grounds, copied: &[DecisionBody]) {
        if copied.is_empty() {
            return;
        }
        let relied = self.relied.iter().filter_map(|s| self.entries.get(s));
        let read: Vec<DecisionBody> = relied
            .flatten()
            .flatten()
            .filter_map(|e| match e {
                Entry::Decision(b) => Some((**b).clone()),
                Entry::Unreadable { .. } => None,
            })
            .collect();
        grounds.add_copied(copied, &read);
    }

    /// The line for a refused record of `session`'s about a question among
    /// `copied`, the records of the copies it holds.
    pub(super) fn refused_on_copies(
        &self,
        session: &str,
        copied: &[DecisionBody],
    ) -> Option<String> {
        let mut grounds = Grounds::default();
        self.ground_copies(&mut grounds, copied);
        self.refused_on(session, &grounds)
    }

    /// Whether `key` is a question, as far as the sessions relied on say:
    /// both routes read those, so both word the line alike.
    fn is_question(&self, key: &Key, grounds: &Grounds) -> bool {
        let relied = self.relied.iter().filter_map(|s| self.entries.get(s));
        grounds.questions.contains(key)
            || relied.flatten().flatten().any(|e| match e {
                Entry::Decision(b) => {
                    b.session.id == key.0 && b.id == key.1 && questions::is_question(b)
                }
                Entry::Unreadable { .. } => false,
            })
    }

    /// The line for `record`, which koto refuses, in `session`, when it may
    /// change what the questions `grounds` rests on read as.
    fn bears(&self, session: &str, record: &Refused, grounds: &Grounds) -> Option<String> {
        let (Some(id), Some(about)) = (&record.id, &record.about) else {
            let which = match &record.id {
                Some(id) => format!("decision {id}"),
                None => "a decision".to_string(),
            };
            let helps = if record.newer {
                "by this koto, but a newer one may"
            } else {
                "or fixed by koto"
            };
            return Some(fitted(
                &format!("{which} of session "),
                session,
                &format!(" can't be read {helps}"),
                &format!(": {}", record.reason),
            ));
        };
        about.iter().find_map(|n| {
            let holder = (!record.copied).then_some(session);
            let cited = [holder, n.recorder.0.as_deref()]
                .into_iter()
                .flatten()
                .any(|name| grounds.cited.contains(&(name.to_string(), id.clone())));
            let on = if cited {
                &n.target
            } else {
                self.reached(&n.target, grounds)?
            };
            let what = if self.is_question(on, grounds) {
                "question"
            } else {
                "decision"
            };
            Some(refused_line(session, id, what, on, n.fault, &record.reason))
        })
    }

    /// The decision among those `grounds` rests on that a record aimed at
    /// `target` is about: `target`, or what that one is aimed at, and so
    /// on. Only sessions relied on are looked in, which both routes read.
    fn reached<'g>(&self, target: &Key, grounds: &'g Grounds) -> Option<&'g Key> {
        let mut seen: BTreeSet<Key> = BTreeSet::new();
        let mut next = vec![target.clone()];
        while let Some(at) = next.pop() {
            if let Some(on) = grounds.followed.get(&at) {
                return Some(on);
            }
            if !seen.insert(at.clone()) {
                continue;
            }
            let copied = grounds.aimed.iter().filter(|(from, _)| *from == at);
            next.extend(copied.map(|(_, to)| to.clone()));
            for s in &self.relied {
                let read = self.entries.get(s).and_then(|e| e.as_ref().ok());
                next.extend(read.into_iter().flatten().filter_map(|e| {
                    match e {
                        Entry::Decision(b) if b.session.id == at.0 && b.id == at.1 => b
                            .target
                            .as_ref()
                            .map(|t| (t.id.clone(), t.decision.clone())),
                        _ => None,
                    }
                }));
                for r in self.refused.get(s).into_iter().flatten() {
                    if r.id.as_ref() == Some(&at.1) {
                        next.extend(
                            r.about
                                .iter()
                                .flatten()
                                .filter(|n| n.recorder.1.as_ref() == Some(&at.0))
                                .map(|n| n.target.clone()),
                        );
                    }
                }
            }
        }
        None
    }

    /// Whether a finished replace moved `session` aside, to `<name>_r<k>`,
    /// and its successor is gone, as a finished run is removed. It is then
    /// judged like any other session. One still in its place isn't: `--as`
    /// leaves it there, but so does a record left unfinished, and what is
    /// left of the two looks the same.
    fn left_behind(&mut self, session: &str) -> bool {
        let aside = crate::session::links::supersede_fence(self.backend, session)
            .and_then(|f| Some(session.strip_prefix(&f.by)?.starts_with("_r")));
        aside == Some(true) && self.heirs(session).is_empty()
    }

    /// Why the decisions of `session`, which `koto session replace` sealed,
    /// can't be read from the successor it names: a replace that was
    /// stopped hasn't put it in place yet.
    fn lost_successor(&self, session: &str) -> Option<String> {
        let held = crate::session::links::supersede_fence(self.backend, session).is_some_and(|f| {
            read::local_session_id(self.backend, &f.by).as_ref() == Some(&f.by_session_id)
                || read::absorbed_pairs(self.backend, &f.by)
                    .iter()
                    .any(|(_, id)| *id == f.by_session_id)
        });
        (!held).then(|| format!("session {session} was replaced by one that isn't here"))
    }
}

/// The sessions of this host by session id: each one's own, those of the
/// sessions it replaced, and the one it was imported from. A session whose
/// header can't be read is left out. This rests on what a session says of
/// itself, never on the folder a record is filed in.
pub(crate) fn by_id(backend: &Backend) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let listed = std::fs::read_dir(local_of(backend).base_dir());
    for entry in listed.into_iter().flatten().flatten() {
        let s = entry.file_name().to_string_lossy().into_owned();
        if crate::session::validate::validate_session_id(&s).is_err() || entry.path().is_file() {
            continue;
        }
        let replaced = read::absorbed_pairs(backend, &s).into_iter();
        let mut ids: BTreeSet<String> = replaced.map(|(_, id)| id).collect();
        ids.extend(read::local_session_id(backend, &s));
        ids.extend(read::imported_from_id(backend, &s));
        for id in ids {
            out.entry(id).or_default().push(s.clone());
        }
    }
    out
}

/// The local sessions holding records aimed at other sessions' decisions, by
/// the target's session id. Those records sit in the directories listed
/// here (`koto/aimed/<target>/`), so there is no list of them to fall out
/// of date.
#[derive(Default)]
struct Holders {
    by_target: BTreeMap<String, Vec<String>>,
    /// Sessions that may hold a record aimed at any target: a copy taken
    /// over from a session one replaced is filed under who recorded it, and
    /// a directory that can't be listed doesn't say.
    any: Vec<String>,
}

impl Holders {
    /// Only directory names are read. `Err` when `base` can't be listed.
    /// [`read::local_aimed_holders`] isn't used: it skips what it can't
    /// list, which here could release a path on records nobody could see.
    fn list(base: &Path) -> std::io::Result<Self> {
        let names = |dir: &Path| -> std::io::Result<Vec<String>> {
            std::fs::read_dir(dir)?
                .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
                .collect()
        };
        let mut out = Holders::default();
        for holder in names(base)? {
            // koto's staging directories have names no session can.
            if crate::session::validate::validate_session_id(&holder).is_err()
                || base.join(&holder).is_file()
            {
                continue;
            }
            let ctx = base.join(&holder).join("ctx");
            match names(&ctx.join(AIMED_AREA)) {
                Ok(targets) => {
                    for t in targets {
                        out.by_target.entry(t).or_default().push(holder.clone());
                    }
                }
                Err(e) if absent(&e) => {}
                Err(_) => out.any.push(holder.clone()),
            }
            if !matches!(std::fs::symlink_metadata(ctx.join(COPIES_AREA)), Err(e) if absent(&e)) {
                out.any.push(holder);
            }
        }
        Ok(out)
    }
}

/// The key under `dir`, itself a key at `depth` of the reserved area in
/// `ctx`, where a copy belongs and a directory is. The area's listing names
/// files only, so a copy an empty directory took the place of isn't missed
/// there. What can't be listed is the listing's to report.
fn directory_for_a_copy(ctx: &Path, dir: &str, depth: usize) -> Option<String> {
    let entries = std::fs::read_dir(ctx.join(dir)).ok()?;
    entries.flatten().find_map(|e| {
        if depth >= MAX_KEY_DEPTH || !e.file_type().is_ok_and(|t| t.is_dir()) {
            return None;
        }
        let key = format!("{dir}/{}", e.file_name().to_string_lossy());
        match CopyKey::parse(&key) {
            Ok(_) => Some(key),
            Err(_) => directory_for_a_copy(ctx, &key, depth + 1),
        }
    })
}

fn absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}

/// Whether `path` is a symlink to something that isn't there. Reading
/// through it says "not found", as for a path that was never made.
fn leads_nowhere(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
        && matches!(std::fs::metadata(path), Err(e) if absent(&e))
}

fn local_of(backend: &Backend) -> &LocalBackend {
    match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    }
}

/// What `session` owes ([`owed::read`]).
fn owed_by(backend: &Backend, session: &str) -> OwedRead {
    probe("spool", session);
    owed::read(local_of(backend), session)
}

/// The session responsible for `session`, as the line names it: the
/// reached session's name, `None` when no session is reachable, or the
/// resolver's error.
pub fn responsible_name(backend: &Backend, session: &str) -> Result<Option<String>, String> {
    let reads = StoreReads::new(backend);
    match responsible_for(&reads, &reads.local_place(session))? {
        Responsible::Reached(place) => Ok(Some(place.name)),
        Responsible::Unreached { .. } => Ok(None),
    }
}

/// Run the item rule over `under`, the sessions anchored under the path.
/// `waits` are the index's rows, none by the full scan. They don't have to be
/// complete: every session here that holds decision areas is read.
/// `responsible` answers each session's responsible session, called once per
/// session.
pub fn judge_items(
    backend: &Backend,
    under: &[String],
    waits: &[Wait],
    responsible: &mut dyn FnMut(&str) -> Result<Option<String>, String>,
) -> (Verdict, BTreeMap<String, Result<Option<String>, String>>) {
    let mut verdict = Verdict::default();
    let mut reads = Reads::new(backend);
    let noted = Noted::new(backend);
    let under_set: BTreeSet<&str> = under.iter().map(String::as_str).collect();
    let unread = |verdict: &mut Verdict, why: String| {
        verdict.unread_count += 1;
        verdict.unread.get_or_insert(why);
    };

    // Candidate items, by the session under the path they belong to:
    // (identity, what, the raiser whose store holds the question).
    let mut candidates: BTreeMap<String, Vec<(String, &'static str, String)>> = BTreeMap::new();
    let mut owing: BTreeMap<String, OwedRead> = BTreeMap::new();
    // Accepted open copies, already judged by the reader.
    let mut copy_items: BTreeMap<String, Vec<OpenCopy>> = BTreeMap::new();
    // The line for a signed answer passed over while a session's copies were
    // judged, with those of them that read as closed.
    let mut passed_over: BTreeMap<String, (String, Vec<OpenCopy>)> = BTreeMap::new();
    // The records of every copy read, of closed ones too: a refused record
    // may be what would reopen one.
    let mut copied: Vec<DecisionBody> = Vec::new();
    // Sessions whose reserved area isn't all carried up yet, answered and
    // settled entries included.
    let mut carrying: BTreeSet<String> = BTreeSet::new();

    // The sessions whose own questions were read: one that can't be may be
    // open.
    let mut own_read: Vec<String> = Vec::new();
    // The sessions under the path the questions of each of those keep.
    let mut keeps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Sessions a line has already been given for.
    let mut told: BTreeSet<String> = BTreeSet::new();

    for s in under {
        if let Some(broken) = noted.run(s) {
            unread(&mut verdict, broken.line("what it continues"));
        }
        // The session's own questions and its run predecessors'.
        let mut own = vec![s.clone()];
        own.extend(crate::decisions::chain::run_predecessors(backend, s));
        for raiser in &own {
            match reads.entries(raiser) {
                Ok(entries) => {
                    own_read.push(raiser.clone());
                    keeps.entry(raiser.clone()).or_default().insert(s.clone());
                    for e in entries {
                        if let Entry::Decision(b) = e {
                            if questions::is_question(b) {
                                candidates.entry(s.clone()).or_default().push((
                                    questions::identity(b),
                                    what_of(b),
                                    raiser.clone(),
                                ));
                            }
                        }
                    }
                }
                Err(why) => {
                    told.insert(raiser.clone());
                    unread(&mut verdict, why);
                }
            }
        }
        let owes = owed_by(backend, s);
        for why in &owes.unread {
            unread(&mut verdict, why.clone());
        }
        if owes.owes() {
            owing.insert(s.clone(), owes);
        }
        probe("children", s);
        let ctx = local_of(backend).ctx_path(s);
        if let Some(key) = directory_for_a_copy(&ctx, children::AREA, 1) {
            unread(
                &mut verdict,
                format!("session {s}'s reserved area can't be read: {key} is a directory"),
            );
        }
        match children::source_for(backend, s) {
            Ok(source) => {
                let own_entries = match reads.entries(s) {
                    Ok(e) => e.to_vec(),
                    Err(_) => Vec::new(),
                };
                let standing = children::Standing {
                    receiver: s.clone(),
                    own: own_entries,
                    host: &noted,
                };
                let area = Copied::new(source.as_ref());
                let judged = open_copies(&area, &standing);
                let anchors = area.anchors(&standing.own);
                let closed = area.closed(&judged, &standing.own);
                let (records, refused) = area.into_records();
                match noted.broken(&anchors) {
                    Some(broken @ Broken::Question(_)) => {
                        passed_over.insert(s.clone(), (broken.copy_line(), closed));
                    }
                    Some(broken) => unread(&mut verdict, broken.copy_line()),
                    None => {}
                }
                copied.extend(records);
                reads.add_refused(s, refused);
                match judged {
                    Ok(copies) => {
                        if let Some(why) = copies.unread.first() {
                            unread(
                                &mut verdict,
                                format!("session {s}'s reserved area can't be read: {why}"),
                            );
                        }
                        copy_items.entry(s.clone()).or_default().extend(copies.open);
                        match carry::pending(backend, source.as_ref(), s, copies.entries) {
                            Ok(Some(_)) => {
                                carrying.insert(s.clone());
                            }
                            Ok(None) => {}
                            Err(why) => unread(&mut verdict, format!("session {s} {why}")),
                        }
                    }
                    Err(why) => unread(
                        &mut verdict,
                        format!("session {s}'s reserved area can't be read: {why}"),
                    ),
                }
            }
            Err(why) => unread(
                &mut verdict,
                format!("session {s}'s reserved area can't be read: {why}"),
            ),
        }
    }

    // Questions of other sessions that wait on a session under the path. A
    // path with none under it has nobody to wait on.
    let mut doubts: Vec<(String, String)> = Vec::new();
    if !under.is_empty() {
        let mut outside: BTreeSet<String> = waits
            .iter()
            .filter(|w| under_set.contains(w.recipient.as_str()))
            .map(|w| w.raiser.clone())
            .collect();
        match asked::holding_records(local_of(backend).base_dir()) {
            Ok(held) => outside.extend(held),
            Err(e) => unread(&mut verdict, format!("the sessions can't be listed: {e}")),
        }
        outside.retain(|s| !under_set.contains(s.as_str()));
        let found = asked::look(&mut reads, &under_set, &keeps, &outside);
        // Those that look closed are among them: the steps below judge that.
        for (to, identity, what, holder) in found.waiting {
            let waiting = candidates.entry(to).or_default();
            waiting.push((identity, what, holder));
        }
        doubts = found.doubts;
    }

    // Each distinct responsible session, read once.
    let mut responsibles: BTreeMap<String, Result<Option<String>, String>> = BTreeMap::new();
    for s in under {
        let has_any = candidates.get(s).is_some_and(|c| !c.is_empty())
            || owing.contains_key(s)
            || carrying.contains(s)
            || copy_items.get(s).is_some_and(|c| !c.is_empty())
            || passed_over.contains_key(s);
        if has_any {
            responsibles.insert(s.clone(), responsible(s));
        }
    }
    let responsible_sessions: BTreeSet<String> = responsibles
        .values()
        .filter_map(|r| r.as_ref().ok().cloned().flatten())
        .collect();

    // One index over every session read: the raisers, the sessions under
    // the path and the responsible sessions, plus every session on this
    // host that holds a record the rules read for a candidate question.
    // `follow` holds the decisions to look up, as (raiser's session id,
    // decision id): a question, the original it was adopted from, each
    // decision a record about it cites, and the question that decision
    // answers, since a later record may withdraw or replace what closed it.
    // The sessions holding records aimed at one of those records are read
    // too.
    // Each is looked up once, so this ends. A session among them that can't
    // be read, whole or in part, may hold the record that reopens a
    // question, so the path isn't released on it.
    // A session isn't relied on just for being responsible: a record of
    // its that can't be read closes nothing below, which only keeps the
    // path.
    for r in &responsible_sessions {
        let _ = reads.entries(r);
    }
    let mut follow: Vec<Key> = Vec::new();
    for (identity, ..) in candidates.values().flatten() {
        follow.extend(identity.split_once('/').map(|(s, d)| (s.into(), d.into())));
    }
    let mut grounds = Grounds::default();
    own_read.iter().for_each(|s| reads.rely(s));
    let mut holders = Holders::default();
    if !follow.is_empty() {
        match Holders::list(local_of(backend).base_dir()) {
            Ok(h) => holders = h,
            Err(e) => unread(&mut verdict, format!("the sessions can't be listed: {e}")),
        }
    }
    // Read before the loop, which looks for records in the entries read so
    // far: a target's holders may leave these sessions out.
    holders.any.iter().for_each(|h| reads.rely(h));
    while let Some(key) = follow.pop() {
        if !grounds.followed.insert(key.clone()) {
            continue;
        }
        for holder in holders.by_target.get(&key.0).into_iter().flatten() {
            reads.rely(holder);
        }
        // The session that made this one, where its log doesn't say so.
        for s in reads.refused_from(&key.0) {
            reads.rely(&s);
        }
        let about: Vec<DecisionBody> = reads
            .entries
            .values()
            .flatten()
            .flatten()
            .filter_map(|e| match e {
                Entry::Decision(b) => Some(&**b),
                _ => None,
            })
            .filter(|b| {
                (b.session.id == key.0 && b.id == key.1)
                    || b.target
                        .as_ref()
                        .is_some_and(|t| t.id == key.0 && t.decision == key.1)
            })
            .cloned()
            .collect();
        for b in about {
            // A refused record about this one may be about the question.
            for holder in holders.by_target.get(&b.session.id).into_iter().flatten() {
                reads.rely(holder);
            }
            if questions::is_question(&b) {
                grounds
                    .questions
                    .insert((b.session.id.clone(), b.id.clone()));
            }
            if let Some((sid, id)) = koto_session_reader::decisions::questions::adopted_from(&b) {
                follow.push((sid.into(), id.into()));
            }
            if let Some(t) = &b.target {
                reads.rely_on_target(t);
                follow.push((t.id.clone(), t.decision.clone()));
            }
            for c in &b.basis {
                reads.rely_if_held(&c.session);
                grounds.cited.insert((c.session.clone(), c.id.clone()));
                if let Some(Ok(entries)) = reads.entries.get(&c.session) {
                    follow.extend(entries.iter().filter_map(|e| match e {
                        Entry::Decision(d) if d.id == c.id => {
                            Some((d.session.id.clone(), d.id.clone()))
                        }
                        _ => None,
                    }));
                }
            }
        }
    }
    reads.ground_copies(&mut grounds, &copied);
    for s in reads.relied.clone() {
        if let Some(why) = reads.damage(&s, &grounds) {
            unread(&mut verdict, why);
            told.insert(s);
        }
    }
    // After what bears on a question known to be asked, and once for each
    // session.
    for (s, why) in doubts {
        if told.insert(s) {
            unread(&mut verdict, why);
        }
    }
    // What a session recorded after it was superseded closes nothing, as
    // `koto decisions history` reads it.
    let mut cutoffs: BTreeMap<String, Option<String>> = BTreeMap::new();
    for s in reads.entries.keys() {
        let dir = crate::session::SessionBackend::session_dir(backend, s);
        if let Ok(Some(m)) = marker::read(&dir.join("ctx")) {
            cutoffs.insert(fence_key(backend, s), m.decisions_through);
        }
    }
    let sessions: BTreeMap<String, Vec<Entry>> = reads
        .entries
        .iter()
        .filter_map(|(s, e)| e.as_ref().ok().map(|e| (s.clone(), e.clone())))
        .collect();
    let index = Index::from_sessions_cut(sessions.clone(), cutoffs.clone());
    // Every record about a question followed is in the rules' hands, or can't
    // change how the question stands.
    let about = |b: &DecisionBody| {
        let key = (b.session.id.clone(), b.id.clone());
        let to = b.target.as_ref();
        let to = to.map(|t| (t.id.clone(), t.decision.clone()));
        let aimed = to.is_some_and(|t| grounds.questions.contains(&t));
        (aimed, aimed || grounds.questions.contains(&key))
    };
    let mut concerned: Vec<&DecisionBody> = Vec::new();
    for (holder, entries) in &sessions {
        for e in entries {
            let Entry::Decision(b) = e else { continue };
            let (aimed, concerns) = about(b);
            if concerns {
                concerned.push(b);
            }
            if aimed && fate(&index, b) == Fate::Unread {
                unread(&mut verdict, unweighed_line(holder, b));
            }
        }
    }
    let anchors = anchors_of(concerned);
    let open = |raiser: &str, identity: &str| -> bool {
        // `Runs` remembers what it was told, so one serving two questions
        // would leave `noted` without what the second rests on.
        let runs = Runs::new(&noted);
        sessions.get(raiser).into_iter().flatten().any(|e| match e {
            Entry::Decision(b) if questions::identity(b) == identity => {
                if index.after_fence(b) {
                    // The history refuses a question raised that late, but
                    // it may be the only trace of someone's work, so it
                    // keeps the path until something closes it. Only its
                    // own session's cutoff is lifted: another session's
                    // late answer still closes nothing.
                    let mut others = cutoffs.clone();
                    others.remove(&b.session.id);
                    others.remove(&b.session.name);
                    let index = Index::from_sessions_cut(sessions.clone(), others);
                    questions::is_open(&index, &runs, b)
                } else {
                    questions::is_open(&index, &runs, b)
                }
            }
            _ => false,
        })
    };
    // The copies the session responsible for their child has settled.
    let mut settlers = Settlers::default();
    let closed = passed_over.values_mut().map(|(_, closed)| closed);
    for copies in copy_items.values_mut().chain(closed) {
        copies.retain(|copy| {
            !settlers.settled(backend, copy, &mut |r| {
                reads.entries(r).map(<[Entry]>::to_vec).unwrap_or_default()
            })
        });
    }
    let closed_by_responsible = |s: &str, identity: &str| -> bool {
        match responsibles.get(s) {
            Some(Ok(Some(r))) => match reads.entries.get(r) {
                Some(Ok(entries)) => disposed(entries, identity),
                _ => false,
            },
            _ => false,
        }
    };

    for (s, (line, closed)) in passed_over {
        if closed
            .iter()
            .any(|c| !closed_by_responsible(&s, &c.identity))
        {
            unread(&mut verdict, line);
        }
    }

    for s in under {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (identity, what, raiser) in candidates.get(s).into_iter().flatten() {
            if closed_by_responsible(s, identity) {
                continue;
            }
            if open(raiser, identity) {
                if seen.insert(identity.clone()) {
                    verdict.kept.push(Kept {
                        session: s.clone(),
                        what,
                        identity: identity.clone(),
                    });
                }
            } else if let Some(broken) = noted.broken(&anchors) {
                // The rules read it as closed without all they asked for.
                let unknown = format!("who may close question {identity}");
                unread(&mut verdict, broken.line(&unknown));
            }
        }
        for OpenCopy { identity, what, .. } in copy_items.get(s).into_iter().flatten() {
            if !closed_by_responsible(s, identity) && seen.insert(identity.clone()) {
                verdict.kept.push(Kept {
                    session: s.clone(),
                    what,
                    identity: identity.clone(),
                });
            }
        }
        if let Some(owes) = owing.get(s) {
            let mark = owes.unchecked.then(|| unchecked::MARK.to_string());
            for identity in owes.records.iter().cloned().chain(mark) {
                verdict.kept.push(Kept {
                    session: s.clone(),
                    what: "owed copy",
                    identity,
                });
            }
        }
        if carrying.contains(s) {
            verdict.kept.push(Kept {
                session: s.clone(),
                what: UNCARRIED,
                identity: carry::MARK_KEY.to_string(),
            });
        }
    }
    (verdict, responsibles)
}

/// The line for `b`, a record in `holder` aimed at a question that the
/// question rules never saw.
fn unweighed_line(holder: &str, b: &DecisionBody) -> String {
    fitted(
        &format!("decision {} of session ", b.id),
        holder,
        " is about a question, but koto has no rule for it",
        &format!(": kind {}", cut(&b.kind, 20)),
    )
}

/// The line for `kept`, whose first item names the session and its
/// responsible session.
pub fn kept_line(kept: &[Kept], responsible: &Result<Option<String>, String>) -> String {
    let first = &kept[0];
    let count = if kept.len() > 1 {
        format!(" ({} items)", kept.len())
    } else {
        String::new()
    };
    let for_whom = match responsible {
        Ok(Some(name)) => name.clone(),
        Ok(None) => "no reachable session".to_string(),
        Err(_) => "a session that can't be resolved".to_string(),
    };
    fit(
        &format!("needed{count}: session "),
        &first.session,
        &format!(" has undecided {} ", first.what),
        &first.identity,
        " for ",
        &for_whom,
    )
}

/// The reason a refused record keeps the verdict open: decision `id` that
/// `session` holds, `what` it is about (`on`), and its `fault`, or koto's
/// `reason` when it has none of the known ones. The session's name is cut
/// when the line `needed` prints would otherwise lose its end.
fn refused_line(
    session: &str,
    id: &str,
    what: &str,
    on: &Key,
    fault: Option<&str>,
    reason: &str,
) -> String {
    let lead = format!("decision {id} in session ");
    let about = format!(" on {what} {}/{} ", on.0, on.1);
    match fault {
        Some(fault) => fitted(&lead, session, &format!("{about}{fault}"), ""),
        None => fitted(
            &lead,
            session,
            &format!("{about}can't be read or fixed by koto"),
            &format!(": {reason}"),
        ),
    }
}

/// `lead`, `session`, `must` and `rest` in a row, with the session's name
/// cut when the line `needed` prints would otherwise lose the end of `must`.
/// What doesn't fit of `rest` is lost there.
fn fitted(lead: &str, session: &str, must: &str, rest: &str) -> String {
    // What `needed` puts before a reason, with room for a count of reads,
    // and the mark it puts where it cuts.
    let before = "can't decide (99 reads): ".len();
    let mark = if rest.is_empty() { 0 } else { "...".len() };
    let fixed = before + lead.len() + must.len() + mark;
    let room = super::MAX_LINE_BYTES.saturating_sub(fixed).max(4);
    format!("{lead}{}{must}{rest}", cut(session, room))
}

/// Join the parts within [`super::MAX_LINE_BYTES`]. When they don't fit,
/// every name (session, identity, responsible) longer than a shared cap is
/// cut from the end to the cap, `...` included, with the largest cap that
/// fits; the fixed words and the count are never cut.
fn fit(lead: &str, session: &str, mid: &str, identity: &str, tail: &str, whom: &str) -> String {
    let max = super::MAX_LINE_BYTES;
    let fixed = lead.len() + mid.len() + tail.len();
    let names = [session, identity, whom];
    let total =
        |cap: usize| -> usize { fixed + names.iter().map(|n| n.len().min(cap)).sum::<usize>() };
    let longest = names.iter().map(|n| n.len()).max().unwrap_or(0);
    if total(longest) <= max {
        return format!("{lead}{session}{mid}{identity}{tail}{whom}");
    }
    let mut cap = longest;
    while cap > 3 && total(cap) > max {
        cap -= 1;
    }
    format!(
        "{lead}{}{mid}{}{tail}{}",
        cut(session, cap),
        cut(identity, cap),
        cut(whom, cap)
    )
}

/// `name` in at most `cap` bytes, `...` at its end when it was cut.
pub(super) fn cut(name: &str, cap: usize) -> String {
    if name.len() <= cap {
        return name.to_string();
    }
    let mut end = cap.saturating_sub(3);
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &name[..end])
}

/// The sessions anchored under `path`, whatever their kind or status, from
/// the local sessions directory `base`: the index route when the path
/// index can answer, the exact scan otherwise. `Err` when the path can't be
/// resolved or the directory can't be listed.
pub fn sessions_under(base: &Path, path: &Path) -> Result<Vec<String>, String> {
    let target =
        std::fs::canonicalize(path).map_err(|e| format!("the path can't be resolved: {e}"))?;
    let mut anchors = BTreeMap::new();
    let graph = match super::indexed_graph(base, &target, &mut anchors) {
        Ok((graph, _)) => graph,
        Err(_) => crate::session::hierarchy::Graph::scan(base)
            .map_err(|e| format!("the sessions directory can't be listed: {e:#}"))?,
    };
    let mut names: Vec<String> = graph.names().map(str::to_string).collect();
    names.sort();
    Ok(names
        .into_iter()
        .filter(|n| {
            matches!(super::anchor_of(&mut anchors, base, n),
                Ok(Some(dir)) if crate::session::inventory::under_dir(&dir, &target))
        })
        .collect())
}
