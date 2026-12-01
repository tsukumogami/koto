//! Reads that follow records between sessions instead of scanning the
//! store: from a harness session's anchors to the workflows they held.
//!
//! [`session_workflows`] answers "which workflows did this agent session
//! run, and where is each one", for `koto session workflows` and for any
//! program that links this crate, through one [`ChainSource`]. A source
//! reads one store: [`crate::source::LocalDirSource`] reads a sessions
//! directory, koto's own or the cloud backend's local mirror of it.
//!
//! The read starts from the anchor `anchor-<ID>`, follows its successors
//! `-s2`, `-s3` and on by name, lists each anchor's holds pointers
//! (`ctx/koto/holds/<W>`), and keeps a pointer only when the workflow's own
//! held-by link names the same anchor. Each workflow's entry comes from its
//! log and template ([`workflow_view`]), or, once it is gone, from the
//! host's finished record of it. Nothing is written, locked or recorded.

pub mod local;
pub mod workflow_view;

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::Serialize;

use crate::engine::types::{
    parse_timestamp_to_systemtime, Event, EventPayload, SessionKind, StateFileHeader,
};
use crate::template::types::PathTemplate;

pub use workflow_view::{MoveKind, Position, PositionState, Transition};

/// The version of [`WorkflowsRead`]'s JSON. A new field leaves it at 1.
pub const WORKFLOWS_READ_VERSION: u32 = 1;

/// The most anchors one family walk reads.
pub const MAX_CHAIN_HOPS: usize = 1024;

/// The most entries one anchor's holds listing reads.
pub const MAX_POINTERS_PER_HOLDER: usize = 1000;

/// The cap on one link or pointer body, the cap every link reader keeps.
pub const MAX_OBJECT_BYTES: u64 = 4 * 1024;

/// An anchor's name is this prefix and the harness session id.
pub const ANCHOR_PREFIX: &str = "anchor-";

/// The ending of an anchor's close session.
const CLOSED_SUFFIX: &str = "-closed";

/// Which store a read came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    /// The local backend's sessions directory.
    Local,
    /// The cloud backend's local mirror, which can trail the bucket.
    LocalMirror,
    /// The cloud bucket.
    Bucket,
}

/// A link kind, as its key component reads under `koto/links/<kind>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Continues,
    DispatchedBy,
    HeldBy,
}

impl LinkKind {
    /// The kind's key component.
    pub const fn as_str(self) -> &'static str {
        match self {
            LinkKind::Continues => "continues",
            LinkKind::DispatchedBy => "dispatched-by",
            LinkKind::HeldBy => "held-by",
        }
    }
}

/// An area of pointers a session keeps to other sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerArea {
    /// `koto/holds/<W>` under an anchor: one per workflow it held.
    Holds,
}

impl PointerArea {
    /// The area's context key prefix, without a trailing slash.
    pub const fn key(self) -> &'static str {
        match self {
            PointerArea::Holds => "koto/holds",
        }
    }
}

/// Why a read stopped short of everything it would otherwise have read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    /// The family had more anchors than [`Limits::hops`].
    HopCap,
    /// An anchor's holds listing had more entries than
    /// [`Limits::pointers_per_holder`]. A source that reads over a network
    /// sets it too when its request budget runs out.
    RequestBudget,
    /// A successor's name is held by a session that isn't an anchor.
    BrokenHop,
    /// An anchor of the family was created before koto recorded holds, so
    /// a workflow it held may have no pointer.
    PointersPredateRecord,
}

/// How much one read may read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// The most anchors in one family.
    pub hops: usize,
    /// The most entries one anchor's holds listing reads.
    pub pointers_per_holder: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            hops: MAX_CHAIN_HOPS,
            pointers_per_holder: MAX_POINTERS_PER_HOLDER,
        }
    }
}

/// One pointer from a listing: the session it names and what its body
/// says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    /// The session the pointer names, its file name in the listing.
    pub holder: String,
    /// That session's id, as the pointer's writer saw it.
    pub holder_session_id: String,
    /// When the pointer was written, as written.
    pub at: Option<String>,
}

/// One session's pointers in one area.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PointerListing {
    /// The pointers whose name and body passed the checks, by name.
    pub pointers: Vec<Pointer>,
    /// False when the listing was cut at the cap.
    pub complete: bool,
    /// Entries refused: a name outside the session-name grammar, an entry
    /// that isn't a regular file, or a body that won't read or parse.
    pub refused: u32,
}

/// A link body, as a reader uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRecord {
    pub v: u32,
    /// The session the link names.
    pub peer: String,
    pub peer_session_id: Option<String>,
    pub at: Option<String>,
}

/// The fields of the host's finished record for a removed session that
/// this read uses. Every other field, its `result` included, is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedRecord {
    pub name: String,
    /// The removed session's id, when its record kept one.
    pub session_id: Option<String>,
    /// The state it was in when it was removed.
    pub state: String,
    pub finished_at: String,
}

/// A session's state log, parsed.
#[derive(Debug, Clone)]
pub struct SessionLog {
    pub header: StateFileHeader,
    pub events: Vec<Event>,
}

/// Why a read failed as a whole. A reason is a fixed category and a path
/// relative to the store, never bytes from a file or a parser's message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// No session, or no session of the expected kind, for a name or id
    /// asked for.
    #[error("unknown: {}", .0.join(", "))]
    UnknownName(Vec<String>),
    /// A name or id asked for doesn't fit its grammar.
    #[error("invalid name")]
    InvalidName,
    /// Something the read can't do without couldn't be read.
    #[error("{category}: {path}")]
    Unreadable { category: String, path: String },
}

