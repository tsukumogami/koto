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
//! looked at here. [`Runs`](questions::Runs) remembers answers and doesn't
//! ask twice, so each question is judged with one of its own; what [`Noted`]
//! remembers it still notes each time:
//!
//! | asked | files that must read |
//! |---|---|
//! | the runs a session continues | the log, supersede marker and `continues` links of each member back from it, and of each one a marker on the way names |
//! | a session's place on the tree | the same, and every link, of each session above it |
//! | the anchors taken over | the `held-by` links of every session, since one that can't be listed may name any anchor; for an anchor the questions name, its close record, and of each session it holds the files as above and the template |
//! | whether a person's answer was verified here | the holder's note of such answers and this host's id |
//! | whether an answer's attestation holds | the question and its packet, this machine's key and its list of trusted machines |
//!
//! `tests/session_needed_damage_sweep_test.rs` checks the table on a set of
//! stores with an open question: it damages every file in them, and none may
//! release the directory of the session that asked or holds a child's copy. A
//! file that was removed leaves nothing to find, so it isn't covered: a
//! supersede marker removed by hand reads as a handover by a koto from
//! before the marker.
//!
//! A signed answer can't be checked when the session that asked its question
//! isn't here, and the rules then pass it over. [`Noted::broken`] reports that
//! question as missing ([`Broken::Question`]), whatever the answer would have
//! changed, once every file reads.
//!
//! **Was every record weighed?** [`fate`] says what became of a record aimed
//! at a question. The path goes only on one of these, each of which can't
//! change how the question stands:
//!
//! - [`Fate::Weighed`]: the rules had the record in hand and, everything they
//!   asked for being there to read, their verdict on it is the one `koto
//!   decisions history` prints.
//! - [`Fate::Late`]: it was recorded after its session was superseded, which
//!   the session's supersede marker says, and such a record closes nothing
//!   another session asked. The rules weigh one on the session's own
//!   question, asked after that too.
//! - [`Fate::TurnedDown`]: it notes that koto turned a reversal down, so
//!   nothing was reversed.
//!
//! A second copy of a record is weighed with the first, being the same
//! record. Anything else is [`Fate::Unread`], and `needed` can't decide.
//! Records koto refuses never get here: `Reads::refused_on` reports them.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{absent, fitted, local_of};
use crate::decisions::attest::{self, KeyState};
use crate::decisions::body::{DecisionBody, Recipient};
use crate::decisions::chain::{hops_to, Reach};
use crate::decisions::questions::{self, QuestionHost, RaiserTree, Takeovers};
use crate::decisions::read::Entry;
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
    /// koto's note that it turned a reversal down.
    TurnedDown,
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
    } else if e.kind == "refused" {
        Fate::TurnedDown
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
pub(in crate::session::needed) enum Part {
    Directory,
    Log,
    Marker,
    Links,
    CloseRecord,
    Template,
    Note,
    Packet,
    Question,
    HostId,
    Key,
    Trust,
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
            Part::Question => "record of a question",
            Part::HostId => "host id",
            Part::Key => "signing key",
            Part::Trust => "list of trusted machines",
        }
    }
}

/// What the rules' answer rests on that is missing or can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::session::needed) enum Broken {
    /// A file that can't be read.
    File {
        /// The session it belongs to, `None` for one of the koto home.
        session: Option<String>,
        what: Part,
    },
    /// The question of a signed answer the rules passed over for want of it
    /// alone, as `<raiser's session id>/<decision id>`.
    Question(String),
}

impl Broken {
    fn new(session: &str, what: Part) -> Self {
        Broken::File {
            session: Some(session.to_string()),
            what,
        }
    }

    fn of_home(what: Part) -> Self {
        Broken::File {
            session: None,
            what,
        }
    }

    /// The line for it when a session's own question was judged, `unknown`
    /// being what can't be told without a file.
    pub(in crate::session::needed) fn line(&self, unknown: &str) -> String {
        self.line_with(unknown, "")
    }

