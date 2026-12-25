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

/// How long a launch lease runs from its start, in seconds.
pub const LAUNCH_LEASE_SECS: u64 = 900;

/// How far ahead of koto's clock a caller's time may be and still count.
pub const CALLER_AHEAD_SECS: u64 = 60;

/// How long a program's lease runs when its holder gives no period, in
/// seconds.
pub const PROGRAM_LEASE_SECS: u64 = 120;

/// The shortest and longest period a program may lease for, in seconds.
/// The top is the launch lease's period, so no single lease holds a
/// session longer than a launch does.
pub const LEASE_RANGE: std::ops::RangeInclusive<u64> = 15..=900;

/// The most live leases one anchor keeps.
pub const MAX_HOLDERS: usize = 16;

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

impl Origin {
    pub fn parse(value: &str) -> Result<Self, ModeError> {
        match value {
            "launch" => Ok(Origin::Launch),
            "hand" => Ok(Origin::Hand),
            other => Err(invalid(format!(
                "origin '{}' must be launch or hand",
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

    /// Whether the file holds a launch lease live at `now`.
    fn has_live_launch(&self, now: SystemTime) -> bool {
        self.leases
            .iter()
            .any(|l| l.kind == LeaseKind::Launch && time(&l.expires_at).is_some_and(|t| t > now))
    }

    /// End every launch lease the file holds as the agent's, at `now`.
    /// Call after [`ModeFile::settle`], so only live ones are left to end.
    fn end_launch_leases(&mut self, now: SystemTime) {
        let (launch, kept): (Vec<Lease>, Vec<Lease>) = std::mem::take(&mut self.leases)
            .into_iter()
            .partition(|l| l.kind == LeaseKind::Launch);
        self.leases = kept;
        for lease in launch {
            let end = Ended {
                holder: lease.holder,
                kind: LeaseKind::Launch,
                how: EndHow::AgentAuto,
                ended_at: iso8601_at(now),
            };
            self.ended = latest_end(Some(end), self.ended.take());
        }
    }

    /// Take or renew `holder`'s program lease for `period` seconds from
    /// `now` (PRD R5). Call after [`ModeFile::settle`], so every lease left
    /// is live: a renewal replaces the holder's program lease, and a new
    /// holder is refused when the anchor already keeps [`MAX_HOLDERS`]
    /// live leases of either kind (the cap bounds the file, and a launch
    /// lease is a holder like any other). Leases are keyed by (kind,
    /// holder), so a launch lease of the same name is neither renewed nor
    /// counted as this holder's.
    fn take_program_lease(
        &mut self,
        holder: &str,
        period: u64,
        now: SystemTime,
    ) -> Result<(), ModeError> {
        let is_own = |l: &Lease| l.kind == LeaseKind::Program && l.holder == holder;
        if !self.leases.iter().any(is_own) && self.leases.len() >= MAX_HOLDERS {
            return Err(invalid(format!(
                "anchor already keeps {MAX_HOLDERS} live leases; holder '{holder}' would be one more"
            )));
        }
        self.leases.retain(|l| !is_own(l));
        self.leases.push(Lease {
            holder: holder.to_string(),
            kind: LeaseKind::Program,
            expires_at: iso8601_at(now + Duration::from_secs(period)),
        });
        Ok(())
    }

    /// End `holder`'s program lease at once. A release isn't an ending the
    /// read reports, so nothing goes into `ended`.
    fn release_program_lease(&mut self, holder: &str) {
        self.leases
            .retain(|l| !(l.kind == LeaseKind::Program && l.holder == holder));
    }

    /// Take the launch lease a launch `interactive` implies (PRD R4a):
    /// holder `label`, from the earlier of `at` and `now`, for
    /// [`LAUNCH_LEASE_SECS`]. One already expired at `now` is recorded as
    /// ended by expiry instead.
    fn take_launch_lease(&mut self, label: &str, at: SystemTime, now: SystemTime) {
        let start = at.min(now);
        let lease = Lease {
            holder: label.to_string(),
            kind: LeaseKind::Launch,
            expires_at: iso8601_at(start + Duration::from_secs(LAUNCH_LEASE_SECS)),
        };
        self.leases
            .retain(|l| !(l.kind == LeaseKind::Launch && l.holder == lease.holder));
        if time(&lease.expires_at).is_some_and(|t| t > now) {
            self.leases.push(lease);
        } else {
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

/// Parse an RFC 3339 time: `YYYY-MM-DDTHH:MM:SS`, an optional fraction,
/// and `Z` or a `+HH:MM`/`-HH:MM` offset. Fractions past milliseconds are
/// dropped. A time before 1970 or one that isn't RFC 3339 is
/// `invalid_value`.
pub fn parse_time(what: &str, value: &str) -> Result<SystemTime, ModeError> {
    let bad = || {
        invalid(format!(
            "{what} '{}' must be an RFC 3339 time such as 2026-12-17T20:00:00Z",
            preview(value)
        ))
    };
    let b = value.as_bytes();
    if b.len() < 20 || b.len() > 64 || !value.is_ascii() {
        return Err(bad());
    }
    let shape_ok = b[4] == b'-'
        && b[7] == b'-'
        && matches!(b[10], b'T' | b't')
        && b[13] == b':'
        && b[16] == b':'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&i| b[i].is_ascii_digit());
    if !shape_ok {
        return Err(bad());
    }
    let rest = &value[19..];
    let (frac, zone) = match rest.strip_prefix('.') {
        Some(r) => {
            let digits = r.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return Err(bad());
            }
            (&r[..digits], &r[digits..])
        }
        None => ("0", rest),
    };
    let offset_secs: i64 = match zone {
        "Z" | "z" => 0,
        z if z.len() == 6
            && matches!(z.as_bytes()[0], b'+' | b'-')
            && z.as_bytes()[3] == b':'
            && [1, 2, 4, 5]
                .iter()
                .all(|&i| z.as_bytes()[i].is_ascii_digit()) =>
        {
            let h: i64 = z[1..3].parse().map_err(|_| bad())?;
            let m: i64 = z[4..6].parse().map_err(|_| bad())?;
            if h > 23 || m > 59 {
                return Err(bad());
            }
            let sign = if z.starts_with('-') { -1 } else { 1 };
            sign * (h * 3600 + m * 60)
        }
        _ => return Err(bad()),
    };
    let millis = &frac[..frac.len().min(3)];
    let local = time(&format!("{}T{}.{millis}Z", &value[..10], &value[11..19])).ok_or_else(bad)?;
    let shift = Duration::from_secs(offset_secs.unsigned_abs());
    let utc = if offset_secs >= 0 {
        local.checked_sub(shift)
    } else {
        local.checked_add(shift)
    };
    utc.filter(|t| *t >= SystemTime::UNIX_EPOCH).ok_or_else(bad)
}

/// Parse a lease's `--for`: a whole number of seconds in [`LEASE_RANGE`].
pub fn parse_lease_period(value: &str) -> Result<u64, ModeError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|p| LEASE_RANGE.contains(p))
        .ok_or_else(|| bad_lease_period(value))
}

fn bad_lease_period(value: &str) -> ModeError {
    invalid(format!(
        "lease period '{}' must be a whole number of seconds from {} to {}",
        preview(value),
        LEASE_RANGE.start(),
        LEASE_RANGE.end()
    ))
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
/// counts only when the session's transcript shows its latest input was
/// the person's own typing, made no more than 600 seconds before `now`
/// ([`crate::session::person_turn`]); otherwise it is
/// `person_turn_required`.
fn check_scope<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    person: bool,
    now: SystemTime,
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
    // Only now, with the target on the session's own chain, is the
    // transcript opened. `own` is set: a chain was walked from it.
    if person {
        let own = own.as_deref().unwrap_or_default();
        let root = crate::session::person_turn::transcripts_root();
        crate::session::person_turn::latest_input_is_person(root.as_deref(), own, now)
            .map_err(|r| ModeError::PersonTurnRequired(r.message()))?;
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
    })?;
    Ok(())
}

/// Whether `after` answers as `before` does until the leases `before` holds
/// run out: nothing differs but leases that now end later.
fn only_renewed(before: &ModeFile, after: &ModeFile) -> bool {
    let mut held = after.clone();
    if held.leases.len() != before.leases.len() {
        return false;
    }
    for (now, was) in held.leases.iter_mut().zip(&before.leases) {
        let later = match (time(&now.expires_at), time(&was.expires_at)) {
            (Some(now), Some(was)) => now >= was,
            _ => false,
        };
        if !later {
            return false;
        }
        now.expires_at.clone_from(&was.expires_at);
    }
    held == *before
}

/// Tell the store's readers that `anchor`'s mode file went from `before` to
/// `after`, unless that changes no answer.
fn announce<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    before: &ModeFile,
    after: &ModeFile,
) {
    if !only_renewed(before, after) {
        use crate::engine::change_signal::{note, Kind};
        note(&store.session_dir(anchor), Kind::Mode, None);
    }
}

/// Take `anchor`'s family lock, waiting at most [`LOCK_WAIT`].
fn lock<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
) -> Result<anchor::FamilyLock, ModeError> {
    anchor::lock_anchor_within(store, anchor, LOCK_WAIT)
        .map_err(|e| {
            ModeError::StoreUnreadable(format!(
                "the lock of anchor '{anchor}' can't be taken: {e:#}"
            ))
        })?
        .ok_or_else(|| {
            ModeError::StoreUnreadable(format!(
                "the lock of anchor '{anchor}' wasn't free within {} seconds",
                LOCK_WAIT.as_secs()
            ))
        })
}

/// What a change asks of the chain beyond the asked anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The asked anchor only.
    Anchor,
    /// Also end every live launch lease on the chain, as an agent's `auto`
    /// does (PRD R2).
    EndLaunchLeases,
}

