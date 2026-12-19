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
//!   holds a file, the directory the record-time writer spools into);
//! - the mark `koto session ensure` leaves in `S` until it has checked that
//!   each of `S`'s records has its copy ([`unchecked`]): a run that stopped
//!   before that can't say which copies are missing;
//! - an accepted open copy in `S`'s reserved area (`ctx/koto/children/`),
//!   whether or not its child is still there. A copy that fails the
//!   membership check keeps nothing.
//!
//! An item is closed by what `is_open` reads (an answer, a withdrawal, a
//! settle, an adoption whose original was answered), and also by an
//! inherit or dismissal: a `moot` with a disposition, aimed at the item, in
//! the aimed entries of the session responsible for `S`. A person's answer
//! read from an accepted copy closes the copy's item too, though the copy
//! shows it as attested: the bucket is trusted for consistency, not as a
//! security boundary, and a child whose original is gone would otherwise
//! be held until a person forced it.
//!
//! Every read is local and made at most once per call: each session's
//! decision areas, its spool listing, its unchecked mark, its reserved
//! area, and each responsible session's entries. A debug build prints one
//! stderr line per read under `KOTO_TEST_NEEDED_READ_PROBE`, which the
//! read-once tests count. Nothing is written.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::decisions::body::{DecisionBody, Recipient};
use crate::decisions::children::{self, spool, unchecked};
use crate::decisions::questions::{self, Runs};
use crate::decisions::read::Entry;
use crate::decisions::route::{self, Responsible, StoreReads};
use crate::decisions::standing::Index;
use crate::session::local::LocalBackend;
use crate::session::path_index::Wait;
use crate::session::Backend;

/// The environment variable that turns the read probe on in a debug build.
pub const READ_PROBE_ENV: &str = "KOTO_TEST_NEEDED_READ_PROBE";

/// One undecided item that keeps the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// The session under the path the item belongs to.
    pub session: String,
    /// `question`, `need`, or `owed copy` for a spooled copy of any other
    /// record and for copies not checked yet.
    pub what: &'static str,
    /// `<raiser's session id>/<decision id>`, the spool file's name, or
    /// [`unchecked::MARK`].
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