    /// The line for it when the copies a session holds were judged. The
    /// question of a signed answer is then looked for only in the session
    /// that asked it, so one held under another name isn't found.
    pub(in crate::session::needed) fn copy_line(&self) -> String {
        self.line_with(
            "who may close a question it holds a copy of",
            " under its own session's name",
        )
    }

    fn line_with(&self, unknown: &str, looked: &str) -> String {
        let (session, what) = match self {
            Broken::File { session, what } => (session, what.name()),
            Broken::Question(id) => {
                return format!(
                    "question {id} isn't here{looked}, so whether a signed answer to it counts \
                     isn't known"
                )
            }
        };
        let must = format!("'s {what} can't be read, so {unknown} isn't known");
        match session {
            Some(s) => fitted("session ", s, &must, ""),
            None => format!("this koto home{must}"),
        }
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
    /// The questions of answers that carry an attestation, whether or not
    /// it holds.
    attested: BTreeSet<Attested>,
}

/// The question an attested answer is aimed at.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Attested {
    /// The raiser's name and session id.
    raiser: (String, String),
    decision: String,
    /// The hash the question gives its packet, when the caller had it.
    packet: Option<String>,
    /// Whether the answer was passed over for want of its question alone.
    unchecked: bool,
}

/// The store as the question rules ask it, with a note of what they asked.
/// A raiser's place and the anchors taken over are worked out once.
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
        let verdict = attest::verdict(self.backend, body, question);
        if let Some(t) = &body.target {
            self.asks.borrow_mut().attested.insert(Attested {
                raiser: (t.name.clone(), t.id.clone()),
                decision: t.decision.clone(),
                packet: question
                    .and_then(|q| questions::subject_str(q, "packet"))
                    .map(str::to_string),
                unchecked: question.is_none() && lacks_its_question(body, &verdict),
            });
        }
        verdict.verified()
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
    /// the last call, and when all of them read, the first question a signed
    /// answer was passed over for want of. `anchors` are those the questions
    /// judged since then name ([`anchors_of`]).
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
            .or_else(|| asks.attested.iter().find_map(|q| self.packet(q)))
            .or_else(|| (!asks.attested.is_empty()).then(keys).flatten())
            .or_else(|| asks.attested.iter().find_map(|q| self.missing(q)))
    }

    /// The question of an answer passed over for want of it. `None` when the
    /// session that asked it is here: [`attest::verdict`] then read the
    /// question there itself, and [`Noted::packet`] found its files whole.
    fn missing(&self, q: &Attested) -> Option<Broken> {
        if !q.unchecked {
            return None;
        }
        let (name, sid) = &q.raiser;
        let holder = read::holder_now(self.backend, name, sid);
        let here = read::local_session_id(self.backend, &holder).as_ref() == Some(sid);
        (!here).then(|| Broken::Question(format!("{sid}/{}", q.decision)))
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
    /// id its lines are sealed with, is there and can't be read. koto adds
    /// whole lines to the note, so one with no line or without its last
    /// line's end was cut.
    fn note(&self, session: &str) -> Option<Broken> {
        let note = self.dir(session).join(prompt::VERIFIED_HERE_FILE);
        if stored(&note, 0, MAX_NOTE_BYTES).is_some_and(|b| !b.is_ok_and(|b| b.ends_with(b"\n"))) {
            return Some(Broken::new(session, Part::Note));
        }
        let id = crate::koto_home::koto_home()?.join(prompt::HOST_ID_FILE);
        let whole = |b: Vec<u8>| {
            let id = b.strip_suffix(b"\n").unwrap_or(&b);
            id.len() == 64 && id.iter().all(u8::is_ascii_hexdigit)
        };
        stored(&id, 0o022, 65)
            .is_some_and(|b| !b.is_ok_and(whole))
            .then(|| Broken::of_home(Part::HostId))
    }

    /// What can't be read of the question an attested answer is aimed at:
    /// its record, when the rules had none, and its packet, whose bytes must
    /// be the ones the question was raised with. `None` when its raiser
    /// isn't here.
    fn packet(&self, q: &Attested) -> Option<Broken> {
        let (name, sid) = &q.raiser;
        let holder = read::holder_now(self.backend, name, sid);
        if let Some(what) = self.part(&holder) {
            return Some(Broken::new(&holder, what));
        }
        if read::local_session_id(self.backend, &holder).as_ref() != Some(sid) {
            return None;
        }
        let entries = q.packet.is_none().then(|| {
            let entries = read::read_session(self.backend, &holder);
            entries.into_iter().find_map(|e| match e {
                Entry::Decision(b) if b.session.id == *sid && b.id == q.decision => Some(b),
                _ => None,
            })
        });
        let want = match &entries {
            Some(None) => return Some(Broken::new(&holder, Part::Question)),
            Some(Some(b)) => questions::subject_str(b, "packet"),
            None => q.packet.as_deref(),
        };
        let path = packets::path(self.backend, &holder, &q.decision);
        let whole = |b: Vec<u8>| want.is_none_or(|w| packets::hash(&b) == w);
        stored(&path, 0, packets::MAX_PACKET_BYTES as u64)
            .is_some_and(|b| !b.is_ok_and(whole))
            .then(|| Broken::new(&holder, Part::Packet))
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
        // check of a hop from one member of a run to the next does. It reads
        // the whole log, since damage further on may hide the event that hands the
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
                // A link is a file, so this was one.
                _ => return Err(()),
            }
        }
        out.sort();
        Ok(out)
    }

    fn dir(&self, session: &str) -> std::path::PathBuf {
        SessionBackend::session_dir(self.backend, session)
    }
}