/// Run `change` on `runner_id`'s anchor file under its lock, then answer
/// as a read right after would. A change that fails writes nothing. When
/// the change ends launch leases, every older anchor of the chain holding
/// a live one is locked too, newest first and each family once (the
/// family lock isn't reentrant), before anything is written, so a lock
/// that can't be taken leaves every file as
/// it was. A file the change leaves as it was isn't rewritten.
fn write_locked<S, F>(
    store: &S,
    runner_id: &str,
    now: SystemTime,
    change: F,
) -> Result<Read, ModeError>
where
    S: ContextStore + SessionBackend + ?Sized,
    F: FnOnce(&mut ModeFile, &Chain) -> Result<Reach, ModeError>,
{
    let target = anchor_chain::anchor_of(store, runner_id)?;
    let mut held = vec![(
        anchor::family_base(&target).to_string(),
        lock(store, &target)?,
    )];
    let chain = anchor_chain::walk(store, runner_id)?;
    let before = read_mode_file(&store.session_dir(&target))?.unwrap_or_else(ModeFile::new);
    let mut file = before.clone();
    file.settle(now);
    let reach = change(&mut file, &chain)?;

    let mut older = Vec::new();
    if reach == Reach::EndLaunchLeases {
        file.end_launch_leases(now);
        for link in chain.links.iter().filter(|l| l.anchor != target) {
            if !link.file.as_ref().is_some_and(|f| f.has_live_launch(now)) {
                continue;
            }
            let family = anchor::family_base(&link.anchor);
            if !held.iter().any(|(f, _)| f == family) {
                held.push((family.to_string(), lock(store, &link.anchor)?));
            }
            // Read again under the lock: the walk's copy was read without it.
            let Some(prior) = read_mode_file(&store.session_dir(&link.anchor))? else {
                continue;
            };
            let mut ended = prior.clone();
            ended.settle(now);
            ended.end_launch_leases(now);
            if ended != prior {
                older.push((link.anchor.clone(), prior, ended));
            }
        }
    }
    if file != before {
        store_file(store, &target, &file)?;
        announce(store, &target, &before, &file);
    }
    for (anchor, prior, file) in &older {
        store_file(store, anchor, file)?;
        announce(store, anchor, prior, file);
    }
    let read = get(store, runner_id, now, None);
    drop(held);
    read
}