impl ReadError {
    /// The exit code a command maps the error to: 4 unknown, 2 invalid,
    /// 3 unreadable.
    pub fn exit_code(&self) -> i32 {
        match self {
            ReadError::UnknownName(_) => 4,
            ReadError::InvalidName => 2,
            ReadError::Unreadable { .. } => 3,
        }
    }
}

/// What a chain read reads from a store. Every method reads and never
/// writes.
pub trait ChainSource {
    /// Which store this is.
    fn store(&self) -> StoreKind;
    /// Session `name`'s state log, or `None` when there is no session of
    /// that name. A log that is there but can't be read or parsed is an
    /// error.
    fn log(&self, name: &str) -> Result<Option<SessionLog>, ReadError>;
    /// Session `name`'s `kind` link to `peer`, or `None` when it has none.
    /// A body that can't be read or parsed is an error.
    fn link(&self, name: &str, kind: LinkKind, peer: &str)
        -> Result<Option<LinkRecord>, ReadError>;
    /// Session `name`'s pointers in `area`, at most `max` entries. A
    /// missing area lists nothing. An area that can't be listed is an
    /// error; an entry that fails a check is counted in `refused`.
    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
    ) -> Result<PointerListing, ReadError>;
    /// The part of session `name`'s compiled template the path rule reads,
    /// from the `template_path` its log records.
    fn template(&self, name: &str, path: &str) -> Result<PathTemplate, ReadError>;
    /// The host's finished record for session `name`, which koto writes
    /// when it removes a session itself, or `None` when there is none. A
    /// record that can't be read, or that names another session, is an
    /// error.
    fn finished(&self, name: &str) -> Result<Option<FinishedRecord>, ReadError>;
}

/// Options for [`session_workflows`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct WorkflowsOptions {
    pub limits: Limits,
}

/// Whether an anchor records its holds: `recorded` when its header carries
/// `holds_recorded: true`, which koto sets on an anchor it opens as new or
/// as a successor, else `predates_record`. A reopened anchor, and one a
/// previous release opened, may hold a workflow with no pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Holds {
    Recorded,
    PredatesRecord,
}

/// One anchor of the family, in family order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnchorEntry {
    pub name: String,
    pub holds: Holds,
}

/// How much of a workflow could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    /// Everything read.
    Ok,
    /// Something couldn't be read; `unreadable` names it.
    Partial,
    /// The workflow is gone from the store.
    Removed,
}

/// A part of a workflow that couldn't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Template,
    Log,
    Link,
}

/// One workflow the harness session held. Every field is always present,
/// null where it doesn't apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowEntry {
    pub name: String,
    pub session_id: Option<String>,
    /// The earliest anchor of the family that holds it.
    pub anchor: String,
    /// That anchor's pointer's `at`, as written, or the workflow's own
    /// header `created_at` when the pointer was written for an earlier
    /// session of the same name; null when it doesn't parse as a time.
    pub first_held_at: Option<String>,
    pub read: ReadState,
    pub unreadable: Vec<Part>,
    /// For a removed workflow, the state its finished record kept, when
    /// that record names the session the pointer held.
    pub current_state: Option<String>,
    pub terminal: Option<bool>,
    /// When a removed workflow finished, from the finished record koto
    /// keeps of it, when that record names the session the pointer held.
    pub finished_at: Option<String>,
    pub transitions: Option<Vec<Transition>>,
    pub position: Position,
}

/// What [`session_workflows`] answers, and `koto session workflows --json`
/// prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowsRead {
    /// [`WORKFLOWS_READ_VERSION`].
    pub v: u32,
    pub harness_session: String,
    pub store: StoreKind,
    /// No stop and no refused entry. It doesn't prove nothing is missing:
    /// a deleted pointer leaves no trace.
    pub complete: bool,
    pub stop: Option<Stop>,
    pub refused: u32,
    pub anchors: Vec<AnchorEntry>,
    /// The workflow the agent session is in now: of those read whole
    /// (`read: ok`) whose state isn't terminal, the one with the newest
    /// state change.
    pub current: Option<String>,
    /// By first hold, then by name.
    pub workflows: Vec<WorkflowEntry>,
}

/// Whether `id` is a harness session id an anchor can be opened for:
/// `^[A-Za-z0-9_-]{1,128}$`, not ending in `-closed` or in `-s<n>` with n
/// 2 or more (as a `u32`) and no leading zero. The same rule
/// `koto session anchor open` applies; this crate can't import koto's copy,
/// so a test in koto's `src/cli/session_chain.rs` checks the two agree.
pub fn valid_harness_session(id: &str) -> bool {
    let token = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    token && !id.ends_with(CLOSED_SUFFIX) && !has_successor_suffix(id)
}

fn has_successor_suffix(name: &str) -> bool {
    let Some((_, n)) = name.rsplit_once("-s") else {
        return false;
    };
    !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
        && !n.starts_with('0')
        && n.parse::<u32>().is_ok_and(|n| n >= 2)
}

fn is_anchor(header: &StateFileHeader) -> bool {
    SessionKind::of(header.kind.as_deref()) == SessionKind::Anchor
}

/// Whether an anchor's header says it records every workflow it holds.
fn holds_of(header: &StateFileHeader) -> Holds {
    if header.holds_recorded == Some(true) {
        Holds::Recorded
    } else {
        Holds::PredatesRecord
    }
}

