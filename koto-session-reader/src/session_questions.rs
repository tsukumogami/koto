//! One session's questions, read in-process (koto#852).
//!
//! [`read`] returns every question a session and the sessions it continues
//! raised, and every question one of them passed up, each with what
//! `koto decisions open` and `koto decisions show` say about it: the typed
//! recipient it was raised with, the addressee history and the addressee it
//! waits on now, and whether it is open or which entry closes it. Open,
//! counted and in effect are koto's answers, computed by the same rules
//! `koto decisions` applies; the caller passes no recipient or rule of its
//! own.
//!
//! # What it reads
//!
//! Every entry aimed at a question (a pass-up, an answer, a settle, a
//! withdrawal or a reversal) is filed in the session it was recorded in,
//! under `ctx/koto/aimed/<raiser's session id>/`. A person's answer is
//! recorded in whichever session the question prompt was opened from, so
//! such an entry can sit in any session.
//!
//! The one read that grows with the store is a light scan of every
//! session: one listing of the sessions directory, then for each session in
//! it a stat of its state file and, for each raiser in play, a stat of its
//! `ctx/koto/aimed/<raiser's session id>/` directory; never its event log,
//! its decision bodies, its markers or any other aimed area. A session
//! whose aimed directory holds nothing for a raiser costs those stats and
//! nothing more.
//!
//! Everything else is read only for the sessions the questions involve.
//! The session read and the members of its run (the sessions it continues,
//! confirmed through their continues link names, header lines, supersede
//! markers and log fences) are read in full: their `ctx/koto/` area
//! listings and decision bodies. A session the stat finds holding an
//! aimed record has its `ctx/koto/` areas listed, with bodies read only
//! under `aimed/<raiser's session id>/`, plus its header line, its
//! imported-from record and its host-verified note. The supersede markers
//! of the sessions read and of the sessions their decisions name set the
//! fence cutoffs, and a settle's cited decision is read from the session
//! it names. koto#865 moves the scan onto koto's lazy local index.
//!
//! # The shared rules
//!
//! The question rules, the decision body types and the index lookups are
//! koto's own, in [`crate::decisions`]; koto re-exports them. What stays
//! here is the reader's own local reads: the store listing, the run chain
//! and the verified note, which koto reads through its backend.
//! `tests/session_questions_agreement_test.rs` in koto holds the two reads
//! in step.
//!
//! Every file is opened through [`crate::fs_read`]: no symlink is followed
//! and no FIFO blocks the read. A session directory that can't be
//! stat'ed makes the whole read [`QuestionsRead::Missing`], never a partial
//! answer. So does a lookup no key bounds, such as a pass-up whose question
//! isn't in the session it names: koto finds that by searching every
//! session, and this read never does ([`Reason::Unbounded`]). The same goes
//! for a question that was replaced, when nothing names the session it was
//! raised in, or that session doesn't hold it. A session no longer in the
//! store under its recorded name isn't searched for under another one, so
//! this read can say a question is open where koto's read of every session
//! finds an answer given to an older one. An aimed record it can't read
//! counts for nothing, as it does for `koto decisions open`, so the status
//! stays koto's; the read names it in [`Question::unreadable`] so a caller
//! knows the status rests on what was left. Every reason is a fixed word
//! ([`Reason`]) with no path and no file content.
//!
//! The read writes nothing, takes no lock, runs no subprocess and makes no
//! network call.

mod body;
mod standing;
mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::decisions::index::QuestionIndex;
use crate::decisions::questions::{self as rules, Runs};
use standing::{Ctx, Index, Loaded};
use store::Entry;

/// A copy of koto's stored-body serialization, for a test that checks a
/// body koto wrote serializes back to the bytes koto stored: what the seal
/// over a person's answer is computed from. Not part of the read.
#[doc(hidden)]
pub fn reserialize_stored_body(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let body = body::DecisionBody::parse(bytes)?;
    serde_json::to_vec(&body).map_err(|e| e.to_string())
}

/// A session, by name and by the id its header records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRef {
    pub name: String,
    pub id: String,
}

/// A question's recipient, as stored: typed, or an untyped legacy value
/// recorded before recipients were typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    Session(String),
    Anchor(String),
    Person(String),
    /// A legacy recipient with no type. An escalation carrying one is not a
    /// question koto answers: it is never open.
    Untyped(String),
}

