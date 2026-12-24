//! What the question rules left out when they read a question as closed.
//!
//! The rules in [`crate::decisions::questions`] judge the records about a
//! question by what the store tells them: which runs a session continues,
//! who sits above whom, which run took an anchor over. A read of that kind
//! that fails looks to them like a session with nothing to tell. They then
//! drop a pass-up or a carry they'd have counted, or count an answer they'd
//! have dropped, and say nothing of it. So `needed` doesn't take "closed"
//! from them alone, and asks two things more.
//!
//! **Was all they asked for there to read?** [`Noted`] stands between the
//! rules and the store and notes each thing they ask. [`Noted::broken`] then
//! reads the files behind those answers again, strictly. What it finds
//! concerns the question just judged, and a file nothing asked for isn't
//! looked at, so one broken session elsewhere changes nothing:
//!
//! | asked | files that must read |
//! |---|---|
//! | the runs a session continues | the log, supersede marker and `continues` links of each member back from it, and of each one a marker on the way names |
//! | a session's place on the tree | the same, and every link, of each session above it |
//! | the anchors taken over | the `held-by` links of every session, since one that can't be listed may name any anchor; for a session held by an anchor the questions name, its members' files as above |
//! | whether a person's answer was verified here | the holder's note of such answers and this host's id |
//! | whether an answer's attestation holds | the question's packet |
//!
//! **Was every record weighed?** [`fate`] says what became of a record aimed
//! at a question. The path goes only on one of these, each of which can't
//! change how the question stands:
//!
//! - [`Fate::Weighed`]: the rules had the record in hand and, everything they
//!   asked for being there to read, their verdict on it is the one `koto
//!   decisions history` prints.
//! - [`Fate::Late`]: it was recorded after its session was superseded, which
//!   the session's supersede marker says, and such a record never counts.
//!
//! A second copy of a record is weighed with the first, being the same
//! record. Anything else is [`Fate::Unread`], and `needed` can't decide.
//! Records koto refuses never get here: `Reads::refused_on` reports them.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{absent, fitted, local_of};
use crate::decisions::body::{DecisionBody, Recipient};
use crate::decisions::chain::{hops_to, Reach};
use crate::decisions::questions::{self, QuestionHost, RaiserTree, Takeovers};
use crate::decisions::standing::QuestionIndex;
use crate::decisions::{marker, packets, prompt, read};
use crate::engine::types::SessionKind;
use crate::session::anchor::{close_check, CloseCheck};
use crate::session::inventory::{inspect, SessionStatus, TemplateCache};
use crate::session::links::{
    read_links, supersede_fence, LinkKind, LINKS_PREFIX, MAX_SUPERSEDE_HOPS,
};
use crate::session::{fleet, Backend, SessionBackend};

/// The most bytes koto reads of a note of verified answers.
const MAX_NOTE_BYTES: u64 = 1 << 20;

/// What became of a record aimed at a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    /// The question rules had it in hand.
    Weighed,
    /// Recorded after its session was superseded.
    Late,
    /// The question rules never saw it, and nothing says why it can't
    /// matter.
    Unread,
}

/// What became of `e`, a record aimed at a question, in `index`.
pub(super) fn fate(index: &dyn QuestionIndex, e: &DecisionBody) -> Fate {
    let Some(t) = &e.target else {
        return Fate::Unread;
    };
    let given = [
        index.answers_of(&t.id, &t.decision),
        index.readdresses_of(&t.id, &t.decision),
        index.lifecycle_of(&t.id, &t.decision),
    ];
    if given.iter().flatten().any(|b| questions::same(b, e)) {
        Fate::Weighed
    } else if index.after_fence(e) {
        Fate::Late
    } else if e.kind == "reverse" {
        // One reversal in effect reverses the question, whoever's it is.
        Fate::Weighed
    } else {
        Fate::Unread
    }
}

/// The anchors `records`, questions and the records about them, wait on or
/// move a question to.
pub(in crate::session::needed) fn anchors_of<'b>(
    records: impl IntoIterator<Item = &'b DecisionBody>,
) -> BTreeSet<String> {
    let named = |b: &DecisionBody| {
        let to = questions::subject_str(b, "to").map(Recipient::parse);
        [questions::recipient_of(b), to]
    };
    records
        .into_iter()
        .flat_map(named)
        .filter_map(|r| match r {
            Some(Recipient::Anchor(a)) => Some(a),
            _ => None,
        })
        .collect()
}