/// The workflows harness session `harness` held, read through `src`.
///
/// Refuses a malformed id ([`ReadError::InvalidName`]) and an id with no
/// anchor ([`ReadError::UnknownName`], naming the id). An anchor of the
/// family whose log or holds listing can't be read fails the read
/// ([`ReadError::Unreadable`]); a workflow that can't be read fails only
/// its own entry.
pub fn session_workflows(
    src: &dyn ChainSource,
    harness: &str,
    opts: WorkflowsOptions,
) -> Result<WorkflowsRead, ReadError> {
    read_workflows(src, harness, &opts.limits, SystemTime::now())
}

fn read_workflows(
    src: &dyn ChainSource,
    harness: &str,
    limits: &Limits,
    now: SystemTime,
) -> Result<WorkflowsRead, ReadError> {
    if !valid_harness_session(harness) {
        return Err(ReadError::InvalidName);
    }
    let first = format!("{ANCHOR_PREFIX}{harness}");
    let first_holds = match src.log(&first)? {
        Some(log) if is_anchor(&log.header) => holds_of(&log.header),
        _ => return Err(ReadError::UnknownName(vec![harness.to_string()])),
    };

    // The family: the first anchor, then its successors by name until the
    // first name nothing holds.
    let mut family = vec![first.clone()];
    let mut holds = vec![first_holds];
    let mut stop = None;
    for n in 2u64.. {
        let name = format!("{first}-s{n}");
        let Some(log) = src.log(&name)? else {
            break;
        };
        if !is_anchor(&log.header) {
            stop = Some(Stop::BrokenHop);
            break;
        }
        if family.len() >= limits.hops {
            stop = Some(Stop::HopCap);
            break;
        }
        family.push(name);
        holds.push(holds_of(&log.header));
    }

    let anchors: Vec<AnchorEntry> = family
        .iter()
        .zip(holds)
        .map(|(name, holds)| AnchorEntry {
            name: name.clone(),
            holds,
        })
        .collect();

    // Each workflow's pointers, in family order, so the first is under the
    // earliest anchor that holds it.
    let mut refused = 0u32;
    let mut held: BTreeMap<String, Vec<(usize, Pointer)>> = BTreeMap::new();
    for (index, anchor) in family.iter().enumerate() {
        let listing = src.pointers(anchor, PointerArea::Holds, limits.pointers_per_holder)?;
        refused = refused.saturating_add(listing.refused);
        for pointer in listing.pointers {
            held.entry(pointer.holder.clone())
                .or_default()
                .push((index, pointer));
        }
        if !listing.complete {
            stop = Some(Stop::RequestBudget);
            break;
        }
    }
    if stop.is_none() && anchors.iter().any(|a| a.holds == Holds::PredatesRecord) {
        stop = Some(Stop::PointersPredateRecord);
    }

    let mut workflows: Vec<WorkflowEntry> = held
        .iter()
        .filter_map(|(name, pointers)| workflow_entry(src, &family, name, pointers))
        .collect();
    // Stable, so equal times keep name order.
    workflows.sort_by_key(|w| {
        let at = clamped(w.first_held_at.as_deref(), now);
        (at.is_none(), at)
    });

    let current = match stop {
        Some(Stop::HopCap | Stop::RequestBudget) => None,
        _ => pick_current(&workflows, now),
    };

    Ok(WorkflowsRead {
        v: WORKFLOWS_READ_VERSION,
        harness_session: harness.to_string(),
        store: src.store(),
        complete: stop.is_none() && refused == 0,
        stop,
        refused,
        anchors,
        current,
        workflows,
    })
}

/// A time as written, parsed and taken no later than `now`, so a forged
/// future time can't sort first or pin a workflow as current.
fn clamped(at: Option<&str>, now: SystemTime) -> Option<SystemTime> {
    at.and_then(parse_timestamp_to_systemtime)
        .map(|t| t.min(now))
}

/// The entry for workflow `name`, held through `pointers` (in family
/// order), or `None` when no pointer is borne out by the workflow's own
/// held-by link.
fn workflow_entry(
    src: &dyn ChainSource,
    family: &[String],
    name: &str,
    pointers: &[(usize, Pointer)],
) -> Option<WorkflowEntry> {
    let log = match src.log(name) {
        Ok(Some(log)) => Ok(log),
        Ok(None) => {
            return pointers.first().map(|(i, p)| {
                // A record that can't be read says nothing: the entry is
                // left as the pointer alone has it.
                let record = src.finished(name).ok().flatten();
                removed(name, &family[*i], p, record.as_ref())
            });
        }
        Err(e) => Err(e),
    };

    // The earliest anchor whose pointer the workflow's held-by link bears
    // out. A pointer with no matching link is stale or planted and is
    // dropped; a link that can't be read keeps the pointer and says so.
    let mut link_unreadable = false;
    let mut verified = None;
    for (index, pointer) in pointers {
        let anchor = &family[*index];
        match src.link(name, LinkKind::HeldBy, anchor) {
            Ok(Some(link)) if link.peer == *anchor => {}
            Ok(_) => continue,
            Err(_) => link_unreadable = true,
        }
        verified = Some((anchor, pointer));
        break;
    }
    let (anchor, pointer) = verified?;

    let mut unreadable = Vec::new();
    if link_unreadable {
        unreadable.push(Part::Link);
    }
    let mut entry = WorkflowEntry {
        name: name.to_string(),
        session_id: None,
        anchor: anchor.clone(),
        first_held_at: parsed(pointer.at.as_deref()),
        read: ReadState::Ok,
        unreadable: Vec::new(),
        current_state: None,
        terminal: None,
        finished_at: None,
        transitions: None,
        position: Position::UNKNOWN,
    };
    match log {
        Err(_) => unreadable.push(Part::Log),
        Ok(log) => {
            let moves = workflow_view::transitions(&log.events);
            let current = workflow_view::current_state(&moves).map(str::to_string);
            let template =
                template_path(&log.events).and_then(|path| src.template(name, path).ok());
            if template.is_none() {
                unreadable.push(Part::Template);
            }
            entry.terminal = match (&template, &current) {
                (Some(t), Some(state)) => Some(t.states.get(state).is_some_and(|s| s.terminal)),
                _ => None,
            };
            entry.position = workflow_view::position(template.as_ref(), &moves);
            // A pointer written for an earlier session of this name: the
            // workflow was removed and created again since, so its first
            // hold is its own creation, after everything held before it.
            if pointer.holder_session_id != log.header.session_id {
                entry.first_held_at = parsed(Some(log.header.created_at.as_str()));
            }
            entry.session_id = Some(log.header.session_id).filter(|id| !id.is_empty());
            entry.current_state = current;
            entry.transitions = Some(moves);
        }
    }
    unreadable.sort();
    if !unreadable.is_empty() {
        entry.read = ReadState::Partial;
    }
    entry.unreadable = unreadable;
    Some(entry)
}