impl Recipient {
    /// Whether this is an untyped legacy recipient.
    pub fn is_legacy(&self) -> bool {
        matches!(self, Recipient::Untyped(_))
    }
}

/// How the session read relates to a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// The session, or one it continues, raised the question.
    Raised,
    /// The session, or one it continues, passed the question up through a
    /// `readdress` entry it holds.
    PassedUp,
}

/// One counted pass-up in a question's addressee history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassUp {
    /// The addressee the pass-up moved the question to.
    pub to: Recipient,
    /// The session that recorded the pass-up.
    pub recorded_in: SessionRef,
    /// When it was recorded.
    pub time: String,
}

/// The outcome of the entry in effect on a closed question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    Settled,
    Withdrawn,
}

/// Who decided the entry in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeciderKind {
    Session,
    Person,
}

/// How a person's answer was read, as `koto decisions history` gives it:
/// its prompt checked on this host (`verified`), held only as a remote
/// session's answer (`a remote session's answer`), or entered for the
/// person by a program (`program`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Verified,
    Remote,
    Program,
}

/// The entry that closes a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InEffect {
    pub outcome: Outcome,
    pub decider: DeciderKind,
    /// The session the entry was recorded in.
    pub session: SessionRef,
    /// The entry's decision id in that session.
    pub id: String,
    pub time: String,
    /// A person's answer's reading; `None` for a session's entry.
    pub reading: Option<Reading>,
    /// The program that entered a person's answer for them; `None` for
    /// any other entry.
    pub program: Option<String>,
}

impl InEffect {
    /// Who settled the question, as koto's reads report it
    /// ([`crate::decisions::questions::settled_by`]): `person-program` for
    /// an answer a program entered for a person, else `person` or
    /// `session` by the decider.
    pub fn settled_by(&self) -> &'static str {
        use crate::decisions::questions::settled;
        match (self.reading, self.decider) {
            (Some(Reading::Program), _) => settled::PERSON_PROGRAM,
            (_, DeciderKind::Person) => settled::PERSON,
            (_, DeciderKind::Session) => settled::SESSION,
        }
    }
}

/// Whether a question is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Open: a question in effect that nothing closes.
    Open,
    /// Closed by the entry in effect.
    Closed(InEffect),
    /// Not a question koto answers: raised with an untyped recipient, or
    /// reversed. Never open.
    NotOpen,
}

/// Why something couldn't be read: a fixed word, never a path or content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A symlink where a file or directory was expected.
    Symlink,
    /// Not a regular file (a FIFO, a device, a directory).
    NotRegular,
    /// Larger than the read's cap.
    TooLarge,
    /// The open or the read failed.
    Unreadable,
    /// The bytes don't parse as a decision.
    Malformed,
    /// The record fails koto's integrity checks (its id, session or target
    /// doesn't match where it is filed, or its id sits in two areas).
    Inconsistent,
    /// The sessions directory, or a session directory, can't be listed or
    /// stat'ed.
    Unlistable,
    /// Answering needs a lookup no key bounds: koto would search every
    /// session, which the read never does.
    Unbounded,
}

impl Reason {
    /// The fixed word a caller prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Symlink => "symlink",
            Reason::NotRegular => "not_regular",
            Reason::TooLarge => "too_large",
            Reason::Unreadable => "unreadable",
            Reason::Malformed => "malformed",
            Reason::Inconsistent => "inconsistent",
            Reason::Unlistable => "unlistable",
            Reason::Unbounded => "unbounded",
        }
    }
}

/// An aimed record the read couldn't use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    /// The session holding it.
    pub session: String,
    /// Its decision id, when its file name is one.
    pub id: Option<String>,
    pub reason: Reason,
}

/// One question, as `koto decisions open` and `show` read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// `<raiser's session id>/<decision id>`.
    pub identity: String,
    pub raiser: SessionRef,
    /// The question's decision id in the raiser.
    pub id: String,
    pub relation: Relation,
    /// What it asks for: its `need`, `decision` when raised without one.
    pub need: String,
    pub label: Option<String>,
    /// The workflow state it was raised in, when it records one.
    pub state: Option<String>,
    /// When it was raised.
    pub time: String,
    /// The recipient it was raised with.
    pub recipient: Recipient,
    /// One element per counted pass-up, in the order they apply.
    pub history: Vec<PassUp>,
    /// The addressee it waits on now: the last pass-up's, or the recipient.
    pub addressee: Recipient,
    pub status: Status,
    /// Aimed records at this question the read couldn't use.
    pub unreadable: Vec<Unreadable>,
}

