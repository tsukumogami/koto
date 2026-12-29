//! Reads that follow records between sessions instead of scanning the
//! store: from a harness session's anchors to the workflows they held.
//!
//! [`session_workflows`] answers "which workflows did this agent session
//! run, and where is each one", for `koto session workflows` and for any
//! program that links this crate, through one [`ChainSource`]. A source
//! reads one store: [`crate::source::LocalDirSource`] reads a sessions
//! directory, koto's own or the cloud backend's local mirror of it, and
//! koto's `BucketChainSource` reads the cloud bucket. Both parse links and
//! pointers through [`LinkRecord::parse`] and [`Pointer::parse`], so the
//! same objects read the same from either.
//!
//! The read starts from the anchor `anchor-<ID>`, follows its successors
//! `-s2`, `-s3` and on by name, lists each anchor's holds pointers
//! (`ctx/koto/holds/<W>`), and keeps a pointer only when the workflow's own
//! held-by link names the same anchor. Each workflow's entry comes from its
//! log and template ([`workflow_view`]), or, once it is gone, from the
//! host's finished record of it. Nothing is written, locked or recorded.
//!
//! Every object the read opens is counted against one [`Budget`], built
//! from [`Limits::requests`] and [`Limits::bytes`]. Workflows are read in
//! the order of their earliest pointer; the first one whose reads the
//! budget can't take is dropped with every one after it, so each entry a
//! limited read lists is the entry an unlimited read lists for it.

pub mod local;
pub mod reports;
pub mod succession;
pub mod workflow_view;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::engine::types::{
    parse_timestamp_to_systemtime, Event, EventPayload, SessionKind, StateFileHeader,
};
use crate::template::types::PathTemplate;

pub use reports::{reports, HolderState, Report, Reports, ReportsOptions};
pub use succession::{holder_chain, Chain, ChainOptions, Join, Member, Stretch};
pub use workflow_view::{MoveKind, Position, PositionState, Transition};

/// The version of [`WorkflowsRead`]'s JSON. A new field leaves it at 1.
pub const WORKFLOWS_READ_VERSION: u32 = 1;

/// The one 1024-hop cap every chain walk keeps: the most anchors one
/// family walk reads, the most hops one succession walk takes, backward
/// and forward together, and the most hops koto's supersede walk follows
/// to a chain's newest member. koto imports it from here, so there is no
/// second copy to drift.
pub const MAX_CHAIN_HOPS: usize = 1024;

/// Where a session keeps its links to other sessions, under its `ctx/`:
/// `koto/links/<kind>/<peer>`.
pub const LINKS_AREA: &str = "koto/links";

/// Where a predecessor keeps its successors' pointers, under its `ctx/`:
/// `koto/continued-by/<Sp>/<S>`, `<Sp>` the successor's 16-hex workspace
/// prefix and `<S>` its name.
pub const CONTINUED_BY_AREA: &str = "koto/continued-by";

/// Where a dispatching session keeps its reports' pointers, under its
/// `ctx/`: `koto/dispatched/<C>` locally.
pub const DISPATCHED_AREA: &str = "koto/dispatched";

/// The local store's successor stamp, directly under the sessions
/// directory: written by the first successor pointer koto records there,
/// with body `{"v":1,"at":"<RFC 3339>"}`.
pub const CONTINUED_BY_SINCE: &str = ".continued-by-since";

/// The most entries one anchor's holds listing reads.
pub const MAX_POINTERS_PER_HOLDER: usize = 1000;

/// How many entries of a holds listing one object covers. A listing is one
/// object for each page of this many entries, the way a paged listing is
/// one request per page, so a directory of any size costs the budget in
/// proportion to what it holds.
pub const LISTING_PAGE: usize = 1000;

/// The cap on one link or pointer body, the cap every link reader keeps.
pub const MAX_OBJECT_BYTES: u64 = 4 * 1024;

/// The most objects one read opens.
pub const MAX_REQUESTS: usize = 4096;

/// The most bytes one read takes, all objects together.
pub const MAX_READ_BYTES: u64 = 1 << 30;

/// The most objects one succession or reports read opens by default:
/// eight for each of [`MAX_CHAIN_HOPS`] hops, what the costliest hop (a
/// forward hop from a successor pointer) reads in a store koto wrote, and
/// sixteen for the ends. A chain of any length stops at the hop cap before
/// this budget runs out.
pub const MAX_CHAIN_REQUESTS: usize = 8 * MAX_CHAIN_HOPS + 16;

/// An anchor's name is this prefix and the harness session id.
pub const ANCHOR_PREFIX: &str = "anchor-";

/// The ending of an anchor's close session.
const CLOSED_SUFFIX: &str = "-closed";

/// Which store a read came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
pub enum PointerArea {
    /// `koto/holds/<W>` under an anchor: one per workflow it held.
    Holds,
    /// `koto/continued-by/<Sp>/<S>` under a predecessor: one per successor
    /// that recorded itself there.
    ContinuedBy,
    /// `koto/dispatched/<C>` under a dispatching session: one per session
    /// dispatched from it.
    Dispatched,
}

impl PointerArea {
    /// The area's context key prefix, without a trailing slash.
    pub const fn key(self) -> &'static str {
        match self {
            PointerArea::Holds => "koto/holds",
            PointerArea::ContinuedBy => CONTINUED_BY_AREA,
            PointerArea::Dispatched => DISPATCHED_AREA,
        }
    }
}

/// Why a read stopped short of everything it would otherwise have read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Stop {
    /// The family had more anchors than [`Limits::hops`].
    HopCap,
    /// The read's [`Budget`] ran out ([`Limits::requests`] or
    /// [`Limits::bytes`]), or an anchor's holds listing had more entries
    /// than [`Limits::pointers_per_holder`].
    RequestBudget,
    /// A successor's name is held by a session that isn't an anchor.
    BrokenHop,
    /// An anchor of the family was created before koto recorded holds, so
    /// a workflow it held may have no pointer.
    PointersPredateRecord,
    /// The log of an anchor of the family, or of a workflow it lists, ends
    /// in a line that isn't a whole event: what the line recorded is in no
    /// entry. Only [`session_workflows`] says so.
    TruncatedTail,
}

impl Stop {
    /// The stop's name, as the JSON spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Stop::HopCap => "hop_cap",
            Stop::RequestBudget => "request_budget",
            Stop::BrokenHop => "broken_hop",
            Stop::PointersPredateRecord => "pointers_predate_record",
            Stop::TruncatedTail => "truncated_tail",
        }
    }
}

