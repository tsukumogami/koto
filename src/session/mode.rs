//! A session's mode: the record of whether it runs `auto` or
//! `interactive`, the leases that say its owner is there, the activity a
//! caller reported, and the one read that answers "interactive now, and
//! why" (DESIGN-session-mode.md).
//!
//! Everything lives in one host-local file per anchor, [`MODE_KEY`],
//! written read-modify-write under the anchor's family lock through
//! [`anchor::write_anchor_key`], and never synced or imported. A read walks
//! the chain ([`anchor_chain::walk`]) and applies the rule in [`answer`] at
//! koto's clock, so nothing about presence needs a background process.

use std::io::Read as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::engine::types::{iso8601_at, parse_timestamp_to_systemtime};
use crate::session::anchor::{self, MODE_KEY};
use crate::session::anchor_chain::{self, Chain};
use crate::session::context::ContextStore;
use crate::session::SessionBackend;

/// The largest mode file read; a larger one is unreadable.
pub const MAX_MODE_FILE_BYTES: u64 = 64 * 1024;

/// How long a write waits for the anchor's lock before giving up.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The activity window a read uses when its reader gives none, in seconds.
pub const DEFAULT_WINDOW_SECS: u64 = 900;

/// The narrowest and widest activity window a reader may ask for.
pub const WINDOW_RANGE: std::ops::RangeInclusive<u64> = 1..=86_400;

/// The longest label or holder.
pub const MAX_LABEL: usize = 64;

// ---------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------

/// A session's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Interactive,
}

/// Where a record came from: the mode a session was launched with, or one
/// set afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Launch,
    Hand,
}

/// Who set a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Setter {
    Person,
    Agent,
}

/// What took a lease: koto for a launch `interactive`, or a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    Launch,
    Program,
}

/// How a lease ended other than by release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndHow {
    Expired,
    AgentAuto,
}

/// Why a read answered as it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Because {
    Hand,
    Lease,
    Activity,
    Record,
    NoRecord,
}

impl Mode {
    pub fn parse(value: &str) -> Result<Self, ModeError> {
        match value {
            "auto" => Ok(Mode::Auto),
            "interactive" => Ok(Mode::Interactive),
            other => Err(invalid(format!(
                "mode '{}' must be auto or interactive",
                preview(other)
            ))),
        }
    }
}

impl Setter {
    pub fn parse(value: &str) -> Result<Self, ModeError> {
        match value {
            "person" => Ok(Setter::Person),
            "agent" => Ok(Setter::Agent),
            other => Err(invalid(format!(
                "setter '{}' must be person or agent",
                preview(other)
            ))),
        }
    }
}

/// A session's mode record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub mode: Mode,
    pub origin: Origin,
    pub set_by: Setter,
    pub label: String,
    pub set_at: String,
}

impl Record {
    fn is_persons_hand(&self) -> bool {
        self.origin == Origin::Hand && self.set_by == Setter::Person
    }
}

/// A report that the owner is in a session, or on the way to it, held
/// until `expires_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub holder: String,
    pub kind: LeaseKind,
    pub expires_at: String,
}

/// The lease that ended most recently other than by release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub holder: String,
    pub kind: LeaseKind,
    pub how: EndHow,
    pub ended_at: String,
}

/// An agent's `auto` kept beside a person's `hand` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSwitch {
    pub label: String,
    pub set_at: String,
}

/// The latest time a caller reported a person active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub at: String,
    pub label: String,
}

/// What one anchor's [`MODE_KEY`] holds. Every member is optional.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModeFile {
    pub v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Record>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<Lease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_switch: Option<AgentSwitch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<Activity>,
}

impl ModeFile {
    fn new() -> Self {
        ModeFile {
            v: 1,
            ..ModeFile::default()
        }
    }

    /// Whether every time the file holds parses.
    fn times_parse(&self) -> bool {
        let mut times: Vec<&str> = Vec::new();
        if let Some(r) = &self.record {
            times.push(&r.set_at);
        }
        times.extend(self.leases.iter().map(|l| l.expires_at.as_str()));
        if let Some(e) = &self.ended {
            times.push(&e.ended_at);
        }
        if let Some(s) = &self.agent_switch {
            times.push(&s.set_at);
        }
        if let Some(a) = &self.activity {
            times.push(&a.at);
        }
        times.into_iter().all(|t| time(t).is_some())
    }

    /// Move every lease expired at `now` into `ended`, keeping the one
    /// that ended last.
    fn settle(&mut self, now: SystemTime) {
        let (live, expired): (Vec<Lease>, Vec<Lease>) = std::mem::take(&mut self.leases)
            .into_iter()
            .partition(|l| time(&l.expires_at).is_some_and(|t| t > now));
        self.leases = live;
        for lease in expired {
            self.ended = latest_end(self.ended.take(), Some(expired_end(&lease)));
        }
    }
}