/// What [`read`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionsRead {
    Read {
        /// The session read and the sessions it continues, newest first.
        run: Vec<String>,
        /// Sorted by raise time, then the raiser's name, then id.
        questions: Vec<Question>,
        /// Every file the read opened, so a caller can account for every
        /// byte it consumed.
        files_read: Vec<PathBuf>,
    },
    /// The read couldn't be bounded or completed: no partial answer.
    Missing { reason: Reason },
}

/// Read the questions of `session` and the sessions it continues from the
/// local store at `sessions_dir`, judging person answers against this
/// host's koto root.
///
/// The one read that grows with the store is a light scan of every
/// session: one listing of `sessions_dir`, then a stat of each session's
/// state file and of its `ctx/koto/aimed/<raiser's session id>/` directory
/// for each raiser in play; never its event log, its decision bodies or its
/// markers. The module documentation lists what is read for the sessions
/// the questions involve.
pub fn read(sessions_dir: &Path, session: &str) -> QuestionsRead {
    let ctx = Ctx {
        root: sessions_dir.to_path_buf(),
        koto_home: crate::koto_root::koto_root(),
        opened: Default::default(),
    };
    match read_in(&ctx, session) {
        Ok((run, questions)) => QuestionsRead::Read {
            run,
            questions,
            files_read: ctx.opened.into_inner().into_iter().collect(),
        },
        Err(reason) => QuestionsRead::Missing { reason },
    }
}

/// Whether a stat error means "not there" rather than "can't be read".
fn absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR)
}

/// The local sessions: one listing of the sessions directory and one stat
/// of each entry's state file. A stat that fails for any reason but
/// absence makes the read missing.
fn local_sessions(ctx: &Ctx) -> Result<Vec<String>, Reason> {
    let dir = std::fs::read_dir(&ctx.root).map_err(|_| Reason::Unlistable)?;
    let mut out = Vec::new();
    for entry in dir {
        let name = entry
            .map_err(|_| Reason::Unlistable)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if !body::valid_workflow_name(&name) {
            continue;
        }
        match std::fs::metadata(ctx.state_file(&name)) {
            Ok(m) if m.is_file() => out.push(name),
            Ok(_) => {}
            Err(e) if absent(&e) => {}
            Err(_) => return Err(Reason::Unlistable),
        }
    }
    out.sort();
    Ok(out)
}

/// The fixed word for one of the copied store's messages.
fn reason_of(message: &str) -> Reason {
    let has = |s: &str| message.contains(s);
    if has("symlink") {
        Reason::Symlink
    } else if has("isn't a regular file") || has("isn't a directory") {
        Reason::NotRegular
    } else if has("larger than") {
        Reason::TooLarge
    } else if has("doesn't parse") {
        Reason::Malformed
    } else if has("can't be listed") || has("holds more than") {
        Reason::Unlistable
    } else if has("can't be read") {
        Reason::Unreadable
    } else {
        Reason::Inconsistent
    }
}

