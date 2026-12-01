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
//! The one read that grows with the store is a stat of every local
//! session's `ctx/koto/aimed/<raiser's session id>/` directory, never its
//! event log, its decision bodies or any other aimed area. Decisions are
//! read in full only for the session read and the sessions it continues,
//! which raised or passed up the questions, and for the aimed records that
//! stat finds, with what judging them needs: the continues links of the
//! sessions they name, the fence markers and host-verified notes of the
//! sessions holding them, and the decision a settle cites. koto#865 moves
//! this stat onto koto's lazy local index.
//!
//! Every file is opened through [`crate::fs_read`]: no symlink is followed
//! and no FIFO blocks the read. A session directory that can't be
//! stat'ed makes the whole read [`QuestionsRead::Missing`], never a partial
//! answer. An aimed record it can't read counts for nothing, as it does
//! for `koto decisions open`, so the status stays koto's; the read names it
//! in [`Question::unreadable`] so a caller knows the status rests on what
//! was left. Every reason is a fixed word ([`Reason`]) with no path and no
//! file content.
//!
//! The read writes nothing, takes no lock, runs no subprocess and makes no
//! network call.

use std::path::{Path, PathBuf};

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
/// its prompt checked on this host (`verified`), or held only as a remote
/// session's answer (`a remote session's answer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Verified,
    Remote,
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

/// What the question rules read the store through. koto's decisions index
/// and this crate's bounded read both answer it, so the rules are one
/// copy. Each method mirrors the lookup of the same name on koto's
/// `decisions::standing::Index` and `decisions::questions::Runs`.
pub trait QuestionStore {
    /// A stored decision.
    type Body;

    /// Every `passed` pass-up aimed at decision `id` of the session whose
    /// id is `raiser_id`, earliest first by time, then the recording
    /// session's name, then id.
    fn readdresses_of(&self, raiser_id: &str, id: &str) -> Vec<&Self::Body>;
    /// Every answer (`answered`, `settled` or `withdrawn`) aimed at it, in
    /// the same order.
    fn answers_of(&self, raiser_id: &str, id: &str) -> Vec<&Self::Body>;
    /// Every reversal aimed at it.
    fn reversals_of(&self, raiser_id: &str, id: &str) -> Vec<&Self::Body>;
    /// The sessions holding a copy of `body`.
    fn holders(&self, body: &Self::Body) -> Vec<&str>;
    /// Decision `id` of the session called `session`.
    fn find(&self, session: &str, id: &str) -> Option<&Self::Body>;
    /// Whether `body` was written in a fenced session after its fence.
    fn after_fence(&self, body: &Self::Body) -> bool;
    /// `session` and every session it continues.
    fn stands_for(&self, session: &str) -> Vec<String>;
    /// Whether this host verified the prompt of person answer `body` as
    /// held in `holder`.
    fn verified_in(&self, holder: &str, body: &Self::Body) -> bool;
}

/// Read the questions of `session` and the sessions it continues from the
/// local store at `sessions_dir`.
pub fn read(sessions_dir: &Path, session: &str) -> QuestionsRead {
    let _ = (sessions_dir, session);
    todo!("koto#852: the bounded read lands with the shared question rules")
}