/// Whether `verdict` turned `answer` down for want of its question alone:
/// all that is checked before that held, and a machine trusted here signed
/// it.
fn lacks_its_question(answer: &DecisionBody, verdict: &attest::Verdict) -> bool {
    let reason = attest::reasons::CONTENT_DIGEST;
    if !matches!(verdict, attest::Verdict::Unverified { reason: r, .. } if *r == reason) {
        return false;
    }
    let raw = answer.attestation.clone().unwrap_or_default();
    let keys = attest::Keys::here();
    serde_json::from_value::<attest::Attestation>(raw).is_ok_and(|a| {
        let mut trusted = keys.own.iter().chain(&keys.trusted);
        trusted.any(|(_, key)| a.signed_by(key))
    })
}

/// The bytes of the file at `path`: `None` when nothing is there, and `Err`
/// when it can't be read as a plain file of at most `max` bytes, or its mode
/// has one of the `closed` bits, which has koto pass it over.
fn stored(path: &Path, closed: u32, max: u64) -> Option<Result<Vec<u8>, ()>> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if absent(&e) => return None,
        Err(_) => return Some(Err(())),
        Ok(m) => m,
    };
    #[cfg(unix)]
    let open = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & closed != 0;
    #[cfg(not(unix))]
    let open = closed == u32::MAX;
    if !meta.is_file() || meta.len() > max || open {
        return Some(Err(()));
    }
    Some(std::fs::read(path).map_err(|_| ()))
}

/// Whether this machine's own key or its list of trusted machines is there
/// and koto passes it over, whole or in part. Both of them missing is how a
/// host starts, and says nothing.
fn keys() -> Option<Broken> {
    let home = crate::koto_home::koto_home()?;
    let key = attest::owner_dir(&home).join(attest::KEY_FILE);
    // The loaders take a file they can't look for to be missing.
    let hidden = |path: &Path| matches!(std::fs::symlink_metadata(path), Err(e) if !absent(&e));
    if hidden(&key) || matches!(attest::load_key(&home), KeyState::Unusable(_)) {
        return Some(Broken::of_home(Part::Key));
    }
    let whole = |t: attest::TrustFile| {
        let mut entries = t.trusted.iter().chain(&t.removed);
        entries.all(|e| attest::parse_public(&e.public_key).is_ok())
    };
    (hidden(&attest::trust_path(&home)) || !attest::load_trust(&home).is_ok_and(whole))
        .then(|| Broken::of_home(Part::Trust))
}

/// Whether `name` can name a session, and so a directory of the store.
fn named(name: &str) -> bool {
    crate::discover::validate_workflow_name(name).is_ok()
}

#[cfg(test)]
mod tests;