/// The index over what `loaded` names, and the sessions holding each
/// loaded target's aimed area.
fn build(
    ctx: &Ctx,
    local: &[String],
    loaded: &Loaded,
) -> Result<(Index, BTreeMap<String, Vec<String>>), Reason> {
    // One stat per local session and target: `ctx/koto/aimed/<target>/`.
    let mut held: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for target in &loaded.targets {
        for s in local {
            let dir =
                store::key_path(&ctx.session_dir(s).join("ctx"), store::AIMED_AREA).join(target);
            match std::fs::symlink_metadata(&dir) {
                Ok(_) => {
                    held.entry(s.clone()).or_default().push(target.clone());
                    holders.entry(target.clone()).or_default().push(s.clone());
                }
                Err(e) if absent(&e) => {}
                Err(_) => return Err(Reason::Unlistable),
            }
        }
    }
    let mut sessions = BTreeMap::new();
    let mut cutoffs = BTreeMap::new();
    for s in local {
        let full = loaded.full.contains(s);
        let targets = held.get(s);
        if !full && targets.is_none() {
            continue;
        }
        let ctx_dir = ctx.session_dir(s).join("ctx");
        let wanted = match targets {
            Some(t) if !full => store::Wanted::Aimed(t),
            _ => store::Wanted::All,
        };
        let (listing, paths) = store::list_local(&ctx.root, &ctx_dir, &wanted);
        for (f, path) in listing.found.iter().zip(&paths) {
            if f.bytes.is_some() {
                ctx.opened(path);
            }
        }
        let entries = store::read_listed_owned(s, listing, || {
            let header = {
                let path = ctx.state_file(s);
                ctx.opened(&path);
                crate::engine::persistence::read_header(&path).ok()
            };
            let imported = {
                let path = ctx_dir.join("koto/imported-from");
                if path.exists() {
                    ctx.opened(&path);
                }
                store::imported_from_id(&ctx.root, &ctx.session_dir(s))
            };
            crate::decisions::entry::OwnIds {
                header: header.as_ref().map(|h| h.session_id.clone()),
                absorbed: header
                    .map(|h| {
                        h.absorbed
                            .into_iter()
                            .filter(|a| !a.session_id.is_empty())
                            .map(|a| (a.name, a.session_id))
                            .collect()
                    })
                    .unwrap_or_default(),
                imported,
            }
        });
        sessions.insert(s.clone(), entries);
    }
    // A decision past its recording session's fence counts for nothing, so
    // the fence of every session whose decisions were read, and of every
    // session such a decision names, is read where it has one.
    let mut fenced: BTreeSet<String> = sessions.keys().cloned().collect();
    for entries in sessions.values() {
        for e in entries {
            if let Entry::Decision(b) = e {
                fenced.insert(b.session.name.clone());
            }
        }
    }
    for s in fenced.iter().filter(|s| local.contains(s)) {
        if let Some(through) = standing::cutoff_of(ctx, s) {
            let key = standing::header_session_id(ctx, s)
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| s.clone());
            cutoffs.insert(key, through);
        }
    }
    let names: Vec<String> = sessions.keys().cloned().collect();
    let claims =
        crate::decisions::claims::resolve_logs(&names, |n| ctx.state_file(n), |p| ctx.opened(p));
    Ok((
        Index::from_sessions_cut(sessions, cutoffs, loaded.clone()).with_claims(claims),
        holders,
    ))
}

fn public(r: &body::Recipient) -> Recipient {
    match r {
        body::Recipient::Session(n) => Recipient::Session(n.clone()),
        body::Recipient::Anchor(n) => Recipient::Anchor(n.clone()),
        body::Recipient::Person(h) => Recipient::Person(h.clone()),
        body::Recipient::Untyped(v) => Recipient::Untyped(v.clone()),
    }
}

fn session_ref(b: &body::DecisionBody) -> SessionRef {
    SessionRef {
        name: b.session.name.clone(),
        id: b.session.id.clone(),
    }
}