/// How much one read may read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// The most anchors in one family.
    pub hops: usize,
    /// The most entries one anchor's holds listing reads.
    pub pointers_per_holder: usize,
    /// The most objects one read opens: anchor and workflow logs, holds
    /// listing pages ([`LISTING_PAGE`] entries each), pointer bodies,
    /// links, templates and finished records.
    pub requests: usize,
    /// The most bytes one read takes, all objects together.
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            hops: MAX_CHAIN_HOPS,
            pointers_per_holder: MAX_POINTERS_PER_HOLDER,
            requests: MAX_REQUESTS,
            bytes: MAX_READ_BYTES,
        }
    }
}

/// What is left of one read's [`Limits::requests`] and [`Limits::bytes`].
///
/// A [`ChainSource`] counts every object it opens here: [`open`](Self::open)
/// before opening it, then [`read`](Self::read) with the object's size
/// before taking its body. A source returns an error for an object the
/// budget refused ([`ReadError::over_budget`] says so); the read sees the
/// budget is [`spent`](Self::spent) and stops with
/// [`Stop::RequestBudget`], whatever the error says. Once spent, a budget
/// refuses everything. Each request a source makes is one `open`: a source
/// that learns an object's size from one request and takes its body with
/// another opens twice. A budget belongs to one read on one thread.
#[derive(Debug)]
pub struct Budget {
    requests: usize,
    bytes: u64,
    requests_used: Cell<usize>,
    bytes_used: Cell<u64>,
    spent: Cell<bool>,
}

impl Budget {
    /// A budget of `limits.requests` objects and `limits.bytes` bytes.
    pub fn new(limits: &Limits) -> Self {
        Budget {
            requests: limits.requests,
            bytes: limits.bytes,
            requests_used: Cell::new(0),
            bytes_used: Cell::new(0),
            spent: Cell::new(false),
        }
    }

    /// Counts one object about to be opened, found or not, and answers how
    /// many bytes its body may hold. `None`, and the budget is spent, when
    /// no request is left.
    pub fn open(&self) -> Option<u64> {
        if self.spent.get() || self.requests_used.get() >= self.requests {
            self.spent.set(true);
            return None;
        }
        self.requests_used.set(self.requests_used.get() + 1);
        Some(self.bytes - self.bytes_used.get())
    }

    /// Counts `size` bytes for the object just opened, before its body is
    /// taken. False, nothing counted and the budget spent, when `size` is
    /// over what is left: the caller doesn't read the body.
    pub fn read(&self, size: u64) -> bool {
        let left = self.bytes - self.bytes_used.get();
        if self.spent.get() || size > left {
            self.spent.set(true);
            return false;
        }
        self.bytes_used.set(self.bytes_used.get() + size);
        true
    }

    /// Spends the budget: for a source that learns only from a refused
    /// read that an object is over what [`open`](Self::open) said was left.
    pub fn exhaust(&self) {
        self.spent.set(true);
    }

    /// Whether an object was refused: the read stops at the first.
    pub fn spent(&self) -> bool {
        self.spent.get()
    }

    /// How many objects have been counted.
    pub fn requests_used(&self) -> usize {
        self.requests_used.get()
    }

    /// How many bytes have been counted.
    pub fn bytes_used(&self) -> u64 {
        self.bytes_used.get()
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

/// A pointer body: `{"v": 1, "holder_session_id": ..., "at": ...}`.
#[derive(Deserialize)]
struct PointerFields {
    #[allow(dead_code)]
    v: u32,
    holder_session_id: String,
    #[serde(default)]
    at: Option<String>,
}

impl Pointer {
    /// The pointer named `holder` whose body is `bytes`, or `None` when the
    /// body isn't a pointer body. Every source parses a pointer here, so a
    /// body reads the same from any store.
    pub fn parse(holder: &str, bytes: &[u8]) -> Option<Pointer> {
        let body: PointerFields = serde_json::from_slice(bytes).ok()?;
        Some(Pointer {
            holder: holder.to_string(),
            holder_session_id: body.holder_session_id,
            at: body.at,
        })
    }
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

/// A link body's fields this read uses. Every other field is ignored.
#[derive(Deserialize)]
struct LinkFields {
    v: u32,
    session: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    at: Option<String>,
}

impl LinkRecord {
    /// The link whose body is `bytes`, or `None` when the body isn't a
    /// link body. Every source parses a link here, so a body reads the same
    /// from any store.
    pub fn parse(bytes: &[u8]) -> Option<LinkRecord> {
        let body: LinkFields = serde_json::from_slice(bytes).ok()?;
        Some(LinkRecord {
            v: body.v,
            peer: body.session,
            peer_session_id: body.session_id,
            at: body.at,
        })
    }
}

/// One session's link peers of one kind: the names its link files carry
/// in their file names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PeerListing {
    /// The peers, by name.
    pub peers: Vec<String>,
    /// Entries refused: a name that isn't UTF-8 or isn't a session name,
    /// or an entry that isn't a regular file. A `<peer>.lock` file, which
    /// the local store keeps beside each key, is passed by uncounted.
    pub refused: u32,
}

/// A `dispatched-by` link body, as the reports read uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedByLink {
    /// The dispatching session the body names.
    pub peer: String,
    /// That session's id, as the link's writer saw it.
    pub session_id: Option<String>,
    /// When the link was written, as written.
    pub at: Option<String>,
    /// How koto wrote it: `init`, `link`, `leg` or `anchor`.
    pub via: Option<String>,
}

/// A `dispatched-by` body's fields this read uses. Every other field is
/// ignored.
#[derive(Deserialize)]
struct DispatchedByFields {
    #[allow(dead_code)]
    v: u32,
    session: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    via: Option<String>,
}

impl DispatchedByLink {
    /// The link whose body is `bytes`, or `None` when the body isn't a
    /// link body.
    pub fn parse(bytes: &[u8]) -> Option<DispatchedByLink> {
        let body: DispatchedByFields = serde_json::from_slice(bytes).ok()?;
        Some(DispatchedByLink {
            peer: body.session,
            session_id: body.session_id,
            at: body.at,
            via: body.via,
        })
    }
}

/// A predecessor's own record of the successor that superseded it: the
/// `koto/superseded-by` marker, else the first `session_superseded` fence
/// in its log that a restart didn't write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    /// The successor's name.
    pub name: String,
    /// The successor's session id, as the record carries it.
    pub session_id: Option<String>,
}

/// The local store's successor stamp ([`CONTINUED_BY_SINCE`]): koto
/// records every successor beside its predecessor from `at` on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContinuedBySince {
    /// The `created_at` of the first successor recorded, as written.
    pub at: String,
}

#[derive(Deserialize)]
struct ContinuedBySinceFields {
    v: u32,
    at: String,
}