/// The nearest record on `chain`.
fn nearest_record(chain: &Chain) -> Option<&Record> {
    chain
        .links
        .iter()
        .find_map(|l| l.file.as_ref()?.record.as_ref())
}

/// Write a hand-set mode into `file`, `chain` being the asked id's chain:
/// a person's replaces the record and clears an agent's switch; an agent's
/// `auto` over a person's `hand` record, the nearest on the chain, keeps
/// that record and writes its switch beside it; any other replaces the
/// record. An agent's `auto` ends the chain's launch leases either way.
fn apply_hand(
    file: &mut ModeFile,
    chain: &Chain,
    mode: Mode,
    by: Setter,
    label: &str,
    set_at: String,
) -> Reach {
    match by {
        Setter::Agent if nearest_record(chain).is_some_and(Record::is_persons_hand) => {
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
    if by == Setter::Agent {
        Reach::EndLaunchLeases
    } else {
        Reach::Anchor
    }
}

/// Record a launch value into `file` (PRD R4, R4a): only when no anchor of
/// `chain` holds a record, with koto's clock as the set time, and with the
/// launch lease a launch `interactive` implies.
fn apply_launch(file: &mut ModeFile, chain: &Chain, launch: &Launch, now: SystemTime) {
    if file.record.is_some() || nearest_record(chain).is_some() {
        return;
    }
    file.record = Some(Record {
        mode: launch.mode,
        origin: Origin::Launch,
        set_by: launch.by,
        label: launch.label.clone(),
        set_at: iso8601_at(now),
    });
    if launch.mode == Mode::Interactive {
        file.take_launch_lease(&launch.label, launch.at, now);
    }
}

/// Refuse a write that may come only from outside an agent session: a
/// launch value or a caller's values on a read (PRD R5a).
pub fn refuse_inside(scope: &SessionScope, what: &str) -> Result<(), ModeError> {
    match scope {
        SessionScope::Outside => Ok(()),
        SessionScope::Conflict | SessionScope::Inside { .. } => Err(ModeError::OtherSession(
            format!("{what} can't come from inside an agent session; run it from outside any agent session"),
        )),
    }
}

/// Set `runner_id`'s mode by hand (PRD R2). A person's set replaces the
/// anchor's record and clears an agent's switch there. An agent may set
/// only `auto`: over a person's `hand` record, the nearest on the chain, it
/// keeps that record and writes its switch beside it on the asked anchor;
/// otherwise it replaces the anchor's record with its own. An agent's
/// `auto` also ends every live launch lease on the chain, with `how`
/// `agent_auto`.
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
        return Err(agent_interactive());
    }
    // The scope first, so a process inside an agent session learns nothing
    // about ids off its own chain, not even whether they exist.
    check_scope(store, scope, runner_id, by == Setter::Person, now)?;
    anchor_chain::anchor_of(store, runner_id)?;
    let set_at = iso8601_at(now);
    write_locked(store, runner_id, now, |file, chain| {
        Ok(apply_hand(file, chain, mode, by, label, set_at))
    })
}