/// The entry for a workflow whose state file is gone: listed by its
/// pointer, never current. Its held-by link lived in its own directory and
/// went with it, so only the host's finished record is left to say how it
/// ended. That record counts only when it names the session the pointer
/// held; a record for another session of the same name, or none, leaves
/// the state, `terminal` and `finished_at` null.
fn removed(
    name: &str,
    anchor: &str,
    pointer: &Pointer,
    record: Option<&FinishedRecord>,
) -> WorkflowEntry {
    let record = record.filter(|r| {
        !pointer.holder_session_id.is_empty()
            && r.session_id.as_deref() == Some(pointer.holder_session_id.as_str())
    });
    WorkflowEntry {
        name: name.to_string(),
        session_id: Some(pointer.holder_session_id.clone()).filter(|id| !id.is_empty()),
        anchor: anchor.to_string(),
        first_held_at: parsed(pointer.at.as_deref()),
        read: ReadState::Removed,
        unreadable: Vec::new(),
        current_state: record.map(|r| r.state.clone()),
        terminal: record.map(|_| true),
        finished_at: record.map(|r| r.finished_at.clone()),
        transitions: None,
        position: Position::UNKNOWN,
    }
}

/// `at` when it parses as a time, else `None`.
fn parsed(at: Option<&str>) -> Option<String> {
    at.filter(|at| parse_timestamp_to_systemtime(at).is_some())
        .map(str::to_string)
}

/// The template path the log's `workflow_initialized` event records.
fn template_path(events: &[Event]) -> Option<&str> {
    events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path.as_str()),
        _ => None,
    })
}