impl ContinuedBySince {
    /// The stamp whose body is `bytes`, or `None` when the body isn't a
    /// version 1 stamp with a time in it.
    pub fn parse(bytes: &[u8]) -> Option<ContinuedBySince> {
        let body: ContinuedBySinceFields = serde_json::from_slice(bytes).ok()?;
        (body.v == 1 && crate::engine::types::parse_timestamp_to_systemtime(&body.at).is_some())
            .then_some(ContinuedBySince { at: body.at })
    }
}

/// One session a name-prefix listing found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedName {
    pub name: String,
    /// The workspace prefix the name was listed under: `null` for a
    /// sessions directory, which has none.
    pub prefix: Option<String>,
}

/// What [`names_with_prefix`] answers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct NameListing {
    /// By name.
    pub names: Vec<ListedName>,
    /// False when the listing couldn't take every entry.
    pub complete: bool,
}

/// The error a [`ChainSource`] method's default body returns: the source
/// doesn't serve that read. A walk surfaces it as an unreadable session
/// or a broken hop, never as a complete answer.
pub fn unsupported(path: &str) -> ReadError {
    ReadError::Unreadable {
        category: "unsupported by this source".to_string(),
        path: path.to_string(),
    }
}

/// Whether `name` can name a session: the session-name grammar, and no
/// `~`, which marks a directory koto set aside. Every source checks a name
/// here before it joins it into a path or a key.
pub fn is_session_name(name: &str) -> bool {
    crate::session::validate::validate_session_id(name).is_ok() && !name.contains('~')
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
    /// That state's title, when the record kept one.
    pub state_title: Option<String>,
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
#[non_exhaustive]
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

    /// The error a source returns for an object its [`Budget`] refused,
    /// naming the object's store-relative `path`.
    pub fn over_budget(path: &str) -> ReadError {
        ReadError::Unreadable {
            category: "over the read's budget".to_string(),
            path: path.to_string(),
        }
    }
}

/// What a chain read reads from a store. Every method reads and never
/// writes, and counts each object it opens against `budget` (see
/// [`Budget`]).
pub trait ChainSource {
    /// Which store this is.
    fn store(&self) -> StoreKind;
    /// Session `name`'s state log, or `None` when there is no session of
    /// that name. A log that is there but can't be read or parsed is an
    /// error.
    fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError>;
    /// [`log`](Self::log), and whether the log ends in a line that isn't a
    /// whole event, which the read left out.
    ///
    /// The default can't tell and says no; a source that parses the log
    /// itself should say.
    fn log_and_tail(
        &self,
        name: &str,
        budget: &Budget,
    ) -> Result<Option<(SessionLog, bool)>, ReadError> {
        Ok(self.log(name, budget)?.map(|log| (log, false)))
    }
    /// Session `name`'s `kind` link to `peer`, or `None` when it has none.
    /// A body that can't be read or parsed is an error.
    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<LinkRecord>, ReadError>;
    /// Session `name`'s pointers in `area`, at most `max` entries. A
    /// missing area lists nothing. An area that can't be listed is an
    /// error; an entry that fails a check is counted in `refused`. The
    /// listing counts as one object and each body read as another.
    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
        budget: &Budget,
    ) -> Result<PointerListing, ReadError>;
    /// The part of session `name`'s compiled template the path rule reads,
    /// from the `template_path` its log records. A source opens the path
    /// only inside koto's template cache, or the session's own copy of the
    /// template under its content hash; any other path is an error, and
    /// neither the path nor bytes from it appear in the error.
    fn template(&self, name: &str, path: &str, budget: &Budget) -> Result<PathTemplate, ReadError>;
    /// The host's finished record for session `name`, which koto writes
    /// when it removes a session itself, or `None` when there is none.
    ///
    /// A record that is there but can't be used is an error: one over its
    /// cap, not JSON, naming another session, or reached through a
    /// symlinked records directory. The read counts such a record in
    /// [`WorkflowsRead::refused`], so it never reads the same as a missing
    /// one. A record whose `session_id` differs from the one the pointer
    /// held is not an error: it is `Ok`, and the read leaves it unused.
    fn finished(&self, name: &str, budget: &Budget) -> Result<Option<FinishedRecord>, ReadError>;

    /// Session `name`'s header alone, or `None` when there is no session
    /// of that name. A session that is there but whose header can't be
    /// read is an error.
    ///
    /// The default takes the header from [`log`](Self::log), which reads
    /// the whole log; a source that can read the first line alone should.
    fn header(&self, name: &str, budget: &Budget) -> Result<Option<StateFileHeader>, ReadError> {
        Ok(self.log(name, budget)?.map(|log| log.header))
    }

    /// The peers of session `name`'s `kind` links, by name. A missing
    /// links area lists nothing. The listing counts as one object.
    ///
    /// The default doesn't serve it.
    fn link_peers(
        &self,
        name: &str,
        kind: LinkKind,
        budget: &Budget,
    ) -> Result<PeerListing, ReadError> {
        let _ = (kind, budget);
        Err(unsupported(name))
    }

    /// Session `name`'s `dispatched-by` link to `peer`, or `None` when it
    /// has none. A body that can't be read or parsed is an error.
    ///
    /// The default doesn't serve it.
    fn dispatched_by(
        &self,
        name: &str,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<DispatchedByLink>, ReadError> {
        let _ = (peer, budget);
        Err(unsupported(name))
    }

    /// Session `name`'s record of the successor that superseded it: the
    /// `koto/superseded-by` marker, else the first fence in its log, a
    /// fence a restart wrote (`replaced`) reading as none. `None` when it
    /// has neither. A marker that is there but can't be read or checked is
    /// an error, and so is a log that can't be read.
    ///
    /// The default reads the fence from [`log`](Self::log) alone.
    fn forward_record(&self, name: &str, budget: &Budget) -> Result<Option<Forward>, ReadError> {
        let Some(log) = self.log(name, budget)? else {
            return Err(ReadError::Unreadable {
                category: "state log not found".to_string(),
                path: name.to_string(),
            });
        };
        Ok(crate::engine::persistence::superseded_by(&log.events)
            .filter(|fence| !fence.replaced)
            .map(|fence| Forward {
                name: fence.by,
                session_id: Some(fence.by_session_id),
            }))
    }

    /// Whether session `name` keeps the pointer area `area`. Nothing is
    /// counted: it costs a source no object.
    ///
    /// The default doesn't serve it.
    fn area_exists(&self, name: &str, area: PointerArea) -> Result<bool, ReadError> {
        let _ = area;
        Err(unsupported(name))
    }

    /// The sessions whose names start with `prefix`. A source reads only
    /// the listing it needs to find them, never a session's files.
    ///
    /// The default doesn't serve it.
    fn names_with_prefix(&self, prefix: &str, budget: &Budget) -> Result<NameListing, ReadError> {
        let _ = budget;
        Err(unsupported(prefix))
    }

    /// The store's successor stamp, or `None` when it has none. A stamp
    /// that is there but can't be read or parsed is an error. One object.
    ///
    /// The default has none, so every chain it serves reads as one whose
    /// successors may predate the record.
    fn continued_by_since(&self, budget: &Budget) -> Result<Option<ContinuedBySince>, ReadError> {
        let _ = budget;
        Ok(None)
    }
}

