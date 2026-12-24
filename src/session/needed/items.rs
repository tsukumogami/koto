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
//! settle, an adoption whose original was answered). For a question that
//! was passed up, that includes what the sessions it was passed to
//! recorded, however many there were. For an item read from a session's own
//! records, none of these counts when its session recorded it after being
//! superseded, except on a question that session itself raised after that.
//! An item read from a copy is judged without that rule.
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
//! Every read here is local and made at most once per call: each session's
//! decision areas, its spool listing, its unchecked mark, its reserved
//! area, and each responsible session's entries. A debug build prints one
//! stderr line per read under `KOTO_TEST_NEEDED_READ_PROBE`, which the
//! read-once tests count. Nothing is written. Under the cloud backend a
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
use crate::decisions::read::{fence_key, Entry};
use crate::decisions::route::{self, Responsible, StoreReads};
use crate::decisions::standing::{Index, QuestionIndex};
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
}

impl<'a> Reads<'a> {
    fn new(backend: &'a Backend) -> Self {
        Reads {
            backend,
            entries: BTreeMap::new(),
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

    for s in under {
        // The session's own questions and its run predecessors'.
        let mut own = vec![s.clone()];
        own.extend(crate::decisions::chain::run_predecessors(backend, s));
        for raiser in &own {
            match reads.entries(raiser) {
                Ok(entries) => {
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
    // host that an entry of one of them names as its recipient, so an answer
    // recorded in any of them counts. A recipient may have passed a question
    // up, which names the next one, so each session read is followed in turn
    // until none adds another. Which questions are still open isn't known
    // until all are read, so closed ones are followed too. One
    // already read isn't followed again, so a loop of pass-ups ends; one
    // that can't be read adds nothing, and its question stays open.
    for r in &responsible_sessions {
        let _ = reads.entries(r);
    }
    let mut follow: Vec<String> = reads.entries.keys().cloned().collect();
    while let Some(from) = follow.pop() {
        let named: BTreeSet<String> = reads
            .entries(&from)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| match e {
                Entry::Decision(b) => waits_on(b),
                Entry::Unreadable { .. } => None,
            })
            .collect();
        for to in named {
            if !reads.entries.contains_key(&to)
                && crate::session::validate::validate_session_id(&to).is_ok()
                && crate::session::SessionBackend::exists(local_of(backend), &to)
            {
                let _ = reads.entries(&to);
                follow.push(to);
            }
        }
    }
    let sessions: BTreeMap<String, Vec<Entry>> = reads
        .entries
        .iter()
        .filter_map(|(s, e)| e.as_ref().ok().map(|e| (s.clone(), e.clone())))
        .collect();
    // What a session recorded after it was superseded closes nothing, as
    // `koto decisions history` reads it.
    let mut cutoffs: BTreeMap<String, Option<String>> = BTreeMap::new();
    for s in sessions.keys() {
        let dir = crate::session::SessionBackend::session_dir(backend, s);
        if let Ok(Some(m)) = marker::read(&dir.join("ctx")) {
            cutoffs.insert(fence_key(backend, s), m.decisions_through);
        }
    }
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