/// The questions the run raised or passed up, judged on `index`.
fn questions(
    ctx: &Ctx,
    index: &Index,
    runs: &Runs,
    run: &[String],
    holders: &BTreeMap<String, Vec<String>>,
) -> Vec<Question> {
    let mut found: Vec<(&body::DecisionBody, Relation)> = Vec::new();
    let mut passed: Vec<&body::Target> = Vec::new();
    for member in run {
        let own_id = standing::header_session_id(ctx, member);
        for e in index.session_entries(member).into_iter().flatten() {
            let Entry::Decision(b) = e else { continue };
            // A member moved aside recorded its own under its old name.
            if b.session.name != *member && own_id.as_deref() != Some(b.session.id.as_str()) {
                continue;
            }
            match b.kind.as_str() {
                "escalate" if rules::recipient_of(b).is_some() => found.push((b, Relation::Raised)),
                "readdress" => passed.extend(b.target.as_ref()),
                _ => {}
            }
        }
    }
    for t in passed {
        if let Some(q) = rules::question_of(index, t) {
            if !found
                .iter()
                .any(|(f, _)| f.session.id == q.session.id && f.id == q.id)
            {
                found.push((q, Relation::PassedUp));
            }
        }
    }
    found.sort_by(|(a, _), (b, _)| {
        (&a.time, &a.session.name, &a.id).cmp(&(&b.time, &b.session.name, &b.id))
    });

    found
        .into_iter()
        .map(|(q, relation)| {
            let recipient = public(&rules::recipient_of(q).expect("found with a recipient"));
            let (history, addressee, status) = if !rules::is_question(q) {
                (Vec::new(), recipient.clone(), Status::NotOpen)
            } else {
                let r = rules::resolve(index, runs, q);
                let history = r
                    .applied
                    .iter()
                    .map(|p| PassUp {
                        to: public(&rules::recipient_of(p).expect("applied with a recipient")),
                        recorded_in: session_ref(p),
                        time: p.time.clone(),
                    })
                    .collect();
                let status = match r.in_effect {
                    Some(a) => Status::Closed(in_effect(ctx, index, a)),
                    None if index.status(q) == "in-effect" => Status::Open,
                    None => Status::NotOpen,
                };
                let addressee = public(r.history.last().expect("a question has a recipient"));
                (history, addressee, status)
            };
            Question {
                identity: rules::identity(q),
                raiser: session_ref(q),
                id: q.id.clone(),
                relation,
                need: rules::need_of(q).to_string(),
                label: rules::label_of(q).map(str::to_string),
                state: rules::subject_str(q, "state").map(str::to_string),
                time: q.time.clone(),
                recipient,
                history,
                addressee,
                status,
                unreadable: unreadable_at(index, holders, &q.session.id),
            }
        })
        .collect()
}

fn in_effect(ctx: &Ctx, index: &Index, a: &body::DecisionBody) -> InEffect {
    use crate::decisions::questions::{settled, settled_by};
    let by = settled_by(a);
    let reading = match by.settled_by {
        settled::PERSON_PROGRAM => Some(Reading::Program),
        _ => a.prompt.as_ref().map(|_| {
            if index
                .holders(a)
                .iter()
                .any(|h| standing::verified_in(ctx, h, a))
            {
                Reading::Verified
            } else {
                Reading::Remote
            }
        }),
    };
    InEffect {
        outcome: match a.outcome.as_str() {
            "answered" => Outcome::Answered,
            "settled" => Outcome::Settled,
            _ => Outcome::Withdrawn,
        },
        decider: if rules::person_handle(a).is_some() {
            DeciderKind::Person
        } else {
            DeciderKind::Session
        },
        session: session_ref(a),
        id: a.id.clone(),
        time: a.time.clone(),
        reading,
        program: by.program.map(str::to_string),
    }
}

/// What the read couldn't use in the sessions holding records aimed at
/// the raiser whose session id is `target`.
fn unreadable_at(
    index: &Index,
    holders: &BTreeMap<String, Vec<String>>,
    target: &str,
) -> Vec<Unreadable> {
    let mut out = Vec::new();
    for s in holders.get(target).into_iter().flatten() {
        for e in index.session_entries(s).into_iter().flatten() {
            if let Entry::Unreadable {
                session,
                id,
                reason,
            } = e
            {
                out.push(Unreadable {
                    session: session.clone(),
                    id: id.clone(),
                    reason: reason_of(reason),
                });
            }
        }
    }
    out
}

/// Load what the rules ask for and ask again, until they ask for nothing
/// more. A lookup of every session waits while anything narrower is
/// asked, since a narrower load may answer it. When it is all the rules
/// still ask for (a question its pass-up names that isn't where the
/// pass-up says, or an aimed entry of a kind no target keys), the read is
/// missing with [`Reason::Unbounded`]: it never reads the whole store.
fn read_in(ctx: &Ctx, session: &str) -> Result<(Vec<String>, Vec<Question>), Reason> {
    let local = local_sessions(ctx)?;
    let runs = Runs::new(ctx);
    let run = runs.stands_for(session);
    let mut loaded = Loaded {
        full: run.iter().cloned().collect(),
        ..Loaded::default()
    };
    loop {
        let (index, holders) = build(ctx, &local, &loaded)?;
        let questions = questions(ctx, &index, &runs, &run, &holders);
        let asked = index.asked();
        if asked.is_empty() {
            return Ok((run, questions));
        }
        if asked.sessions.is_empty() && asked.targets.is_empty() {
            return Err(Reason::Unbounded);
        }
        loaded.full.extend(asked.sessions);
        loaded.targets.extend(asked.targets);
    }
}