// ---------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------

/// Why a mode command changed nothing and printed no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeError {
    /// koto holds no anchor for the runner id.
    NoAnchor(String),
    /// A value outside its range or grammar.
    InvalidValue(String),
    /// A write from inside an agent session aimed outside its own chain.
    OtherSession(String),
    /// A person's set from inside an agent session without a person's turn.
    PersonTurnRequired(String),
    /// The store can't be read or written, or the lock can't be taken.
    StoreUnreadable(String),
}

impl ModeError {
    /// The code the error object names.
    pub fn code(&self) -> &'static str {
        match self {
            ModeError::NoAnchor(_) => "no_anchor",
            ModeError::InvalidValue(_) => "invalid_value",
            ModeError::OtherSession(_) => "other_session",
            ModeError::PersonTurnRequired(_) => "person_turn_required",
            ModeError::StoreUnreadable(_) => "store_unreadable",
        }
    }

    /// The process exit code: 3 for an unreadable store, 2 otherwise.
    pub fn exit_code(&self) -> i32 {
        match self {
            ModeError::StoreUnreadable(_) => 3,
            _ => 2,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            ModeError::NoAnchor(m)
            | ModeError::InvalidValue(m)
            | ModeError::OtherSession(m)
            | ModeError::PersonTurnRequired(m)
            | ModeError::StoreUnreadable(m) => m,
        }
    }
}

impl std::fmt::Display for ModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for ModeError {}

fn invalid(message: String) -> ModeError {
    ModeError::InvalidValue(message)
}

fn preview(value: &str) -> String {
    value.chars().take(64).collect()
}

/// Check a label or holder: 1 to 64 characters from letters, digits, `.`,
/// `_`, `:` and `-`.
pub fn check_label(what: &str, value: &str) -> Result<(), ModeError> {
    let ok = (1..=MAX_LABEL).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "{what} '{}' must be 1 to {MAX_LABEL} characters from A-Z a-z 0-9 . _ : -",
            preview(value)
        )))
    }
}

/// Parse a read's `--window`: a whole number of seconds in
/// [`WINDOW_RANGE`].
pub fn parse_window(value: &str) -> Result<u64, ModeError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|w| WINDOW_RANGE.contains(w))
        .ok_or_else(|| {
            invalid(format!(
                "window '{}' must be a whole number of seconds from {} to {}",
                preview(value),
                WINDOW_RANGE.start(),
                WINDOW_RANGE.end()
            ))
        })
}

// ---------------------------------------------------------------------
// Where a command runs
// ---------------------------------------------------------------------

/// Where a command runs relative to agent sessions, as the writes judge it
/// (`crate::host_env::session_scope` reads it from the environment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionScope {
    /// No id-shaped `CLAUDE_CODE_SESSION_ID` and no `KOTO_ANCHOR`: a
    /// program or a person at a shell.
    Outside,
    /// Inside an agent session whose own runner id is `own`: the id-shaped
    /// `CLAUDE_CODE_SESSION_ID`, else the id `KOTO_ANCHOR` names. `None`
    /// when neither yields one, so no target is on its chain.
    Inside { own: Option<String> },
    /// Both variables name a runner id and they differ.
    Conflict,
}

// ---------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------

fn time(value: &str) -> Option<SystemTime> {
    parse_timestamp_to_systemtime(value)
}

/// The mode file of the session whose directory is `session_dir`: `None`
/// when it has none, `store_unreadable` when it is there and can't be
/// read, isn't a file, is over [`MAX_MODE_FILE_BYTES`], doesn't parse, or
/// isn't version 1. Read with `lstat` first, so a symlink is never
/// followed, and with no lock.
pub fn read_mode_file(session_dir: &Path) -> Result<Option<ModeFile>, ModeError> {
    let path = session_dir.join("ctx").join(MODE_KEY);
    let unreadable = |why: &str| {
        Err(ModeError::StoreUnreadable(format!(
            "the mode file {} {why}",
            path.display()
        )))
    };
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return unreadable("can't be read"),
    };
    if !meta.file_type().is_file() {
        return unreadable("isn't a file");
    }
    if meta.len() > MAX_MODE_FILE_BYTES {
        return unreadable("is too large");
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_MODE_FILE_BYTES + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return unreadable("can't be read");
    }
    if bytes.len() as u64 > MAX_MODE_FILE_BYTES {
        return unreadable("is too large");
    }
    match serde_json::from_slice::<ModeFile>(&bytes) {
        Ok(file) if file.v == 1 && file.times_parse() => Ok(Some(file)),
        Ok(file) if file.v != 1 => unreadable("is a version this koto doesn't know"),
        _ => unreadable("doesn't parse"),
    }
}