/// The sessions whose names start with `prefix`, through `src`, within the
/// default [`Limits`]. A program that reads a seat calls this for its
/// holders' names, then reads their chains with [`holder_chain`].
pub fn names_with_prefix(src: &dyn ChainSource, prefix: &str) -> Result<NameListing, ReadError> {
    let budget = Budget::new(&Limits::default());
    src.names_with_prefix(prefix, &budget)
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
#[non_exhaustive]
pub enum Holds {
    Recorded,
    PredatesRecord,
}

/// One anchor of the family, in family order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AnchorEntry {
    pub name: String,
    pub holds: Holds,
}

/// How much of a workflow could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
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
#[non_exhaustive]
pub enum Part {
    Template,
    Log,
    Link,
}

/// One workflow the harness session held. Every field is always present,
/// null where it doesn't apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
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
    /// The title the workflow's template gives `current_state`, or for a
    /// removed workflow the one its finished record kept. Null when there is
    /// none or the template can't be read.
    pub state_title: Option<String>,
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
#[non_exhaustive]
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
    /// By first hold, then by name. A workflow created again sorts at the
    /// later of its creation and its pointer's time, which is its creation
    /// unless a clock was wrong or the pointer's time was forged. A read
    /// the budget cut lists the start of the unlimited read's list.
    pub workflows: Vec<WorkflowEntry>,
}

impl WorkflowsRead {
    /// A complete read of `store` for `harness_session` that found no
    /// anchor and no workflow. Since the type is `#[non_exhaustive]`, this
    /// is how code outside this crate starts one, for a test or a fixture,
    /// and then sets the fields it needs.
    pub fn new(harness_session: impl Into<String>, store: StoreKind) -> Self {
        WorkflowsRead {
            v: WORKFLOWS_READ_VERSION,
            harness_session: harness_session.into(),
            store,
            complete: true,
            stop: None,
            refused: 0,
            anchors: Vec::new(),
            current: None,
            workflows: Vec::new(),
        }
    }
}

impl WorkflowEntry {
    /// Workflow `name` held by `anchor`, read `ok` with nothing else known:
    /// every optional field null, no unreadable part and an unknown
    /// position. Since the type is `#[non_exhaustive]`, this is how code
    /// outside this crate starts one and then sets the fields it needs.
    pub fn new(name: impl Into<String>, anchor: impl Into<String>) -> Self {
        WorkflowEntry {
            name: name.into(),
            session_id: None,
            anchor: anchor.into(),
            first_held_at: None,
            read: ReadState::Ok,
            unreadable: Vec::new(),
            current_state: None,
            state_title: None,
            terminal: None,
            finished_at: None,
            transitions: None,
            position: Position::UNKNOWN,
        }
    }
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
    let budget = Budget::new(limits);
    let first = format!("{ANCHOR_PREFIX}{harness}");
    let first_log = src.log_and_tail(&first, &budget);
    if budget.spent() {
        // Not even the first anchor fit: nothing is known about the family.
        return Ok(WorkflowsRead {
            v: WORKFLOWS_READ_VERSION,
            harness_session: harness.to_string(),
            store: src.store(),
            complete: false,
            stop: Some(Stop::RequestBudget),
            refused: 0,
            anchors: Vec::new(),
            current: None,
            workflows: Vec::new(),
        });
    }
    let (first_holds, mut truncated) = match first_log? {
        Some((log, truncated)) if is_anchor(&log.header) => (holds_of(&log.header), truncated),
        _ => return Err(ReadError::UnknownName(vec![harness.to_string()])),
    };