/// The sessions, spools and reserved areas a path's removal would lose,
/// as the item rule reads them: what the ensure command (#1050) will walk.
#[derive(Debug, Default)]
pub struct Enumeration {
    /// Every session anchored under the path, whatever its kind or status,
    /// in name order.
    pub sessions: Vec<String>,
    /// The spooled copies each of them still owes, by session: its session
    /// id (which names its spool directory) and the record ids.
    pub owed: BTreeMap<String, (String, Vec<String>)>,
    /// The accepted copies each holds in its reserved area, by session, as
    /// copy keys.
    pub copies: BTreeMap<String, Vec<String>>,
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

/// `session`'s session id and the spool files it still owes, from
/// `fleet/owed-copies/<session id>/`, where the record-time writer spools.
/// `Err` when its header can't be read or its spool directory exists and
/// can't be listed.
fn owed(backend: &Backend, session: &str) -> Result<(String, Vec<String>), String> {
    probe("spool", session);
    let sid = children::session_id_of(backend, session)
        .map_err(|e| format!("session {session}'s owed copies can't be read: {e}"))?;
    let dir = spool::dir(local_of(backend), &sid);
    match std::fs::read_dir(&dir) {
        Ok(_) => {
            let ids = spool::list(local_of(backend), &sid);
            Ok((sid, ids))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((sid, Vec::new())),
        Err(e) => Err(format!(
            "session {session}'s owed copies can't be read: {e}"
        )),
    }
}

/// The question or need kind of `body` as the line names it.
fn what_of(body: &DecisionBody) -> &'static str {
    if questions::counts_as_question(body) {
        "question"
    } else {
        "need"
    }
}

/// The session a question `body` waits on now, when it names one.
fn waits_on(body: &DecisionBody) -> Option<String> {
    match questions::recipient_of(body)? {
        Recipient::Session(n) | Recipient::Anchor(n) => Some(n),
        _ => None,
    }
}

/// Whether `entries` hold an inherit or dismissal aimed at `identity`.
fn disposed(entries: &[Entry], identity: &str) -> bool {
    entries.iter().any(|e| match e {
        Entry::Decision(b) => {
            koto_session_reader::decisions::questions::is_disposition_moot(b)
                && b.target
                    .as_ref()
                    .is_some_and(|t| format!("{}/{}", t.id, t.decision) == identity)
        }
        Entry::Unreadable { .. } => false,
    })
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
    let mut owed_copies: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut unchecked_copies: BTreeSet<String> = BTreeSet::new();
    // Accepted open copies, already judged by the reader.
    let mut copy_items: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();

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
        match owed(backend, s) {
            Ok((sid, ids)) if !ids.is_empty() => {
                owed_copies.insert(s.clone(), (sid, ids));
            }
            Ok(_) => {}
            Err(why) => unread(&mut verdict, why),
        }
        match unchecked::is_marked(local_of(backend), s) {
            Ok(true) => {
                unchecked_copies.insert(s.clone());
            }
            Ok(false) => {}
            Err(why) => unread(&mut verdict, why),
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
                match children::enumerate(source.as_ref(), None, &standing) {
                    Ok(copies) => {
                        if let Some(r) = copies.unread.first().or(copies.unreadable.first()) {
                            unread(
                                &mut verdict,
                                format!(
                                    "session {s}'s reserved area can't be read: copy {} {}",
                                    r.key, r.reason
                                ),
                            );
                        }
                        let items = copy_items.entry(s.clone()).or_default();
                        for item in copies.accepted.iter().filter(|i| i.open) {
                            items.push((item.copy.identity.clone(), what_of(&item.copy.record)));
                        }
                        for c in copies.conflicting.iter().filter(|c| c.question) {
                            let what = c.copies.first().map_or("question", |a| what_of(&a.record));
                            items.push((c.identity.clone(), what));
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
            || owed_copies.contains_key(s)
            || unchecked_copies.contains(s)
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
    // the path and the responsible sessions, plus the recipients the open
    // questions wait on, so an answer recorded in any of them counts.
    for r in &responsible_sessions {
        let _ = reads.entries(r);
    }
    let mut want: BTreeSet<String> = BTreeSet::new();
    for entries in reads.entries.values().flatten() {
        for e in entries {
            if let Entry::Decision(b) = e {
                if let Some(to) = waits_on(b) {
                    want.insert(to);
                }
            }
        }
    }
    for to in want {
        if crate::session::validate::validate_session_id(&to).is_ok()
            && crate::session::SessionBackend::exists(local_of(backend), &to)
        {
            let _ = reads.entries(&to);
        }
    }
    let sessions: BTreeMap<String, Vec<Entry>> = reads
        .entries
        .iter()
        .filter_map(|(s, e)| e.as_ref().ok().map(|e| (s.clone(), e.clone())))
        .collect();
    let index = Index::from_sessions(sessions.clone());
    let runs = Runs::new(backend);
    let open = |raiser: &str, identity: &str| -> bool {
        sessions.get(raiser).into_iter().flatten().any(|e| match e {
            Entry::Decision(b) => {
                questions::identity(b) == identity && questions::is_open(&index, &runs, b)
            }
            Entry::Unreadable { .. } => false,
        })
    };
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
        for (identity, what) in copy_items.get(s).into_iter().flatten() {
            if !closed_by_responsible(s, identity) && seen.insert(identity.clone()) {
                verdict.kept.push(Kept {
                    session: s.clone(),
                    what,
                    identity: identity.clone(),
                });
            }
        }
        if let Some((sid, ids)) = owed_copies.get(s) {
            for id in ids {
                let (what, identity) = spooled(backend, sid, id);
                if seen.insert(identity.clone()) {
                    verdict.kept.push(Kept {
                        session: s.clone(),
                        what,
                        identity,
                    });
                }
            }
        }
        if unchecked_copies.contains(s) {
            verdict.kept.push(Kept {
                session: s.clone(),
                what: "owed copy",
                identity: unchecked::MARK.to_string(),
            });
        }
    }
    (verdict, responsibles)
}

/// The kind and identity of the record spooled at `decider`'s `record`
/// (`decider` is the session id the spool directory is named by): its
/// question or need kind and `<sid>/<id>` when the bundle reads, otherwise
/// `owed copy` and the record id.
fn spooled(backend: &Backend, decider: &str, record: &str) -> (&'static str, String) {
    let path = spool::path(local_of(backend), decider, record);
    let body = std::fs::read(&path)
        .ok()
        .and_then(|bytes| children::parse_bundle(&bytes).ok())
        .and_then(|b| serde_json::from_str::<DecisionBody>(&b.record.body).ok());
    match body {
        Some(b) if questions::is_question(&b) => (what_of(&b), questions::identity(&b)),
        Some(b) => ("owed copy", questions::identity(&b)),
        None => ("owed copy", record.to_string()),
    }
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
    let cut = |name: &str| -> String {
        if name.len() <= cap {
            return name.to_string();
        }
        let mut end = cap.saturating_sub(3);
        while end > 0 && !name.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &name[..end])
    };
    format!(
        "{lead}{}{mid}{}{tail}{}",
        cut(session),
        cut(identity),
        cut(whom)
    )
}

/// What [`Enumeration`] says for the sessions `under`.
pub fn enumerate(backend: &Backend, under: &[String]) -> Enumeration {
    let mut out = Enumeration {
        sessions: under.to_vec(),
        ..Enumeration::default()
    };
    for s in under {
        if let Ok((sid, ids)) = owed(backend, s) {
            if !ids.is_empty() {
                out.owed.insert(s.clone(), (sid, ids));
            }
        }
        if let Ok(copies) = children::enumerate_in(backend, s, None) {
            let keys: Vec<String> = copies.accepted.iter().map(|i| i.copy.key.clone()).collect();
            if !keys.is_empty() {
                out.copies.insert(s.clone(), keys);
            }
        }
    }
    out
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