/// What of a session the rules' answer can rest on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Directory,
    Log,
    Marker,
    Links,
    CloseRecord,
    Template,
    Note,
    Packet,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Directory => "directory",
            Part::Log => "log",
            Part::Marker => "supersede marker",
            Part::Links => "links",
            Part::CloseRecord => "close record",
            Part::Template => "template",
            Part::Note => "note of verified answers",
            Part::Packet => "question packet",
        }
    }
}

/// A file the rules' answer rests on that can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::session::needed) struct Broken {
    session: String,
    what: Part,
}

impl Broken {
    fn new(session: &str, what: Part) -> Self {
        Broken {
            session: session.to_string(),
            what,
        }
    }

    /// The line for it, `unknown` being what can't be told without it.
    pub(in crate::session::needed) fn line(&self, unknown: &str) -> String {
        let must = format!(
            "'s {} can't be read, so {unknown} isn't known",
            self.what.name()
        );
        fitted("session ", &self.session, &must, "")
    }
}

/// What the rules asked since the last [`Noted::broken`].
#[derive(Default)]
struct Asks {
    /// Sessions whose earlier members were asked for.
    runs: BTreeSet<String>,
    /// Sessions whose place on the tree was asked for.
    climbs: BTreeSet<String>,
    /// The names at and above a raiser's place, any of which may be an
    /// anchor taken over.
    places: BTreeSet<String>,
    takeovers: bool,
    /// Sessions whose note doesn't list an answer they hold.
    unnoted: BTreeSet<String>,
    /// The questions, as (session name, session id, decision id), of answers
    /// whose attestation doesn't hold.
    unattested: BTreeSet<(String, String, String)>,
}

/// The store as the question rules ask it, with a note of what they asked.
/// Each thing is read from the store once.
pub(in crate::session::needed) struct Noted<'a> {
    backend: &'a Backend,
    asks: RefCell<Asks>,
    trees: RefCell<BTreeMap<String, Option<RaiserTree>>>,
    taken: RefCell<Option<Takeovers>>,
}

impl QuestionHost for Noted<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        self.asks.borrow_mut().runs.insert(session.to_string());
        self.backend.run_predecessors(session)
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        let verified = self.backend.verified_in(holder, body);
        if !verified {
            self.asks.borrow_mut().unnoted.insert(holder.to_string());
        }
        verified
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        let verified = self.backend.attestation_verified(body, question);
        if let Some(t) = body.target.as_ref().filter(|_| !verified) {
            let about = (t.name.clone(), t.id.clone(), t.decision.clone());
            self.asks.borrow_mut().unattested.insert(about);
        }
        verified
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        let known = self.trees.borrow().get(raiser).cloned();
        let tree = known.unwrap_or_else(|| self.backend.raiser_tree(raiser));
        let mut asks = self.asks.borrow_mut();
        asks.climbs.insert(raiser.to_string());
        if let Some(t) = &tree {
            asks.places.insert(t.position.clone());
            asks.places.extend(t.above.iter().cloned());
        }
        self.trees
            .borrow_mut()
            .insert(raiser.to_string(), tree.clone());
        tree
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        let mut asks = self.asks.borrow_mut();
        asks.climbs.extend([raiser.to_string(), name.to_string()]);
        self.backend.in_raiser_tree(raiser, name)
    }

    fn takeovers(&self) -> Takeovers {
        self.asks.borrow_mut().takeovers = true;
        self.taken
            .borrow_mut()
            .get_or_insert_with(|| self.backend.takeovers())
            .clone()
    }
}

impl<'a> Noted<'a> {
    pub(in crate::session::needed) fn new(backend: &'a Backend) -> Self {
        Noted {
            backend,
            asks: RefCell::default(),
            trees: RefCell::default(),
            taken: RefCell::default(),
        }
    }

    /// The first file that can't be read behind what the rules asked since
    /// the last call. `anchors` are those the questions judged since then
    /// name ([`anchors_of`]).
    pub(in crate::session::needed) fn broken(&self, anchors: &BTreeSet<String>) -> Option<Broken> {
        let asks = self.asks.take();
        let runs = || asks.runs.iter().find_map(|s| self.run(s));
        let taken = || {
            let named: BTreeSet<&str> = anchors
                .iter()
                .chain(&asks.places)
                .map(String::as_str)
                .collect();
            asks.takeovers.then(|| self.takeover(&named)).flatten()
        };
        runs()
            .or_else(|| self.climb(asks.climbs.iter().cloned().collect()))
            .or_else(taken)
            .or_else(|| asks.unnoted.iter().find_map(|s| self.note(s)))
            .or_else(|| asks.unattested.iter().find_map(|q| self.packet(q)))
    }