    // The family: the first anchor, then its successors by name until the
    // first name nothing holds.
    let mut family = vec![first.clone()];
    let mut holds = vec![first_holds];
    let mut stop = None;
    for n in 2u64.. {
        let name = format!("{first}-s{n}");
        let log = src.log_and_tail(&name, &budget);
        if budget.spent() {
            stop = Some(Stop::RequestBudget);
            break;
        }
        let Some((log, log_truncated)) = log? else {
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
        truncated |= log_truncated;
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
        if budget.spent() {
            break;
        }
        let listing = src.pointers(
            anchor,
            PointerArea::Holds,
            limits.pointers_per_holder,
            &budget,
        );
        if budget.spent() {
            // A listing cut by the budget is left out whole.
            stop = Some(Stop::RequestBudget);
            break;
        }
        let listing = listing?;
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

    // Each workflow is read in the order of its earliest pointer, then by
    // name. The first one the budget can't take whole is dropped with
    // every one after it, so no entry is returned half-read: each one
    // listed is the entry an unlimited read lists for it, since an entry
    // depends only on its own objects and on the anchors before it in
    // family order.
    let mut order: Vec<_> = held
        .iter()
        .map(|(name, pointers)| {
            let at = pointers.first().and_then(|(_, p)| p.at.as_deref());
            (sort_key(at, now), name, pointers)
        })
        .collect();
    order.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let mut workflows: Vec<(SortKey, WorkflowEntry)> = Vec::new();
    let mut first_unread = None;
    for (walk_key, name, pointers) in order {
        if budget.spent() {
            first_unread = Some(walk_key);
            break;
        }
        let entry = workflow_entry(src, &family, name, pointers, &budget);
        if budget.spent() {
            stop = Some(Stop::RequestBudget);
            first_unread = Some(walk_key);
            break;
        }
        if let Some(EntryRead {
            entry,
            record_refused,
            log_truncated,
        }) = entry
        {
            refused = refused.saturating_add(u32::from(record_refused));
            truncated |= log_truncated;
            // An entry sorts by its first hold, never before the place
            // the walk read it: a workflow created again sorts at its
            // creation, which is after its old pointer unless a clock
            // was wrong or the pointer's time was forged.
            let key = walk_key.max(sort_key(entry.first_held_at.as_deref(), now));
            workflows.push((key, entry));
        }
    }
    // Every workflow not read sorts at or after the first one not read, so
    // a cut read keeps only the entries strictly before that one: they are
    // the start of the unlimited read's list, in the same order. An entry
    // tying with it is dropped, since a workflow not read could tie too
    // and sort before it by name.
    if let Some(cut) = first_unread {
        workflows.retain(|(key, _)| *key < cut);
    }
    workflows.sort_by(|(a, x), (b, y)| (a, &x.name).cmp(&(b, &y.name)));
    let workflows: Vec<WorkflowEntry> = workflows.into_iter().map(|(_, w)| w).collect();

    // Named before an old anchor, since it says that something recorded is
    // missing from the entries, and an old anchor only that something may be.
    // An unfinished line is cut by the next write; a finished one that can't
    // be read gives the same stop, and no command puts that right.
    if truncated && matches!(stop, None | Some(Stop::PointersPredateRecord)) {
        stop = Some(Stop::TruncatedTail);
    }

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

/// Where a workflow sorts: a time, or none, which sorts after every time.
type SortKey = (bool, Option<SystemTime>);

/// The sort key of a time as written, taken no later than `now`; a time
/// that doesn't parse sorts last.
fn sort_key(at: Option<&str>, now: SystemTime) -> SortKey {
    let at = clamped(at, now);
    (at.is_none(), at)
}

/// A time as written, parsed and taken no later than `now`, so a forged
/// future time can't sort first or pin a workflow as current.
fn clamped(at: Option<&str>, now: SystemTime) -> Option<SystemTime> {
    at.and_then(parse_timestamp_to_systemtime)
        .map(|t| t.min(now))
}

/// A log time that may decide `current`: a time after the read's clock
/// reads as unknown, so a move stamped in the future never outranks one
/// that happened.
fn not_after(at: &str, now: SystemTime) -> Option<SystemTime> {
    parse_timestamp_to_systemtime(at).filter(|t| *t <= now)
}

/// What [`workflow_entry`] read of one workflow.
struct EntryRead {
    entry: WorkflowEntry,
    /// A finished record was there but couldn't be used.
    record_refused: bool,
    /// The log ends in a line that isn't a whole event.
    log_truncated: bool,
}

/// The entry for workflow `name`, held through `pointers` (in family order);
/// `None` when no pointer is borne out by the workflow's own held-by link.
/// The caller drops the result when `budget` is spent.
fn workflow_entry(
    src: &dyn ChainSource,
    family: &[String],
    name: &str,
    pointers: &[(usize, Pointer)],
    budget: &Budget,
) -> Option<EntryRead> {
    let mut log_truncated = false;
    let log = match src.log_and_tail(name, budget) {
        Ok(Some((log, truncated))) => {
            log_truncated = truncated;
            Ok(log)
        }
        Ok(None) => {
            let (i, p) = pointers.first()?;
            // A record that is there but can't be used leaves the entry
            // as the pointer alone has it, and is counted as refused, so
            // it never reads the same as no record.
            let (record, record_refused) = match src.finished(name, budget) {
                Ok(record) => (record, false),
                Err(_) => (None, true),
            };
            return Some(EntryRead {
                entry: removed(name, &family[*i], p, record.as_ref()),
                record_refused,
                log_truncated,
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
        match src.link(name, LinkKind::HeldBy, anchor, budget) {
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
        state_title: None,
        terminal: None,
        finished_at: None,
        transitions: None,
        position: Position::UNKNOWN,
    };
    match log {
        Err(_) => unreadable.push(Part::Log),
        Ok(log) => {
            let mut moves = workflow_view::transitions(&log.events);
            let current = workflow_view::current_state(&moves).map(str::to_string);
            let template =
                template_path(&log.events).and_then(|path| src.template(name, path, budget).ok());
            if template.is_none() {
                unreadable.push(Part::Template);
            }
            entry.terminal = match (&template, &current) {
                (Some(t), Some(state)) => Some(t.states.get(state).is_some_and(|s| s.terminal)),
                _ => None,
            };
            entry.position = workflow_view::position(template.as_ref(), &moves);
            if let Some(t) = &template {
                let title = |state: &str| t.state_title(state).map(str::to_string);
                for m in &mut moves {
                    m.state_title = title(&m.to);
                }
                entry.state_title = current.as_deref().and_then(title);
            }
            // A pointer written for an earlier session of this name: the
            // workflow was removed and created again since, so its first
            // hold is its own creation, after everything held before it.
            // A pointer with an empty `holder_session_id` names no session,
            // so it is taken as written for an earlier one, whatever the
            // header holds, an empty id included.
            let recreated = pointer.holder_session_id.is_empty()
                || pointer.holder_session_id != log.header.session_id;
            if recreated {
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
    Some(EntryRead {
        entry,
        record_refused: false,
        log_truncated,
    })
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
    // An empty `holder_session_id` names no session, so it never matches a
    // record, even one that keeps no id or an empty one.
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
        state_title: record.and_then(|r| r.state_title.clone()),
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
/// is never current: the read can't vouch for where it stands. A latest
/// change stamped after the read's clock counts as unknown, which ranks
/// below every known time.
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
            .and_then(|t| not_after(&t.at, now));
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
        /// Sessions whose log ends in a line that isn't a whole event.
        torn: BTreeSet<String>,
        asked: RefCell<Vec<String>>,
    }

    /// Every object [`Mem`] opens is [`MEM_OBJECT_BYTES`] long.
    const MEM_OBJECT_BYTES: u64 = 100;

    /// Counts one object of [`MEM_OBJECT_BYTES`] against `budget`, as a
    /// source does before taking a body.
    fn take(budget: &Budget, path: &str) -> Result<(), ReadError> {
        match budget.open() {
            Some(_) if budget.read(MEM_OBJECT_BYTES) => Ok(()),
            _ => Err(ReadError::over_budget(path)),
        }
    }

    impl ChainSource for Mem {
        fn store(&self) -> StoreKind {
            StoreKind::Local
        }
        fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError> {
            self.asked.borrow_mut().push(name.to_string());
            take(budget, name)?;
            match self.logs.get(name) {
                None => Ok(None),
                Some(Ok(log)) => Ok(Some(log.clone())),
                Some(Err(e)) => Err(e.clone()),
            }
        }
        fn log_and_tail(
            &self,
            name: &str,
            budget: &Budget,
        ) -> Result<Option<(SessionLog, bool)>, ReadError> {
            Ok(self
                .log(name, budget)?
                .map(|log| (log, self.torn.contains(name))))
        }
        fn link(
            &self,
            name: &str,
            kind: LinkKind,
            peer: &str,
            budget: &Budget,
        ) -> Result<Option<LinkRecord>, ReadError> {
            assert_eq!(kind, LinkKind::HeldBy);
            take(budget, name)?;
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
            budget: &Budget,
        ) -> Result<PointerListing, ReadError> {
            assert_eq!(area, PointerArea::Holds);
            take(budget, name)?;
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
            for pointer in &listing.pointers {
                take(budget, &pointer.holder)?;
            }
            Ok(listing)
        }
        fn template(
            &self,
            name: &str,
            path: &str,
            budget: &Budget,
        ) -> Result<PathTemplate, ReadError> {
            take(budget, name)?;
            self.templates
                .get(path)
                .cloned()
                .ok_or(ReadError::Unreadable {
                    category: "not found".into(),
                    path: path.into(),
                })
        }
        fn finished(
            &self,
            name: &str,
            budget: &Budget,
        ) -> Result<Option<FinishedRecord>, ReadError> {
            take(budget, name)?;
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
            state_title: None,
            finished_at: "2026-12-01T10:30:00.002Z".into(),
        }
    }

    fn chain_template() -> PathTemplate {
        let state = |terminal: bool, target: Option<&str>| PathState {
            terminal,
            failure: false,
            targets: target.into_iter().map(String::from).collect(),
            title: None,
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
        // A record for another session, or one that keeps no id, is Ok and
        // left unused; one that can't be used is counted as refused.
        for (record, refused) in [
            (Ok(finished_record("w1", "other-id", "c")), 0),
            (Ok(no_id), 0),
            (Err(unreadable), 1),
        ] {
            mem.finished.insert("w1".into(), record);
            let got = read(&mem).unwrap();
            let w = &got.workflows[0];
            assert_eq!(w.read, ReadState::Removed);
            assert_eq!(w.current_state, None);
            assert_eq!(w.terminal, None);
            assert_eq!(w.finished_at, None);
            assert_eq!(got.refused, refused);
        }
    }

    #[test]
    fn a_finished_record_that_cant_be_used_makes_the_read_incomplete() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.insert("anchor-h".into(), Ok(marked_anchor_log()));
        mem.logs.remove("w1");
        assert!(
            read(&mem).unwrap().complete,
            "a missing record counts nothing"
        );
        mem.finished.insert(
            "w1".into(),
            Err(ReadError::Unreadable {
                category: "too large".into(),
                path: ".finished/w1.json".into(),
            }),
        );
        let got = read(&mem).unwrap();
        assert_eq!(got.refused, 1);
        assert!(!got.complete);
        assert_eq!(got.workflows[0].finished_at, None);
    }

    #[test]
    fn an_empty_holder_id_never_matches_a_record() {
        let mut mem = store(&[("w1", "2026-12-01T10:00:00Z", 1, &["a"])]);
        mem.logs.remove("w1");
        mem.holds.get_mut("anchor-h").unwrap().pointers[0].holder_session_id = String::new();
        let mut empty_id = finished_record("w1", "", "c");
        let mut no_id = finished_record("w1", "", "c");
        no_id.session_id = None;
        empty_id.session_id = Some(String::new());
        for record in [empty_id, no_id] {
            mem.finished.insert("w1".into(), Ok(record));
            let w = &read(&mem).unwrap().workflows[0];
            assert_eq!(w.session_id, None);
            assert_eq!(w.current_state, None);
            assert_eq!(w.finished_at, None);
        }
    }

    #[test]
    fn an_empty_holder_id_reads_as_a_workflow_created_again() {
        // The pointer names no session, so even a header whose id is empty
        // too is taken as a later session: first held at its creation.
        let mut mem = store(&[("w1", "2026-12-01T09:00:00Z", 1, &["a"])]);
        mem.holds.get_mut("anchor-h").unwrap().pointers[0].holder_session_id = String::new();
        for id in ["", "w1-id"] {
            let mut log = workflow_log(id, 1, &["a"]);
            log.header.created_at = "2026-12-01T11:00:00Z".into();
            mem.logs.insert("w1".into(), Ok(log));
            let w = &read(&mem).unwrap().workflows[0];
            assert_eq!(w.first_held_at.as_deref(), Some("2026-12-01T11:00:00Z"));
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
    fn a_workflow_created_again_never_sorts_before_its_pointer() {
        // w1's pointer, written for an earlier session, is stamped 11:00,
        // after the 10:30 creation of the w1 there now: a clock was wrong
        // or the time was forged. w1 sorts at 11:00, after w2's 10:45,
        // and still shows its creation as its first hold.
        let mut mem = store(&[
            ("w1", "2026-12-01T11:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:45:00Z", 2, &["a"]),
        ]);
        let mut again = workflow_log("w1-new-id", 1, &["a"]);
        again.header.created_at = "2026-12-01T10:30:00Z".into();
        mem.logs.insert("w1".into(), Ok(again));
        let got = read(&mem).unwrap();
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["w2", "w1"]);
        assert_eq!(
            got.workflows[1].first_held_at.as_deref(),
            Some("2026-12-01T10:30:00Z")
        );
    }

    /// Every read of `mem` under a request budget from 0 up to the one
    /// that reads it all, each with the workflow logs it asked for.
    fn cut_reads(mem: &Mem) -> Vec<(Vec<String>, WorkflowsRead)> {
        let unlimited = read(mem).unwrap();
        let mut reads = Vec::new();
        for requests in 0..64 {
            mem.asked.borrow_mut().clear();
            let limits = Limits {
                requests,
                ..Limits::default()
            };
            let got = read_workflows(mem, "h", &limits, now()).unwrap();
            if got == unlimited {
                return reads;
            }
            assert_eq!(got.stop, Some(Stop::RequestBudget), "requests {requests}");
            assert_eq!(got.current, None, "requests {requests}");
            assert_prefix(&got, &unlimited);
            reads.push((mem.asked.borrow().clone(), got));
        }
        panic!("no budget under 64 requests reads the store whole");
    }

    #[test]
    fn a_cut_read_lists_the_start_of_the_whole_list_around_a_workflow_created_again() {
        // w2 was created again at 10:30: the walk reads it second, by its
        // old 10:01 pointer, but it sorts last, after w3.
        let mut mem = store(&[
            ("w1", "2026-12-01T10:00:00Z", 1, &["a"]),
            ("w2", "2026-12-01T10:01:00Z", 2, &["a"]),
            ("w3", "2026-12-01T10:02:00Z", 3, &["a"]),
        ]);
        let mut again = workflow_log("w2-new-id", 2, &["a"]);
        again.header.created_at = "2026-12-01T10:30:00Z".into();
        mem.logs.insert("w2".into(), Ok(again));
        let names = |r: &WorkflowsRead| -> Vec<String> {
            r.workflows.iter().map(|w| w.name.clone()).collect()
        };
        assert_eq!(names(&read(&mem).unwrap()), ["w1", "w3", "w2"]);

        let reads = cut_reads(&mem);
        let asked = |a: &[String], name: &str| a.iter().any(|n| n == name);
        // The budget runs out inside w2: only w1 is listed.
        let in_w2: Vec<_> = reads
            .iter()
            .filter(|(a, _)| asked(a, "w2") && !asked(a, "w3"))
            .collect();
        assert!(!in_w2.is_empty());
        for (_, got) in in_w2 {
            assert_eq!(names(got), ["w1"]);
        }
        // w2 read whole and the budget runs out inside w3: w2 sorts after
        // w3, which isn't read, so w2 isn't listed either.
        let in_w3: Vec<_> = reads.iter().filter(|(a, _)| asked(a, "w3")).collect();
        assert!(!in_w3.is_empty());
        for (_, got) in in_w3 {
            assert_eq!(names(got), ["w1"]);
        }
    }

    #[test]
    fn a_cut_at_a_tie_drops_the_entry_a_workflow_not_read_would_sort_after() {
        // zz was created again at 10:05, the time of aa's pointer: the two
        // tie and sort by name, aa first. The walk reads zz first, by its
        // old 09:00 pointer, then early, then aa.
        let mut mem = store(&[
            ("zz", "2026-12-01T09:00:00Z", 1, &["a"]),
            ("early", "2026-12-01T10:00:00Z", 2, &["a"]),
            ("aa", "2026-12-01T10:05:00Z", 3, &["a"]),
        ]);
        let mut again = workflow_log("zz-new-id", 1, &["a"]);
        again.header.created_at = "2026-12-01T10:05:00Z".into();
        mem.logs.insert("zz".into(), Ok(again));
        let names = |r: &WorkflowsRead| -> Vec<String> {
            r.workflows.iter().map(|w| w.name.clone()).collect()
        };
        assert_eq!(names(&read(&mem).unwrap()), ["early", "aa", "zz"]);

        let reads = cut_reads(&mem);
        // Cut inside aa, with zz and early read whole: zz ties with aa and
        // would sort after it, so only early is listed.
        let in_aa: Vec<_> = reads
            .iter()
            .filter(|(a, _)| a.iter().any(|n| n == "aa"))
            .collect();
        assert!(!in_aa.is_empty());
        for (_, got) in in_aa {
            assert_eq!(names(got), ["early"]);
        }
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

    /// Restamps the last event of `name`'s log at `at`.
    fn restamp_last_move(mem: &mut Mem, name: &str, at: &str) {
        let Some(Ok(log)) = mem.logs.get_mut(name) else {
            panic!("{name} has no log");
        };
        log.events.last_mut().unwrap().timestamp = at.into();
    }

    #[test]
    fn a_move_stamped_after_the_clock_never_makes_a_workflow_current() {
        // `forged` moved at 10:01 by its pointer but stamps its latest move
        // in the future; `real` moved at 10:30, before the read's noon.
        let mut mem = store(&[
            ("forged", "2026-12-01T10:00:00Z", 1, &["a", "b"]),
            ("real", "2026-12-01T10:01:00Z", 30, &["a"]),
        ]);
        restamp_last_move(&mut mem, "forged", "2099-01-01T00:00:00Z");
        let got = read(&mem).unwrap();
        assert_eq!(got.current.as_deref(), Some("real"));
        // A move stamped one millisecond past the clock is just as unknown.
        restamp_last_move(&mut mem, "forged", "2026-12-01T12:00:00.001Z");
        assert_eq!(read(&mem).unwrap().current.as_deref(), Some("real"));
        // At the clock itself it is known, and newest.
        restamp_last_move(&mut mem, "forged", "2026-12-01T12:00:00Z");
        assert_eq!(read(&mem).unwrap().current.as_deref(), Some("forged"));
    }

    #[test]
    fn a_future_pointer_never_sorts_a_workflow_first_or_makes_it_current() {
        let got = read(&store(&[
            ("future", "2099-01-01T00:00:00Z", 40, &["a"]),
            ("past", "2026-12-01T11:00:00Z", 2, &["a"]),
            ("garbled", "yesterday", 1, &["a"]),
        ]))
        .unwrap();
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["past", "future", "garbled"]);
        assert_eq!(got.workflows[2].first_held_at, None);
        // `future`'s own moves are real and newest: it is current by them,
        // not by its pointer.
        assert_eq!(got.current.as_deref(), Some("future"));
    }

    /// A family of two anchors with five workflows: two held by
    /// `anchor-h` (`w1` also by the successor), `w3` gone with a finished
    /// record, `w4` held only by `anchor-h-s2`, and `w5` with no template.
    fn family_store() -> Mem {
        let mut mem = store(&[
            ("w1", "2026-12-01T10:00:00Z", 1, &["a", "b"]),
            ("w2", "2026-12-01T10:01:00Z", 5, &["a"]),
            ("w3", "2026-12-01T10:02:00Z", 9, &["a"]),
            ("w5", "2026-12-01T10:03:00Z", 7, &["a"]),
        ]);
        mem.logs.remove("w3");
        mem.finished
            .insert("w3".into(), Ok(finished_record("w3", "w3-id", "c")));
        let mut no_template = workflow_log("w5-id", 7, &["a"]);
        no_template.events[0] = event(
            1,
            "2026-12-01T10:00:00Z",
            "workflow_initialized",
            serde_json::json!({"template_path": "gone.json"}),
        );
        mem.logs.insert("w5".into(), Ok(no_template));
        mem.logs.insert("anchor-h-s2".into(), Ok(anchor_log()));
        mem.logs
            .insert("w4".into(), Ok(workflow_log("w4-id", 20, &["a"])));
        for w in ["w1", "w4"] {
            mem.links
                .insert((w.into(), "anchor-h-s2".into()), held_by("anchor-h-s2"));
        }
        mem.holds.insert(
            "anchor-h-s2".into(),
            PointerListing {
                pointers: vec![
                    pointer("w1", "2026-12-01T10:10:00Z"),
                    pointer("w4", "2026-12-01T10:11:00Z"),
                ],
                complete: true,
                refused: 0,
            },
        );
        mem
    }

    /// Whichever log of the family ends in an unfinished line, the read isn't
    /// complete and says why, and still names the current workflow. A limit
    /// that cut the read is named before it.
    #[test]
    fn a_log_that_ends_in_an_unfinished_line_stops_the_read() {
        let marked = || {
            let mut mem = family_store();
            for a in ["anchor-h", "anchor-h-s2"] {
                mem.logs.insert(a.into(), Ok(marked_anchor_log()));
            }
            mem
        };
        let whole = read(&marked()).unwrap();
        assert_eq!((whole.stop, whole.complete), (None, true));
        for torn in ["anchor-h", "anchor-h-s2", "w4"] {
            let mut mem = marked();
            mem.torn.insert(torn.into());
            let got = read(&mem).unwrap();
            assert_eq!(got.stop, Some(Stop::TruncatedTail), "{torn}");
            assert!(!got.complete, "{torn}");
            assert_eq!(got.current, whole.current, "{torn}");
            assert_eq!(got.workflows, whole.workflows, "{torn}");
        }

        let mut old = family_store();
        assert_eq!(read(&old).unwrap().stop, Some(Stop::PointersPredateRecord));
        old.torn.insert("w1".into());
        assert_eq!(read(&old).unwrap().stop, Some(Stop::TruncatedTail));

        let mut mem = marked();
        mem.torn.insert("anchor-h".into());
        let limits = Limits {
            hops: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &limits, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::HopCap));
    }

    /// Asserts each entry `limited` lists is, field for field, the entry
    /// the unlimited read lists under the same name.
    fn assert_entries_match(limited: &WorkflowsRead, unlimited: &WorkflowsRead) {
        for entry in &limited.workflows {
            let whole = unlimited
                .workflows
                .iter()
                .find(|w| w.name == entry.name)
                .unwrap_or_else(|| panic!("{} is not in the unlimited read", entry.name));
            assert_eq!(entry, whole);
        }
    }

    /// Asserts `limited` lists the start of what `unlimited` lists, in
    /// the same order, each entry equal to its unlimited one.
    fn assert_prefix(limited: &WorkflowsRead, unlimited: &WorkflowsRead) {
        let n = limited.workflows.len();
        assert!(n <= unlimited.workflows.len(), "{limited:?}");
        assert_eq!(limited.workflows[..], unlimited.workflows[..n]);
    }

    #[test]
    fn the_family_store_reads_every_kind_of_entry_unlimited() {
        let got = read(&family_store()).unwrap();
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["w1", "w2", "w3", "w5", "w4"]);
        assert_eq!(got.workflows[2].read, ReadState::Removed);
        assert_eq!(
            got.workflows[2].finished_at.as_deref(),
            Some("2026-12-01T10:30:00.002Z")
        );
        assert_eq!(got.stop, Some(Stop::PointersPredateRecord));
    }

    #[test]
    fn a_hop_cap_lists_each_entry_as_the_unlimited_read_does() {
        let mem = family_store();
        let unlimited = read(&mem).unwrap();
        let limits = Limits {
            hops: 1,
            ..Limits::default()
        };
        let got = read_workflows(&mem, "h", &limits, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::HopCap));
        let names: Vec<_> = got.workflows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["w1", "w2", "w3", "w5"]);
        assert_entries_match(&got, &unlimited);
    }

    #[test]
    fn a_pointers_per_holder_cap_lists_each_entry_as_the_unlimited_read_does() {
        let mem = family_store();
        let unlimited = read(&mem).unwrap();
        // `anchor-h` lists four pointers: a cap below that cuts its listing.
        for cap in 0..4 {
            let limits = Limits {
                pointers_per_holder: cap,
                ..Limits::default()
            };
            let got = read_workflows(&mem, "h", &limits, now()).unwrap();
            assert_eq!(got.stop, Some(Stop::RequestBudget), "cap {cap}");
            assert_eq!(got.current, None);
            assert_eq!(got.workflows.len(), cap, "cap {cap}");
            assert_entries_match(&got, &unlimited);
        }
    }

    #[test]
    fn a_request_budget_lists_each_entry_as_the_unlimited_read_does() {
        let mem = family_store();
        let unlimited = read(&mem).unwrap();
        let mut listed = Vec::new();
        for requests in 0..64 {
            let limits = Limits {
                requests,
                ..Limits::default()
            };
            let got = read_workflows(&mem, "h", &limits, now()).unwrap();
            assert_prefix(&got, &unlimited);
            if got == unlimited {
                break;
            }
            assert_eq!(got.stop, Some(Stop::RequestBudget), "requests {requests}");
            assert!(!got.complete);
            assert_eq!(got.current, None);
            listed.push(got.workflows.len());
        }
        // Spending more never lists fewer, and the walk reached the end.
        assert!(listed.windows(2).all(|w| w[0] <= w[1]), "{listed:?}");
        assert!(listed.len() < 64);
        assert_eq!(listed[0], 0);
    }

    #[test]
    fn a_byte_budget_lists_each_entry_as_the_unlimited_read_does() {
        let mem = family_store();
        let unlimited = read(&mem).unwrap();
        let mut reached = false;
        for objects in 0..64u64 {
            // One byte short of each object count, then exactly on it.
            for bytes in [
                (objects * MEM_OBJECT_BYTES).saturating_sub(1),
                objects * MEM_OBJECT_BYTES,
            ] {
                let limits = Limits {
                    bytes,
                    ..Limits::default()
                };
                let got = read_workflows(&mem, "h", &limits, now()).unwrap();
                assert_prefix(&got, &unlimited);
                if got == unlimited {
                    reached = true;
                    break;
                }
                assert_eq!(got.stop, Some(Stop::RequestBudget), "bytes {bytes}");
                assert_eq!(got.current, None);
            }
            if reached {
                break;
            }
        }
        assert!(reached);
    }

    #[test]
    fn a_budget_with_nothing_left_reads_no_anchor() {
        let limits = Limits {
            requests: 0,
            ..Limits::default()
        };
        let got = read_workflows(&family_store(), "h", &limits, now()).unwrap();
        assert_eq!(got.stop, Some(Stop::RequestBudget));
        assert!(got.anchors.is_empty());
        assert!(got.workflows.is_empty());
        assert!(!got.complete);
    }

    #[test]
    fn a_budget_counts_requests_and_bytes_and_refuses_once_spent() {
        let budget = Budget::new(&Limits {
            requests: 2,
            bytes: 10,
            ..Limits::default()
        });
        assert_eq!(budget.open(), Some(10));
        assert!(budget.read(4));
        assert_eq!(budget.open(), Some(6));
        // Over what is left: refused before the body, and nothing counted.
        assert!(!budget.read(7));
        assert!(budget.spent());
        assert_eq!(budget.bytes_used(), 4);
        assert_eq!(budget.requests_used(), 2);
        assert_eq!(budget.open(), None);

        let budget = Budget::new(&Limits {
            requests: 1,
            ..Limits::default()
        });
        assert!(budget.open().is_some());
        assert!(!budget.spent());
        assert_eq!(budget.open(), None);
        assert!(budget.spent());

        let budget = Budget::new(&Limits::default());
        budget.exhaust();
        assert_eq!(budget.open(), None);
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
                    "state_title",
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