fn agent_interactive() -> ModeError {
    invalid("an agent may set only auto; a session is set interactive by a person".to_string())
}

/// The mode a session was launched with, as its launcher gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub mode: Mode,
    pub by: Setter,
    pub at: SystemTime,
    pub label: String,
}

impl Launch {
    fn check(&self) -> Result<(), ModeError> {
        check_label("label", &self.label)?;
        if self.by == Setter::Agent && self.mode == Mode::Interactive {
            return Err(agent_interactive());
        }
        Ok(())
    }
}

/// Record the mode `runner_id` was launched with (PRD R4, R4a). Ignored,
/// exiting 0, when the chain already holds a record. Refused inside an
/// agent session.
pub fn launch<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    launch: &Launch,
    now: SystemTime,
) -> Result<Read, ModeError> {
    launch.check()?;
    refuse_inside(scope, "a launch value")?;
    anchor_chain::anchor_of(store, runner_id)?;
    write_locked(store, runner_id, now, |file, chain| {
        apply_launch(file, chain, launch, now);
        Ok(Reach::Anchor)
    })
}

/// Take or renew `holder`'s program lease on `runner_id`'s anchor for
/// `period` seconds from koto's clock (PRD R5). Refused inside an agent
/// session.
pub fn lease<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    holder: &str,
    period: u64,
    now: SystemTime,
) -> Result<Read, ModeError> {
    check_label("holder", holder)?;
    if !LEASE_RANGE.contains(&period) {
        return Err(bad_lease_period(&period.to_string()));
    }
    refuse_inside(scope, "a lease")?;
    write_locked(store, runner_id, now, |file, _| {
        file.take_program_lease(holder, period, now)?;
        Ok(Reach::Anchor)
    })
}