/// Of the workflows read whole (`read: ok`) whose state isn't terminal, the
/// one whose latest state change is newest; a tie goes to the later one in
/// order. A workflow with any part unreadable, its held-by link included,
/// is never current: the read can't vouch for where it stands.
fn pick_current(workflows: &[WorkflowEntry], now: SystemTime) -> Option<String> {
    let mut best: Option<(Option<SystemTime>, &str)> = None;
    for w in workflows {
        let eligible = w.read == ReadState::Ok && w.terminal == Some(false);
        if !eligible {
            continue;
        }
        let latest = w
            .transitions
            .as_ref()
            .and_then(|t| t.last())
            .and_then(|t| clamped(Some(t.at.as_str()), now));
        if best.is_none_or(|(b, _)| latest >= b) {
            best = Some((latest, w.name.as_str()));
        }
    }
    best.map(|(_, name)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::types::PathState;
    use std::cell::RefCell;
    use std::collections::{BTreeSet, HashMap};

    /// An in-memory store: sessions by name, links, holds listings and
    /// templates. Records every name whose log it is asked for.
    #[derive(Default)]
    struct Mem {
        logs: HashMap<String, Result<SessionLog, ReadError>>,
        links: HashMap<(String, String), Result<LinkRecord, ReadError>>,
        holds: HashMap<String, PointerListing>,
        templates: HashMap<String, PathTemplate>,
        finished: HashMap<String, Result<FinishedRecord, ReadError>>,
        /// Anchors whose holds listing fails.
        failing_holds: HashMap<String, ReadError>,
        asked: RefCell<Vec<String>>,
    }

    impl ChainSource for Mem {
        fn store(&self) -> StoreKind {
            StoreKind::Local
        }
        fn log(&self, name: &str) -> Result<Option<SessionLog>, ReadError> {
            self.asked.borrow_mut().push(name.to_string());
            match self.logs.get(name) {
                None => Ok(None),
                Some(Ok(log)) => Ok(Some(log.clone())),
                Some(Err(e)) => Err(e.clone()),
            }
        }
        fn link(
            &self,
            name: &str,
            kind: LinkKind,
            peer: &str,
        ) -> Result<Option<LinkRecord>, ReadError> {
            assert_eq!(kind, LinkKind::HeldBy);
            match self.links.get(&(name.to_string(), peer.to_string())) {
                None => Ok(None),
                Some(Ok(link)) => Ok(Some(link.clone())),
                Some(Err(e)) => Err(e.clone()),
            }
        }
        fn pointers(
            &self,
            name: &str,
            area: PointerArea,
            max: usize,
        ) -> Result<PointerListing, ReadError> {
            assert_eq!(area, PointerArea::Holds);
            if let Some(e) = self.failing_holds.get(name) {
                return Err(e.clone());
            }
            let mut listing = self.holds.get(name).cloned().unwrap_or(PointerListing {
                complete: true,
                ..Default::default()
            });
            if listing.pointers.len() > max {
                listing.pointers.truncate(max);
                listing.complete = false;
            }
            Ok(listing)
        }
        fn template(&self, _name: &str, path: &str) -> Result<PathTemplate, ReadError> {
            self.templates
                .get(path)
                .cloned()
                .ok_or(ReadError::Unreadable {
                    category: "not found".into(),
                    path: path.into(),
                })
        }
        fn finished(&self, name: &str) -> Result<Option<FinishedRecord>, ReadError> {
            match self.finished.get(name) {
                None => Ok(None),
                Some(Ok(record)) => Ok(Some(record.clone())),
                Some(Err(e)) => Err(e.clone()),
            }
        }
    }

    fn header(kind: Option<&str>, session_id: &str) -> StateFileHeader {
        let mut value = serde_json::json!({
            "schema_version": 1,
            "workflow": "w",
            "template_hash": "h",
            "created_at": "2026-12-01T10:00:00Z",
            "session_id": session_id,
        });
        if let Some(kind) = kind {
            value["kind"] = kind.into();
        }
        serde_json::from_value(value).unwrap()
    }

    fn event(seq: u64, at: &str, kind: &str, payload: serde_json::Value) -> Event {
        serde_json::from_value(serde_json::json!({
            "seq": seq, "timestamp": at, "type": kind, "payload": payload,
        }))
        .unwrap()
    }

    /// A workflow log on template `t.json` that entered `states` in order,
    /// the i-th at minute `minute + i`.
    fn workflow_log(session_id: &str, minute: u32, states: &[&str]) -> SessionLog {
        let mut events = vec![event(
            1,
            "2026-12-01T10:00:00Z",
            "workflow_initialized",
            serde_json::json!({"template_path": "t.json"}),
        )];
        let mut from: Option<&str> = None;
        for (i, to) in states.iter().enumerate() {
            events.push(event(
                i as u64 + 2,
                &format!("2026-12-01T10:{:02}:00Z", minute + i as u32),
                "transitioned",
                serde_json::json!({"from": from, "to": to, "condition_type": "auto"}),
            ));
            from = Some(*to);
        }
        SessionLog {
            header: header(None, session_id),
            events,
        }
    }

    /// An anchor a previous release opened: no `holds_recorded` mark.
    fn anchor_log() -> SessionLog {
        SessionLog {
            header: header(Some("anchor"), "anchor-id"),
            events: Vec::new(),
        }
    }

    /// An anchor this release opened as new or as a successor.
    fn marked_anchor_log() -> SessionLog {
        let mut log = anchor_log();
        log.header.holds_recorded = Some(true);
        log
    }

    fn finished_record(name: &str, session_id: &str, state: &str) -> FinishedRecord {
        FinishedRecord {
            name: name.into(),
            session_id: Some(session_id.into()),
            state: state.into(),
            finished_at: "2026-12-01T10:30:00.002Z".into(),
        }
    }

    fn chain_template() -> PathTemplate {
        let state = |terminal: bool, target: Option<&str>| PathState {
            terminal,
            failure: false,
            targets: target.into_iter().map(String::from).collect(),
        };
        PathTemplate {
            initial_state: "a".into(),
            states: BTreeMap::from([
                ("a".to_string(), state(false, Some("b"))),
                ("b".to_string(), state(false, Some("c"))),
                ("c".to_string(), state(true, None)),
            ]),
        }
    }

    fn pointer(holder: &str, at: &str) -> Pointer {
        Pointer {
            holder: holder.into(),
            holder_session_id: format!("{holder}-id"),
            at: Some(at.into()),
        }
    }

    fn held_by(anchor: &str) -> Result<LinkRecord, ReadError> {
        Ok(LinkRecord {
            v: 1,
            peer: anchor.into(),
            peer_session_id: None,
            at: None,
        })
    }

    /// A store with anchor `anchor-h` holding the given workflows, each
    /// with its log, a held-by link and a pointer.
    fn store(workflows: &[(&str, &str, u32, &[&str])]) -> Mem {
        let mut mem = Mem::default();
        mem.logs.insert("anchor-h".into(), Ok(anchor_log()));
        mem.templates.insert("t.json".into(), chain_template());
        let mut listing = PointerListing {
            complete: true,
            ..Default::default()
        };
        for (name, at, minute, states) in workflows {
            mem.logs.insert(
                name.to_string(),
                Ok(workflow_log(&format!("{name}-id"), *minute, states)),
            );
            mem.links
                .insert((name.to_string(), "anchor-h".into()), held_by("anchor-h"));
            listing.pointers.push(pointer(name, at));
        }
        mem.holds.insert("anchor-h".into(), listing);
        mem
    }

    fn read(mem: &Mem) -> Result<WorkflowsRead, ReadError> {
        read_workflows(mem, "h", &Limits::default(), now())
    }

    fn now() -> SystemTime {
        parse_timestamp_to_systemtime("2026-12-01T12:00:00Z").unwrap()
    }

    #[test]
    fn a_malformed_id_is_refused_before_anything_is_read() {
        let mem = Mem::default();
        let long = "a".repeat(129);
        for id in ["", "bad/id", "x-closed", "x-s2", "x-s10", long.as_str()] {
            assert_eq!(
                read_workflows(&mem, id, &Limits::default(), now()),
                Err(ReadError::InvalidName),
                "{id}"
            );
        }
        assert!(mem.asked.borrow().is_empty());
        for id in ["x-s1", "x-s01", "x-s", "_a", "-a", "a-closedx"] {
            assert!(valid_harness_session(id), "{id}");
        }
    }

    #[test]
    fn an_id_with_no_anchor_is_unknown() {
        let mem = Mem::default();
        assert_eq!(read(&mem), Err(ReadError::UnknownName(vec!["h".into()])));
        assert_eq!(read(&mem).unwrap_err().exit_code(), 4);
    }

    #[test]
    fn a_name_held_by_a_workflow_is_not_an_anchor() {
        let mut mem = Mem::default();
        mem.logs
            .insert("anchor-h".into(), Ok(workflow_log("x", 0, &["a"])));
        assert_eq!(read(&mem), Err(ReadError::UnknownName(vec!["h".into()])));
    }

    #[test]
    fn an_unreadable_anchor_log_fails_the_read() {
        let mut mem = Mem::default();
        let broken = ReadError::Unreadable {
            category: "malformed".into(),
            path: "anchor-h".into(),
        };
        mem.logs.insert("anchor-h".into(), Err(broken.clone()));
        assert_eq!(read(&mem), Err(broken));
    }

    #[test]
    fn an_anchor_that_held_nothing_reads_an_empty_list() {
        let got = read(&store(&[])).unwrap();
        assert_eq!(got.v, 1);
        assert_eq!(got.harness_session, "h");
        assert!(got.workflows.is_empty());
        assert_eq!(got.current, None);
        assert_eq!(got.anchors.len(), 1);
        assert_eq!(got.anchors[0].name, "anchor-h");
    }

    #[test]
    fn one_held_workflow_reads_its_state_and_position() {
        let got = read(&store(&[(
            "w1",
            "2026-12-01T10:21:10.540Z",
            1,
            &["a", "b"],
        )]))
        .unwrap();
        assert_eq!(got.workflows.len(), 1);
        let w = &got.workflows[0];
        assert_eq!(w.name, "w1");
        assert_eq!(w.session_id.as_deref(), Some("w1-id"));
        assert_eq!(w.anchor, "anchor-h");
        assert_eq!(w.first_held_at.as_deref(), Some("2026-12-01T10:21:10.540Z"));
        assert_eq!(w.read, ReadState::Ok);
        assert!(w.unreadable.is_empty());
        assert_eq!(w.current_state.as_deref(), Some("b"));
        assert_eq!(w.terminal, Some(false));
        assert_eq!(w.transitions.as_ref().map(Vec::len), Some(2));
        assert_eq!(
            w.position,
            Position {
                state: PositionState::WithTotal,
                n: Some(2),
                m: Some(3)
            }
        );
        assert_eq!(got.current.as_deref(), Some("w1"));
    }

    #[test]
    fn a_terminal_workflow_is_never_current() {
        let got = read(&store(&[(
            "w1",
            "2026-12-01T10:00:00Z",
            1,
            &["a", "b", "c"],
        )]))
        .unwrap();
        assert_eq!(got.workflows[0].terminal, Some(true));
        assert_eq!(got.current, None);
    }

    #[test]
    fn a_pointer_the_workflow_does_not_bear_out_is_dropped() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.links.clear();
        assert!(read(&mem).unwrap().workflows.is_empty());
        // A link naming another anchor bears nothing out either.
        mem.links
            .insert(("w1".into(), "anchor-h".into()), held_by("anchor-other"));
        assert!(read(&mem).unwrap().workflows.is_empty());
    }

    #[test]
    fn an_unreadable_link_keeps_the_workflow_and_names_the_part() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.links.insert(
            ("w1".into(), "anchor-h".into()),
            Err(ReadError::Unreadable {
                category: "malformed".into(),
                path: "w1".into(),
            }),
        );
        let got = read(&mem).unwrap();
        assert_eq!(got.workflows[0].read, ReadState::Partial);
        assert_eq!(got.workflows[0].unreadable, vec![Part::Link]);
        // Its state still reads, but nothing vouches that the anchor held
        // it, so it is never current.
        assert_eq!(got.workflows[0].current_state.as_deref(), Some("a"));
        assert_eq!(got.current, None);
    }

    #[test]
    fn an_unreadable_log_names_the_part_and_is_never_current() {
        let mut mem = store(&[
            ("w1", "2026-12-01T10:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:01:00Z", 50, &["a"]),
        ]);
        mem.logs.insert(
            "w2".into(),
            Err(ReadError::Unreadable {
                category: "malformed".into(),
                path: "w2".into(),
            }),
        );
        let got = read(&mem).unwrap();
        let w2 = &got.workflows[1];
        assert_eq!(w2.read, ReadState::Partial);
        assert_eq!(w2.unreadable, vec![Part::Log]);
        assert_eq!(w2.transitions, None);
        assert_eq!(got.current.as_deref(), Some("w1"));
    }

    #[test]
    fn an_unreadable_template_leaves_the_log_and_an_unknown_position() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.templates.clear();
        let got = read(&mem).unwrap();
        let w = &got.workflows[0];
        assert_eq!(w.unreadable, vec![Part::Template]);
        assert_eq!(w.current_state.as_deref(), Some("a"));
        assert_eq!(w.terminal, None);
        assert_eq!(w.position, Position::UNKNOWN);
        assert_eq!(got.current, None);
    }

    #[test]
    fn a_gone_workflow_reads_removed_from_its_pointer() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.remove("w1");
        let got = read(&mem).unwrap();
        let w = &got.workflows[0];
        assert_eq!(w.read, ReadState::Removed);
        assert_eq!(w.session_id.as_deref(), Some("w1-id"));
        assert_eq!(w.transitions, None);
        assert_eq!(w.position, Position::UNKNOWN);
        assert_eq!(w.current_state, None);
        assert_eq!(w.terminal, None);
        assert_eq!(w.finished_at, None);
        assert_eq!(got.current, None);
    }

    #[test]
    fn a_gone_workflow_takes_its_finished_record_when_the_ids_match() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.remove("w1");
        mem.finished
            .insert("w1".into(), Ok(finished_record("w1", "w1-id", "c")));
        let got = read(&mem).unwrap();
        let w = &got.workflows[0];
        assert_eq!(w.read, ReadState::Removed);
        assert_eq!(w.current_state.as_deref(), Some("c"));
        assert_eq!(w.terminal, Some(true));
        assert_eq!(w.finished_at.as_deref(), Some("2026-12-01T10:30:00.002Z"));
        assert_eq!(got.current, None);
    }

    #[test]
    fn a_finished_record_for_another_session_or_unreadable_says_nothing() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.remove("w1");
        let unreadable = ReadError::Unreadable {
            category: "malformed".into(),
            path: ".finished/w1.json".into(),
        };
        let mut no_id = finished_record("w1", "w1-id", "c");
        no_id.session_id = None;
        for record in [
            Ok(finished_record("w1", "other-id", "c")),
            Ok(no_id),
            Err(unreadable),
        ] {
            mem.finished.insert("w1".into(), record);
            let got = read(&mem).unwrap();
            let w = &got.workflows[0];
            assert_eq!(w.read, ReadState::Removed);
            assert_eq!(w.current_state, None);
            assert_eq!(w.terminal, None);
            assert_eq!(w.finished_at, None);
        }
    }

    #[test]
    fn a_workflow_created_again_under_its_name_is_held_from_its_creation() {
        // w1's pointer was written for an earlier session named w1; the
        // one there now was created at 11:00, after w2 was first held.
        let mut mem = store(&[
            ("w1", "2026-12-01T09:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:30:00Z", 2, &["a"]),
        ]);
        let mut again = workflow_log("w1-new-id", 1, &["a"]);
        again.header.created_at = "2026-12-01T11:00:00Z".into();
        mem.logs.insert("w1".into(), Ok(again));
        let got = read(&mem).unwrap();
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["w2", "w1"]);
        assert_eq!(
            got.workflows[1].first_held_at.as_deref(),
            Some("2026-12-01T11:00:00Z")
        );
        assert_eq!(got.workflows[1].session_id.as_deref(), Some("w1-new-id"));
    }

    #[test]
    fn workflows_sort_by_first_hold_then_name_and_the_newest_move_is_current() {
        let got = read(&store(&[
            ("zeta", "2026-12-01T10:00:00Z", 30, &["a"]),
            ("beta", "2026-12-01T10:05:00Z", 10, &["a"]),
            ("alpha", "2026-12-01T10:05:00Z", 20, &["a"]),
            ("late", "not a time", 5, &["a"]),
        ]))
        .unwrap();
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["zeta", "alpha", "beta", "late"]);
        assert_eq!(got.workflows[3].first_held_at, None);
        assert_eq!(got.current.as_deref(), Some("zeta"));
    }

    #[test]
    fn first_holds_equal_to_the_millisecond_keep_name_order() {
        let got = read(&store(&[
            ("zeta", "2026-12-01T10:05:00.124Z", 1, &["a"]),
            ("beta", "2026-12-01T10:05:00.123Z", 2, &["a"]),
            ("alpha", "2026-12-01T10:05:00.123Z", 3, &["a"]),
            ("omega", "2026-12-01T10:05:00.122Z", 4, &["a"]),
        ]))
        .unwrap();
        // One millisecond apart sorts by time; the same millisecond keeps
        // name order.
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["omega", "alpha", "beta", "zeta"]);
    }

    #[test]
    fn a_future_time_is_taken_as_the_read_clock() {
        let got = read(&store(&[
            ("future", "2099-01-01T00:00:00Z", 1, &["a"]),
            ("now", "2026-12-01T11:00:00Z", 2, &["a"]),
        ]))
        .unwrap();
        // Clamped to noon, the future hold sorts after 11:00.
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["now", "future"]);
    }

    #[test]
    fn successors_are_read_and_a_workflow_is_listed_under_its_earliest_anchor() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.insert("anchor-h-s2".into(), Ok(anchor_log()));
        mem.links
            .insert(("w1".into(), "anchor-h-s2".into()), held_by("anchor-h-s2"));
        let mut listing = PointerListing {
            complete: true,
            ..Default::default()
        };
        listing.pointers.push(pointer("w1", "2026-12-01T11:00:00Z"));
        mem.holds.insert("anchor-h-s2".into(), listing);
        let got = read(&mem).unwrap();
        let anchors: Vec<_> = got.anchors.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(anchors, ["anchor-h", "anchor-h-s2"]);
        assert_eq!(got.workflows.len(), 1);
        assert_eq!(got.workflows[0].anchor, "anchor-h");
        assert_eq!(
            got.workflows[0].first_held_at.as_deref(),
            Some("2026-12-01T10:00:00Z")
        );
        assert!(mem.asked.borrow().contains(&"anchor-h-s3".to_string()));
    }

    #[test]
    fn a_successor_name_held_by_a_workflow_is_a_broken_hop() {
        let mut mem = store(&[]);
        mem.logs
            .insert("anchor-h-s2".into(), Ok(workflow_log("x", 0, &["a"])));
        let got = read(&mem).unwrap();
        assert_eq!(got.stop, Some(Stop::BrokenHop));
        assert!(!got.complete);
        assert_eq!(got.anchors.len(), 1);
    }

    #[test]
    fn a_family_past_the_hop_cap_stops_and_names_no_current() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.insert("anchor-h-s2".into(), Ok(anchor_log()));
        let limits = Limits {
            hops: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &limits, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::HopCap));
        assert_eq!(got.anchors.len(), 1);
        assert_eq!(got.current, None);
    }

    #[test]
    fn a_cut_holds_listing_stops_with_request_budget() {
        let mem = store(&[
            ("w1", "2026-12-01T10:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:01:00Z", 2, &["a"]),
        ]);
        let limits = Limits {
            pointers_per_holder: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &limits, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::RequestBudget));
        assert_eq!(got.workflows.len(), 1);
        assert_eq!(got.current, None);
    }

    #[test]
    fn refused_entries_make_the_read_incomplete() {
        let mut mem = store(&[]);
        mem.holds.get_mut("anchor-h").unwrap().refused = 2;
        let got = read(&mem).unwrap();
        assert_eq!(got.refused, 2);
        assert!(!got.complete);
    }

    #[test]
    fn an_unmarked_anchor_predates_the_record() {
        let got = read(&store(&[])).unwrap();
        assert_eq!(got.anchors[0].holds, Holds::PredatesRecord);
        assert_eq!(got.stop, Some(Stop::PointersPredateRecord));
        assert!(!got.complete);
    }

    #[test]
    fn a_family_of_marked_anchors_is_complete() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.insert("anchor-h".into(), Ok(marked_anchor_log()));
        mem.logs
            .insert("anchor-h-s2".into(), Ok(marked_anchor_log()));
        let got = read(&mem).unwrap();
        let holds: Vec<_> = got.anchors.iter().map(|a| a.holds).collect();
        assert_eq!(holds, [Holds::Recorded, Holds::Recorded]);
        assert_eq!(got.stop, None);
        assert!(got.complete);
        assert_eq!(got.current.as_deref(), Some("w1"));
    }

    #[test]
    fn one_unmarked_anchor_in_the_family_stops_the_read() {
        let mut mem = store(&[]);
        mem.logs.insert("anchor-h".into(), Ok(marked_anchor_log()));
        mem.logs.insert("anchor-h-s2".into(), Ok(anchor_log()));
        let got = read(&mem).unwrap();
        let holds: Vec<_> = got.anchors.iter().map(|a| a.holds).collect();
        assert_eq!(holds, [Holds::Recorded, Holds::PredatesRecord]);
        assert_eq!(got.stop, Some(Stop::PointersPredateRecord));
        assert!(!got.complete);
    }

    #[test]
    fn a_limit_stop_comes_before_the_predates_stop() {
        let mut mem = store(&[
            ("w1", "2026-12-01T10:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:01:00Z", 2, &["a"]),
        ]);
        mem.logs.insert("anchor-h-s2".into(), Ok(anchor_log()));
        let budget = Limits {
            pointers_per_holder: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &budget, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::RequestBudget));
        let hops = Limits {
            hops: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &hops, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::HopCap));
    }

    #[test]
    fn a_source_that_fails_a_holds_listing_fails_the_read_with_exit_3() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        let fault = ReadError::Unreadable {
            category: "unreadable".into(),
            path: "anchor-h/ctx/koto/holds".into(),
        };
        mem.failing_holds.insert("anchor-h".into(), fault.clone());
        let got = read(&mem);
        assert_eq!(got, Err(fault));
        assert_eq!(got.unwrap_err().exit_code(), 3);
    }

    #[test]
    fn the_json_carries_every_key_with_nulls() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.remove("w1");
        let value = serde_json::to_value(read(&mem).unwrap()).unwrap();
        let keys = |v: &serde_json::Value| -> BTreeSet<String> {
            v.as_object().unwrap().keys().cloned().collect()
        };
        assert_eq!(
            keys(&value),
            BTreeSet::from(
                [
                    "v",
                    "harness_session",
                    "store",
                    "complete",
                    "stop",
                    "refused",
                    "anchors",
                    "current",
                    "workflows"
                ]
                .map(String::from)
            )
        );
        let w = &value["workflows"][0];
        assert_eq!(
            keys(w),
            BTreeSet::from(
                [
                    "name",
                    "session_id",
                    "anchor",
                    "first_held_at",
                    "read",
                    "unreadable",
                    "current_state",
                    "terminal",
                    "finished_at",
                    "transitions",
                    "position"
                ]
                .map(String::from)
            )
        );
        assert_eq!(value["store"], "local");
        assert_eq!(value["stop"], "pointers_predate_record");
        assert_eq!(value["anchors"][0]["holds"], "predates_record");
        assert_eq!(w["read"], "removed");
        assert_eq!(w["transitions"], serde_json::Value::Null);
        assert_eq!(w["position"]["state"], "unknown");
    }
}