// ---------------------------------------------------------------------
// The read
// ---------------------------------------------------------------------

/// The read's answer (PRD R9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub v: u32,
    pub runner_id: String,
    pub anchored: bool,
    pub source: String,
    pub read_at: String,
    pub interactive: bool,
    pub because: Because,
    pub record: Option<Record>,
    pub leases: Vec<Lease>,
    pub ended: Option<Ended>,
    pub agent_switch: Option<AgentSwitch>,
    pub activity: Option<Activity>,
}

/// A read's answer and how many anchors it opened.
#[derive(Debug, Clone)]
pub struct Read {
    pub answer: Answer,
    pub anchors_opened: usize,
}

fn expired_end(lease: &Lease) -> Ended {
    Ended {
        holder: lease.holder.clone(),
        kind: lease.kind,
        how: EndHow::Expired,
        ended_at: lease.expires_at.clone(),
    }
}

/// The later-ending of two ended leases.
fn latest_end(a: Option<Ended>, b: Option<Ended>) -> Option<Ended> {
    match (a, b) {
        (Some(a), Some(b)) => {
            if time(&b.ended_at) > time(&a.ended_at) {
                Some(b)
            } else {
                Some(a)
            }
        }
        (a, b) => a.or(b),
    }
}

/// Apply the read rule (PRD R8) to a walked chain at `now`. The record,
/// the activity and the agent's switch each come from the nearest anchor
/// that holds one (the switch only from the record's anchor or a nearer
/// one), the live leases from every anchor, and the ended lease is the
/// latest of every anchor's stored one and any lease expired since it was
/// written. Writes nothing.
pub fn answer(runner_id: &str, chain: &Chain, now: SystemTime, window: Duration) -> Answer {
    let files: Vec<&ModeFile> = chain.links.iter().filter_map(|l| l.file.as_ref()).collect();
    let record_at = chain
        .links
        .iter()
        .position(|l| l.file.as_ref().is_some_and(|f| f.record.is_some()));
    let record = record_at.and_then(|i| chain.links[i].file.as_ref()?.record.clone());
    let agent_switch = record
        .as_ref()
        .filter(|r| r.is_persons_hand())
        .and_then(|_| {
            chain.links[..=record_at?]
                .iter()
                .find_map(|l| l.file.as_ref()?.agent_switch.clone())
        });
    let activity = files.iter().find_map(|f| f.activity.clone());

    let mut leases = Vec::new();
    let mut ended = None;
    for file in &files {
        ended = latest_end(ended, file.ended.clone());
        for lease in &file.leases {
            if time(&lease.expires_at).is_some_and(|t| t > now) {
                leases.push(lease.clone());
            } else {
                ended = latest_end(ended, Some(expired_end(lease)));
            }
        }
    }
    leases.sort_by(|a, b| {
        time(&a.expires_at)
            .cmp(&time(&b.expires_at))
            .then_with(|| a.holder.cmp(&b.holder))
    });

    let recent = activity
        .as_ref()
        .and_then(|a| time(&a.at))
        .is_some_and(|at| now < at + window);
    let (interactive, because) = match &record {
        Some(r) if r.is_persons_hand() => (r.mode == Mode::Interactive, Because::Hand),
        _ if !leases.is_empty() => (true, Because::Lease),
        _ if recent => (true, Because::Activity),
        Some(_) => (false, Because::Record),
        None => (true, Because::NoRecord),
    };
    Answer {
        v: 1,
        runner_id: runner_id.to_string(),
        anchored: true,
        source: "koto".to_string(),
        read_at: iso8601_at(now),
        interactive,
        because,
        record,
        leases,
        ended,
        agent_switch,
        activity,
    }
}

/// Read `runner_id`'s mode at `now`, with an activity window of `window`
/// seconds ([`DEFAULT_WINDOW_SECS`] when `None`). Writes nothing.
pub fn get<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    runner_id: &str,
    now: SystemTime,
    window: Option<u64>,
) -> Result<Read, ModeError> {
    let chain = anchor_chain::walk(store, runner_id)?;
    let window = Duration::from_secs(window.unwrap_or(DEFAULT_WINDOW_SECS));
    Ok(Read {
        answer: answer(runner_id, &chain, now, window),
        anchors_opened: chain.anchors_opened,
    })
}

// ---------------------------------------------------------------------
// Writes
// ---------------------------------------------------------------------