/// Release `holder`'s program lease on `runner_id`'s anchor (PRD R5): it
/// ends at once and isn't recorded as ended. Releasing a holder with no
/// live lease changes nothing. Refused inside an agent session.
pub fn release<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    holder: &str,
    now: SystemTime,
) -> Result<Read, ModeError> {
    check_label("holder", holder)?;
    refuse_inside(scope, "a lease release")?;
    write_locked(store, runner_id, now, |file, _| {
        file.release_program_lease(holder);
        Ok(Reach::Anchor)
    })
}

/// A caller's report that a person was active in a session at `at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityReport {
    pub at: SystemTime,
    pub label: String,
}

/// Keep `report` on `file` when it is the latest the chain has heard
/// (PRD R6): one no later than the nearest activity on the chain, or more
/// than [`CALLER_AHEAD_SECS`] ahead of `now`, is ignored. The nearest is
/// compared, not only the anchor's own, because the read takes the nearest:
/// an older report stored on a newer anchor would hide a later one behind it.
fn apply_activity(file: &mut ModeFile, chain: &Chain, report: &ActivityReport, now: SystemTime) {
    if report.at > now + Duration::from_secs(CALLER_AHEAD_SECS) {
        return;
    }
    let held = file.activity.as_ref().or_else(|| {
        chain
            .links
            .iter()
            .find_map(|l| l.file.as_ref()?.activity.as_ref())
    });
    if held.is_some_and(|a| time(&a.at).is_some_and(|t| report.at <= t)) {
        return;
    }
    file.activity = Some(Activity {
        at: iso8601_at(report.at),
        label: report.label.clone(),
    });
}

/// Report that a person was active in `runner_id`'s session (PRD R6). An
/// older report than the one held, or one too far ahead of koto's clock, is
/// ignored and still answers. Refused inside an agent session.
pub fn report_activity<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    report: &ActivityReport,
    now: SystemTime,
) -> Result<Read, ModeError> {
    check_label("label", &report.label)?;
    refuse_inside(scope, "an activity report")?;
    write_locked(store, runner_id, now, |file, chain| {
        apply_activity(file, chain, report, now);
        Ok(Reach::Anchor)
    })
}

/// A caller's own record of a session's mode, carried on a read (PRD R7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerRecord {
    pub mode: Mode,
    pub origin: Origin,
    pub by: Setter,
    pub at: SystemTime,
    pub label: String,
}

/// What a caller carries on a read (PRD R7): its own record of the
/// session's mode, its latest report of a person's activity, or both.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallerValues {
    pub record: Option<CallerRecord>,
    pub activity: Option<ActivityReport>,
}

/// A record alone, so a caller with no activity to report passes its
/// record as it did before activity existed.
impl From<&CallerRecord> for CallerValues {
    fn from(record: &CallerRecord) -> Self {
        CallerValues {
            record: Some(record.clone()),
            activity: None,
        }
    }
}

impl CallerValues {
    fn check(&self) -> Result<(), ModeError> {
        if let Some(caller) = &self.record {
            check_label("label", &caller.label)?;
            if caller.by == Setter::Agent && caller.mode == Mode::Interactive {
                return Err(agent_interactive());
            }
        }
        if let Some(report) = &self.activity {
            check_label("label", &report.label)?;
        }
        Ok(())
    }

