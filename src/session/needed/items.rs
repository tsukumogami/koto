//! The item rule of `koto session needed`: a path stays needed while a
//! session anchored under it holds an undecided item, whatever the
//! session's kind or status and whatever `--owner-ended` says.
//!
//! An item is any of these, for a session `S` under the path:
//!
//! - an open question or need `S` raised, or one its run's predecessors
//!   raised ([`chain::run_predecessors`]);
//! - an open question some other session raised naming `S` as its
//!   recipient, found through the path index's `waits` rows, or on the
//!   exact scan by reading the other sessions;
//! - a copy still owed from `S` (`fleet/owed-copies/<S's session id>/`
//!   holds a file, the directory the record-time writer spools into), or
//!   the mark `koto session ensure` leaves in `S` until it has checked that
//!   each of `S`'s records has its copy ([`unchecked`]): a run that stopped
//!   before that can't say which copies are missing. Both are read through
//!   [`owed`], as every place that keeps a session reads them;
//! - an accepted open copy in `S`'s reserved area (`ctx/koto/children/`),
//!   whether or not its child is still there. A copy that fails the
//!   membership check keeps nothing.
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
//! unless something else keeps the path. A record deleted outright leaves no
//! trace to notice.
//!
//! Every read here is local. Each session's decision areas, its spool
//! listing, its unchecked mark, its reserved area, and each responsible
//! session's entries are read at most once per call. A debug build prints
//! one stderr line for each of those under `KOTO_TEST_NEEDED_READ_PROBE`,
//! which the read-once tests count. When a question is judged, the names of
//! the directories the sessions' aimed records sit in are listed once too,
//! and a session's supersede marker may be read twice; neither prints a
//! line. Nothing is written. Under the cloud backend a
//! session's reserved area is in the bucket, not here; the last look of
//! [`super::copies`] reads it there, when nothing found here keeps the path.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::decisions::body::{DecisionBody, Recipient};
use crate::decisions::children::orphaned::{disposed, open_copies, what_of, OpenCopy};
use crate::decisions::children::owed::{self, OwedRead};
use crate::decisions::children::settlers::Settlers;
use crate::decisions::children::{self, carry, unchecked};
use crate::decisions::marker;
use crate::decisions::questions::{self, Runs};
use crate::decisions::read::{self, fence_key, Entry};
use crate::decisions::route::{self, Responsible, StoreReads};
use crate::decisions::standing::{Index, QuestionIndex};
use crate::decisions::{AIMED_AREA, COPIES_AREA};
use crate::session::hierarchy::is_session_entry;
use crate::session::local::LocalBackend;
use crate::session::path_index::Wait;
use crate::session::Backend;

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

/// The reads the rule makes, each at most once per call.
struct Reads<'a> {
    backend: &'a Backend,
    entries: BTreeMap<String, Result<Vec<Entry>, String>>,
    /// The sessions a verdict that a question is closed rests on, whose
    /// [`Reads::damage`] keeps it from being given.
    relied: BTreeSet<String>,
}

impl<'a> Reads<'a> {
    fn new(backend: &'a Backend) -> Self {
        Reads {
            backend,
            entries: BTreeMap::new(),
            relied: BTreeSet::new(),
        }
    }

    /// `session`'s decision entries, read on first ask. `Err` when one of
    /// its decision areas exists and can't be listed.
    fn entries(&mut self, session: &str) -> Result<&[Entry], String> {
        if !self.entries.contains_key(session) {
            probe("decisions", session);
            let listing = crate::decisions::store::list_with(self.backend, session, false);
            let read = match &listing.problem {
                Some(problem) => Err(format!(
                    "session {session}'s decision areas can't be read: {problem}"
                )),
                None => Ok(crate::decisions::read::read_listed(
                    self.backend,
                    session,
                    listing,
                    false,
                )),
            };
            self.entries.insert(session.to_string(), read);
        }
        match &self.entries[session] {
            Ok(entries) => Ok(entries),
            Err(e) => Err(e.clone()),
        }
    }