/// Refuse a write `scope` may not make on `runner_id`, before anything is
/// written: every write from a process whose two session variables
/// disagree, and from inside an agent session any write aimed off its own
/// chain. `person` marks a person's set, which inside an agent session
/// needs a person's turn; until that check exists it is refused outright.
fn check_scope<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    person: bool,
) -> Result<(), ModeError> {
    let own =
        match scope {
            SessionScope::Outside => return Ok(()),
            SessionScope::Conflict => return Err(ModeError::OtherSession(
                "CLAUDE_CODE_SESSION_ID and KOTO_ANCHOR name different sessions, so koto can't \
                 tell which session this command runs in"
                    .to_string(),
            )),
            SessionScope::Inside { own } => own,
        };
    // An own id with no anchor holds no chain; an own chain koto can't
    // read is the store's failure, not the caller's.
    let on_chain = match own.as_deref().map(|own| anchor_chain::walk(store, own)) {
        Some(Ok(chain)) => chain.holds(runner_id),
        Some(Err(e @ ModeError::StoreUnreadable(_))) => return Err(e),
        Some(Err(_)) | None => false,
    };
    if !on_chain {
        return Err(ModeError::OtherSession(format!(
            "runner id '{runner_id}' isn't on this agent session's own chain; set another \
             session's mode from a shell outside any agent session"
        )));
    }
    if person {
        return Err(ModeError::PersonTurnRequired(
            "a set as person from inside an agent session needs a person's turn; run it from a \
             shell outside the session"
                .to_string(),
        ));
    }
    Ok(())
}

/// Write `file` as `anchor`'s mode file.
fn store_file<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    file: &ModeFile,
) -> Result<(), ModeError> {
    let bytes = serde_json::to_vec(file)
        .map_err(|e| ModeError::StoreUnreadable(format!("the mode file can't be encoded: {e}")))?;
    anchor::write_anchor_key(store, anchor, MODE_KEY, &bytes).map_err(|e| {
        ModeError::StoreUnreadable(format!(
            "the mode file of anchor '{anchor}' can't be written: {e:#}"
        ))
    })
}

/// Run `change` on `runner_id`'s anchor file under its lock, then answer
/// as a read right after would.
fn write_locked<S, F>(
    store: &S,
    runner_id: &str,
    now: SystemTime,
    change: F,
) -> Result<Read, ModeError>
where
    S: ContextStore + SessionBackend + ?Sized,
    F: FnOnce(&mut ModeFile, &Chain),
{
    let target = anchor_chain::anchor_of(store, runner_id)?;
    let _lock = anchor::lock_anchor_within(store, &target, LOCK_WAIT)
        .map_err(|e| {
            ModeError::StoreUnreadable(format!(
                "the lock of anchor '{target}' can't be taken: {e:#}"
            ))
        })?
        .ok_or_else(|| {
            ModeError::StoreUnreadable(format!(
                "the lock of anchor '{target}' wasn't free within {} seconds",
                LOCK_WAIT.as_secs()
            ))
        })?;
    let chain = anchor_chain::walk(store, runner_id)?;
    let mut file = read_mode_file(&store.session_dir(&target))?.unwrap_or_else(ModeFile::new);
    file.settle(now);
    change(&mut file, &chain);
    store_file(store, &target, &file)?;
    get(store, runner_id, now, None)
}

/// Set `runner_id`'s mode by hand (PRD R2). A person's set replaces the
/// anchor's record and clears an agent's switch there. An agent may set
/// only `auto`: over a person's `hand` record, the nearest on the chain, it
/// keeps that record and writes its switch beside it on the asked anchor;
/// otherwise it replaces the anchor's record with its own.
pub fn set<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    mode: Mode,
    by: Setter,
    label: &str,
    now: SystemTime,
) -> Result<Read, ModeError> {
    check_label("label", label)?;
    if by == Setter::Agent && mode == Mode::Interactive {
        return Err(invalid(
            "an agent may set only auto; a session is set interactive by a person".to_string(),
        ));
    }
    // The scope first, so a process inside an agent session learns nothing
    // about ids off its own chain, not even whether they exist.
    check_scope(store, scope, runner_id, by == Setter::Person)?;
    anchor_chain::anchor_of(store, runner_id)?;
    let set_at = iso8601_at(now);
    write_locked(store, runner_id, now, |file, chain| {
        let nearest = chain
            .links
            .iter()
            .find_map(|l| l.file.as_ref()?.record.as_ref());
        match by {
            Setter::Agent if nearest.is_some_and(Record::is_persons_hand) => {
                file.agent_switch = Some(AgentSwitch {
                    label: label.to_string(),
                    set_at,
                });
            }
            _ => {
                file.record = Some(Record {
                    mode,
                    origin: Origin::Hand,
                    set_by: by,
                    label: label.to_string(),
                    set_at,
                });
                if by == Setter::Person {
                    file.agent_switch = None;
                }
            }
        }
    })
}

#[cfg(test)]
#[path = "mode/tests.rs"]
mod session_mode_tests;