    /// Apply the record as [`apply_caller`] and the activity as
    /// [`apply_activity`] would.
    fn apply(&self, file: &mut ModeFile, chain: &Chain, now: SystemTime) -> Reach {
        if let Some(report) = &self.activity {
            apply_activity(file, chain, report, now);
        }
        match &self.record {
            Some(caller) => apply_caller(file, chain, caller, now),
            None => Reach::Anchor,
        }
    }
}

/// Apply a caller's record to `file`: a `launch` one as [`launch`] would;
/// a `hand` one only when no more than [`CALLER_AHEAD_SECS`] ahead of
/// `now` and strictly later than the chain's nearest record (or when the
/// chain holds none), keeping the caller's time.
fn apply_caller(
    file: &mut ModeFile,
    chain: &Chain,
    caller: &CallerRecord,
    now: SystemTime,
) -> Reach {
    match caller.origin {
        Origin::Launch => {
            let launch = Launch {
                mode: caller.mode,
                by: caller.by,
                at: caller.at,
                label: caller.label.clone(),
            };
            apply_launch(file, chain, &launch, now);
            Reach::Anchor
        }
        Origin::Hand => {
            if caller.at > now + Duration::from_secs(CALLER_AHEAD_SECS) {
                return Reach::Anchor;
            }
            let later = nearest_record(chain)
                .is_none_or(|r| time(&r.set_at).is_some_and(|t| caller.at > t));
            // An agent's switch already kept beside a person's record is
            // the same report again, not a later one.
            let repeat = file
                .agent_switch
                .as_ref()
                .is_some_and(|s| time(&s.set_at).is_some_and(|t| caller.at <= t));
            if !later || (caller.by == Setter::Agent && repeat) {
                return Reach::Anchor;
            }
            let set_at = iso8601_at(caller.at);
            apply_hand(file, chain, caller.mode, caller.by, &caller.label, set_at)
        }
    }
}

/// Read `runner_id`'s mode at `now` carrying a caller's values (PRD R7):
/// its record and its activity report, applied to the asked anchor under
/// its lock before the answer. When koto holds no anchor for the id,
/// nothing is written and the answer comes from the caller's values alone,
/// with `anchored` false and `source` `caller`. Refused inside an agent
/// session.
pub fn get_with_caller<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    scope: &SessionScope,
    runner_id: &str,
    values: impl Into<CallerValues>,
    now: SystemTime,
    window: Option<u64>,
) -> Result<Read, ModeError> {
    let values = values.into();
    values.check()?;
    refuse_inside(scope, "a caller's values on a read")?;
    match anchor_chain::anchor_of(store, runner_id) {
        Ok(_) => {}
        Err(ModeError::NoAnchor(_)) => {
            return Ok(caller_only(runner_id, &values, now, window));
        }
        Err(e) => return Err(e),
    }
    let read = write_locked(store, runner_id, now, |file, chain| {
        Ok(values.apply(file, chain, now))
    })?;
    match window {
        None => Ok(read),
        Some(_) => get(store, runner_id, now, window),
    }
}

/// The answer from a caller's values alone, for a runner id koto holds no
/// anchor for: the record they imply, the launch lease a launch
/// `interactive` would take and no other lease, and the activity they
/// report. Writes nothing.
fn caller_only(
    runner_id: &str,
    values: &CallerValues,
    now: SystemTime,
    window: Option<u64>,
) -> Read {
    let empty = Chain {
        links: Vec::new(),
        anchors_opened: 0,
    };
    let mut file = ModeFile::new();
    values.apply(&mut file, &empty, now);
    file.settle(now);
    let chain = Chain {
        links: vec![anchor_chain::Link {
            anchor: String::new(),
            file: Some(file),
        }],
        anchors_opened: 0,
    };
    let window = Duration::from_secs(window.unwrap_or(DEFAULT_WINDOW_SECS));
    let mut answer = answer(runner_id, &chain, now, window);
    answer.anchored = false;
    answer.source = "caller".to_string();
    Read {
        answer,
        anchors_opened: 0,
    }
}

#[cfg(test)]
#[path = "mode/tests.rs"]
mod session_mode_tests;