    /// Read `session` as one the verdict rests on.
    fn rely(&mut self, session: &str) {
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

    /// Why what `session` recorded isn't all known, if it isn't.
    fn damage(&mut self, session: &str) -> Option<String> {
        let dir = crate::session::SessionBackend::session_dir(self.backend, session);
        if crate::session::tombstone::is_replaced(&dir, session) {
            return self.lost_successor(session);
        }
        if !is_session_entry(local_of(self.backend).base_dir(), session) {
            return Some(format!("session {session} has a directory but no log"));
        }
        if let Err(why) = marker::read(&dir.join("ctx")) {
            return Some(format!("session {session} can't be read: {why}"));
        }
        match self.entries(session) {
            Err(why) => Some(why),
            Ok(entries) => entries.iter().find_map(|e| match e {
                Entry::Unreadable { reason, .. } => Some(format!(
                    "a decision of session {session} can't be read: {reason}"
                )),
                Entry::Decision(_) => None,
            }),
        }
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

fn absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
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

/// The session a question `body` waits on now, when it names one.
fn waits_on(body: &DecisionBody) -> Option<String> {
    match questions::recipient_of(body)? {
        Recipient::Session(n) | Recipient::Anchor(n) => Some(n),
        _ => None,
    }
}

/// The session responsible for `session`, as the line names it: the
/// reached session's name, `None` when no session is reachable, or the
/// resolver's error.
pub fn responsible_name(backend: &Backend, session: &str) -> Result<Option<String>, String> {
    let reads = StoreReads::new(backend);
    match route::responsible_for(&reads, &reads.local_place(session))? {
        Responsible::Reached(place) => Ok(Some(place.name)),
        Responsible::Unreached { .. } => Ok(None),
    }
}

/// Run the item rule over `under`, the sessions anchored under the path.
/// `raisers` are other sessions that may hold a question naming one of
/// them (every session in the graph `judge` built, by either route), and
/// `waits` the index's rows. `responsible`
/// answers each session's responsible session, called once per session.
pub fn judge_items(
    backend: &Backend,
    under: &[String],
    raisers: &[String],
    waits: &[Wait],
    responsible: &mut dyn FnMut(&str) -> Result<Option<String>, String>,
) -> (Verdict, BTreeMap<String, Result<Option<String>, String>>) {
    let mut verdict = Verdict::default();
    let mut reads = Reads::new(backend);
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
    // Sessions whose reserved area isn't all carried up yet, answered and
    // settled entries included.
    let mut carrying: BTreeSet<String> = BTreeSet::new();

    // The sessions whose own questions were read: one that can't be may be
    // open.
    let mut own_read: Vec<String> = Vec::new();

    for s in under {
        // The session's own questions and its run predecessors'.
        let mut own = vec![s.clone()];
        own.extend(crate::decisions::chain::run_predecessors(backend, s));
        for raiser in &own {
            match reads.entries(raiser) {
                Ok(entries) => {
                    own_read.push(raiser.clone());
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
                Err(why) => unread(&mut verdict, why),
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
        match children::source_for(backend, s) {
            Ok(source) => {
                let own_entries = match reads.entries(s) {
                    Ok(e) => e.to_vec(),
                    Err(_) => Vec::new(),
                };
                let standing = children::Standing {
                    receiver: s.clone(),
                    own: own_entries,
                    host: backend,
                };
                match open_copies(source.as_ref(), &standing) {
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

    // Questions other sessions raised naming a session under the path: the
    // index's rows, then every other session the caller lists.
    let mut asked: BTreeSet<String> = BTreeSet::new();
    for w in waits
        .iter()
        .filter(|w| under_set.contains(w.recipient.as_str()))
    {
        if !under_set.contains(w.raiser.as_str()) {
            asked.insert(w.raiser.clone());
        }
    }
    asked.extend(
        raisers
            .iter()
            .filter(|r| !under_set.contains(r.as_str()))
            .cloned(),
    );
    for raiser in &asked {
        let Ok(entries) = reads.entries(raiser) else {
            // A raiser outside the path that can't be read is its own
            // path's to keep.
            continue;
        };
        for e in entries {
            if let Entry::Decision(b) = e {
                if !questions::is_question(b) {
                    continue;
                }
                if let Some(to) = waits_on(b).filter(|to| under_set.contains(to.as_str())) {
                    candidates.entry(to).or_default().push((
                        questions::identity(b),
                        what_of(b),
                        raiser.clone(),
                    ));
                }
            }
        }
    }

    // Each distinct responsible session, read once.
    let mut responsibles: BTreeMap<String, Result<Option<String>, String>> = BTreeMap::new();
    for s in under {
        let has_any = candidates.get(s).is_some_and(|c| !c.is_empty())
            || owing.contains_key(s)
            || carrying.contains(s)
            || copy_items.get(s).is_some_and(|c| !c.is_empty());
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
    // Each is looked up once, so this ends. A session among them that can't
    // be read, whole or in part, may hold the record that reopens a
    // question, so the path isn't released on it.
    // A session isn't relied on just for being responsible: a record of
    // its that can't be read closes nothing below, which only keeps the
    // path.
    for r in &responsible_sessions {
        let _ = reads.entries(r);
    }
    let mut follow: Vec<(String, String)> = Vec::new();
    for (identity, ..) in candidates.values().flatten() {
        follow.extend(identity.split_once('/').map(|(s, d)| (s.into(), d.into())));
    }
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
    let mut followed: BTreeSet<(String, String)> = BTreeSet::new();
    while let Some(key) = follow.pop() {
        if !followed.insert(key.clone()) {
            continue;
        }
        for holder in holders.by_target.get(&key.0).into_iter().flatten() {
            reads.rely(holder);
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
            if let Some((sid, id)) = koto_session_reader::decisions::questions::adopted_from(&b) {
                follow.push((sid.into(), id.into()));
            }
            if let Some(t) = &b.target {
                reads.rely_if_held(&t.name);
                follow.push((t.id.clone(), t.decision.clone()));
            }
            for c in &b.basis {
                reads.rely_if_held(&c.session);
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
    for s in reads.relied.clone() {
        if let Some(why) = reads.damage(&s) {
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
    let runs = Runs::new(backend);
    let open = |raiser: &str, identity: &str| -> bool {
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
    for copies in copy_items.values_mut() {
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

    for s in under {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (identity, what, raiser) in candidates.get(s).into_iter().flatten() {
            if open(raiser, identity)
                && !closed_by_responsible(s, identity)
                && seen.insert(identity.clone())
            {
                verdict.kept.push(Kept {
                    session: s.clone(),
                    what,
                    identity: identity.clone(),
                });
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