    /// The first file that can't be read behind the runs `session`
    /// continues. A member that was removed or replaced ends the run, as it
    /// does for the rules.
    pub(super) fn run(&self, session: &str) -> Option<Broken> {
        let mut at = session.to_string();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while seen.len() < MAX_SUPERSEDE_HOPS && seen.insert(at.clone()) {
            if let Some(what) = self.part(&at) {
                return Some(Broken::new(&at, what));
            }
            let earlier = self.links(&at, LinkKind::Continues).ok()?;
            let earlier = earlier.into_iter().next()?;
            if let Some(broken) = self.forward(&earlier, Some(session)) {
                return Some(broken);
            }
            if !matches!(
                hops_to(self.backend, &earlier, session),
                Reach::Confirmed(_)
            ) {
                return None;
            }
            at = earlier;
        }
        None
    }

    /// The first file that can't be read from `from` along the supersede
    /// markers, up to `to`.
    fn forward(&self, from: &str, to: Option<&str>) -> Option<Broken> {
        let mut at = from.to_string();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while seen.len() < MAX_SUPERSEDE_HOPS && seen.insert(at.clone()) {
            if let Some(what) = self.part(&at) {
                return Some(Broken::new(&at, what));
            }
            let next = marker::read(&self.dir(&at).join("ctx")).ok().flatten()?;
            at = next.successor.name;
            if to == Some(at.as_str()) {
                return None;
            }
        }
        None
    }

    /// The first file that can't be read of `starts` and every session above
    /// one of them, or that one of these continues.
    fn climb(&self, starts: Vec<String>) -> Option<Broken> {
        let mut next = starts;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while let Some(at) = next.pop() {
            if !named(&at) || !seen.insert(at.clone()) {
                continue;
            }
            let dir = self.dir(&at);
            match std::fs::symlink_metadata(&dir) {
                Err(e) if absent(&e) => continue,
                Err(_) => return Some(Broken::new(&at, Part::Directory)),
                Ok(_) => {}
            }
            if let Some(broken) = self.run(&at) {
                return Some(broken);
            }
            let local = local_of(self.backend);
            let Ok((header, events)) = local.read_events_local(&at) else {
                return Some(Broken::new(&at, Part::Log));
            };
            if header.session_kind() == SessionKind::Anchor {
                next.extend(fleet::current(&events).map(|r| r.name));
            }
            if read_links(local, &at).is_err() {
                return Some(Broken::new(&at, Part::Links));
            }
            for kind in [
                LinkKind::DispatchedBy,
                LinkKind::HeldBy,
                LinkKind::Continues,
            ] {
                match self.links(&at, kind) {
                    Ok(names) => next.extend(names),
                    Err(()) => return Some(Broken::new(&at, Part::Links)),
                }
            }
        }
        None
    }

    /// The first file that can't be read of those that say whether, and by
    /// whom, one of `anchors` was taken over.
    fn takeover(&self, anchors: &BTreeSet<&str>) -> Option<Broken> {
        if anchors.is_empty() {
            return None;
        }
        let local = local_of(self.backend);
        let listed = std::fs::read_dir(local.base_dir());
        let Ok(listed) = listed.and_then(|l| l.collect::<Result<Vec<_>, _>>()) else {
            // No session's links can be found, so any may hold the first.
            let anchor = anchors.first().copied().unwrap_or_default();
            return Some(Broken::new(anchor, Part::Directory));
        };
        let mut sessions: Vec<String> = listed
            .iter()
            .filter(|e| !e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            // koto's staging directories have names no session can.
            .filter(|n| crate::session::validate::validate_session_id(n).is_ok())
            .collect();
        sessions.sort();
        let mut holds: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for s in sessions {
            let Ok(held) = self.links(&s, LinkKind::HeldBy) else {
                return Some(Broken::new(&s, Part::Links));
            };
            for a in anchors.iter().filter(|a| held.iter().any(|h| h == **a)) {
                holds.entry(a).or_default().push(s.clone());
            }
        }
        for (anchor, runs) in &holds {
            if let Some(broken) = runs.iter().find_map(|s| self.forward(s, None)) {
                return Some(broken);
            }
            // The rest matters only once some run it holds was handed over:
            // the others must have ended by then, or the anchor be closed.
            let fenced = |s: &&String| supersede_fence(self.backend, s).is_some();
            if !runs.iter().any(|s| fenced(&s)) {
                continue;
            }
            let closed = close_check(local, anchor);
            if closed.is_closed() {
                continue;
            }
            if matches!(closed, CloseCheck::Tainted(_)) {
                return Some(Broken::new(anchor, Part::CloseRecord));
            }
            let mut templates = TemplateCache::new();
            let mut unknown = |s: &str| {
                inspect(local.base_dir(), s, &mut templates).status == SessionStatus::Unreadable
            };
            if let Some(s) = runs.iter().filter(|s| !fenced(s)).find(|s| unknown(s)) {
                return Some(Broken::new(s, Part::Template));
            }
        }
        None
    }

    /// Whether `session`'s note of the answers verified here, or this host's
    /// id its lines are sealed with, is there and can't be read.
    fn note(&self, session: &str) -> Option<Broken> {
        let unreadable = |path: &Path| match std::fs::symlink_metadata(path) {
            Err(e) => !absent(&e),
            Ok(m) => !m.is_file() || m.len() > MAX_NOTE_BYTES || std::fs::read(path).is_err(),
        };
        let id = crate::koto_home::koto_home().map(|home| home.join(prompt::HOST_ID_FILE));
        let broken = unreadable(&self.dir(session).join(prompt::VERIFIED_HERE_FILE))
            || id.is_some_and(|id| unreadable(&id));
        broken.then(|| Broken::new(session, Part::Note))
    }

    /// Whether the packet of the question an attested answer is aimed at is
    /// there and can't be read.
    fn packet(&self, (name, sid, id): &(String, String, String)) -> Option<Broken> {
        let holder = read::holder_now(self.backend, name, sid);
        let read = packets::read(self.backend, &holder, id);
        read.is_err().then(|| Broken::new(&holder, Part::Packet))
    }

    /// What of `session`'s header, supersede marker and `continues` links
    /// can't be read. `None` for a session that isn't here or was replaced.
    fn part(&self, session: &str) -> Option<Part> {
        if !named(session) {
            return None;
        }
        let dir = self.dir(session);
        match std::fs::symlink_metadata(&dir) {
            Err(e) if absent(&e) => return None,
            Err(_) => return Some(Part::Directory),
            Ok(_) => {}
        }
        if crate::session::tombstone::is_replaced(&dir, session) {
            return None;
        }
        // The strict reader, which refuses a header a newer koto wrote, as the
        // check of a hop from one member of a run to the next does. The whole
        // log, since damage further on may hide the event that hands the
        // session over.
        if local_of(self.backend).read_events_local(session).is_err() {
            return Some(Part::Log);
        }
        // A superseded session with no marker isn't damage. A koto from
        // before the marker leaves one, and no hop from it ever counts. A
        // handover that stopped before its marker leaves one too, and then
        // the successor isn't here, so no marker could confirm the hop.
        if marker::read(&dir.join("ctx")).is_err() {
            return Some(Part::Marker);
        }
        self.links(session, LinkKind::Continues)
            .is_err()
            .then_some(Part::Links)
    }

    /// The names `session`'s `kind` links give, sorted, by the rules
    /// [`crate::decisions::chain`] lists them. `Err` when they can't be
    /// listed.
    fn links(&self, session: &str, kind: LinkKind) -> Result<Vec<String>, ()> {
        let dir = self.dir(session).join("ctx").join(LINKS_PREFIX);
        let dir = dir.join(kind.as_str());
        match std::fs::symlink_metadata(&dir) {
            Err(e) if absent(&e) => return Ok(Vec::new()),
            Ok(m) if m.is_dir() => {}
            _ => return Err(()),
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(|_| ())? {
            let entry = entry.map_err(|_| ())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.ends_with(".lock") || !named(&name) {
                continue;
            }
            match std::fs::symlink_metadata(entry.path()) {
                Ok(m) if m.is_file() => out.push(name),
                Ok(_) => {}
                Err(_) => return Err(()),
            }
        }
        out.sort();
        Ok(out)
    }

    fn dir(&self, session: &str) -> std::path::PathBuf {
        SessionBackend::session_dir(self.backend, session)
    }
}

/// Whether `name` can name a session, and so a directory of the store.
fn named(name: &str) -> bool {
    crate::discover::validate_workflow_name(name).is_ok()
}

#[cfg(test)]
mod tests;
