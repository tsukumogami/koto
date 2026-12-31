pub mod anchor;
pub mod anchor_chain;
pub mod batch;
pub mod chain_source;
pub mod cloud;
pub mod context;
pub mod context_event;
pub mod context_log;
pub mod continued_by;
pub mod continues_bucket;
pub mod duration;
pub mod ensure;
pub mod finished;
pub mod fleet;
pub mod floor;
pub mod gated;
pub mod hierarchy;
pub mod holds_check;
pub mod id_check;
pub mod import_links;
pub mod index_audit;
pub mod inventory;
pub(crate) mod lineage;
pub mod links;
pub mod local;
pub(crate) mod lost_piece;
pub mod mode;
pub mod name_index;
pub mod needed;
pub mod object_names;
pub mod origin;
pub mod owed;
pub mod parent_link;
pub mod path_index;
pub mod person_turn;
pub mod pin;
pub mod read_spool;
pub mod recover;
pub mod remote_feed;
#[cfg(unix)]
pub mod replace;
pub mod reports;
pub use koto_session_reader::session::row;
pub(crate) mod same_id;
pub mod state_log;
pub mod store_context;
pub mod summary;
pub mod sync;
pub mod sync_stamp;
pub mod tick_lock;
pub mod tombstone;
pub mod uncollected;
pub use koto_session_reader::session::validate;
pub mod version;

use std::fmt;
use std::path::PathBuf;

use self::context::ContextStore;
use self::local::LocalBackend;

use crate::engine::types::{Event, EventPayload, StateFileHeader};

/// A record made before the event it goes into the log with, kept in memory
/// until then. See [`SessionBackend::append_event_with`].
#[derive(Debug, Clone, PartialEq)]
pub struct HeldRecord {
    pub payload: EventPayload,
    /// When it was made.
    pub timestamp: String,
    /// The seq of the event that began the visit it belongs to, for a store
    /// that checks the visit before it writes: a `context_read` names none.
    pub visit_seq: u64,
}

/// What became of one [`HeldRecord`].
#[derive(Debug)]
pub enum HeldOutcome {
    Written,
    /// The backend has no way to write it.
    Dropped,
    Failed(anyhow::Error),
}

/// The answer of [`SessionBackend::append_event_with`].
#[derive(Debug)]
pub struct AppendedWith {
    /// The event's own result.
    pub event: anyhow::Result<()>,
    /// One outcome for each held record, in the order given.
    pub held: Vec<HeldOutcome>,
}

/// Append the event through `append`, and before it each of `held` when
/// `write` is set.
pub(crate) fn append_with(
    append: impl Fn(&EventPayload, &str) -> anyhow::Result<()>,
    payload: &EventPayload,
    timestamp: &str,
    held: &[HeldRecord],
    write: bool,
) -> AppendedWith {
    let one = |record: &HeldRecord| match write {
        false => HeldOutcome::Dropped,
        true => match append(&record.payload, &record.timestamp) {
            Ok(()) => HeldOutcome::Written,
            Err(e) => HeldOutcome::Failed(e),
        },
    };
    let held = held.iter().map(one).collect();
    let event = append(payload, timestamp);
    AppendedWith { event, held }
}

/// Whether a debug build was told to write held records with plain appends,
/// for tests of what comes after. A release build never does.
fn test_writes_held_records() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("KOTO_TEST_HELD_RECORDS").is_some_and(|v| v == "append")
}

/// Typed error for session-scoped operations.
///
/// Introduced primarily so callers of `SessionBackend::init_state_file`
/// can discriminate a collision (state file already present at the
/// target path) from other I/O failures without relying on downcasting
/// an `anyhow::Error`. The collision variant lets upstream batch-spawn
/// logic map "someone else already initialised this workflow" to a
/// specific outcome (e.g., respawn or skip) while treating other I/O
/// failures as retryable infrastructure errors.
#[derive(Debug)]
pub enum SessionError {
    /// A state file already exists at the target path. Emitted when the
    /// atomic create-or-fail rename sees the destination occupied.
    Collision,

    /// Another process or thread already holds the advisory flock on
    /// the target state file. Emitted when
    /// `SessionBackend::lock_state_file` attempts a non-blocking
    /// `LOCK_EX | LOCK_NB` and the kernel reports `EWOULDBLOCK`.
    ///
    /// `holder_pid` is populated on a best-effort basis. Today this
    /// variant is surfaced directly by the flock `EWOULDBLOCK` path
    /// which carries no peer-pid information, so the field is always
    /// `None`; it is reserved so a future `F_OFD_GETLK`-based probe can
    /// attach the holder's PID without a breaking change to the API.
    Locked { holder_pid: Option<u32> },

    /// An I/O error from the underlying storage backend that isn't a
    /// collision. Preserves the original `io::Error` so callers can
    /// inspect its `kind()` for retry decisions.
    Io(std::io::Error),

    /// Fallback for failures that don't fit the variants above.
    Other(anyhow::Error),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Collision => {
                write!(f, "state file already exists at the target path")
            }
            SessionError::Locked { holder_pid } => match holder_pid {
                Some(pid) => {
                    write!(f, "state file is already locked by pid {}", pid)
                }
                None => write!(f, "state file is already locked by another process"),
            },
            SessionError::Io(e) => write!(f, "session I/O error: {}", e),
            SessionError::Other(e) => write!(f, "session error: {}", e),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SessionError::Io(e) => Some(e),
            SessionError::Other(e) => Some(e.as_ref()),
            SessionError::Collision | SessionError::Locked { .. } => None,
        }
    }
}

impl From<std::io::Error> for SessionError {
    fn from(e: std::io::Error) -> Self {
        // ErrorKind::AlreadyExists is the canonical signal for "the
        // create-or-fail rename saw the destination occupied". Map it
        // to the dedicated Collision variant so callers don't have to
        // peek at `kind()` themselves.
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            SessionError::Collision
        } else {
            SessionError::Io(e)
        }
    }
}

/// A cloud read refused because the session was imported elsewhere.
///
/// `koto session import` leaves a `migrated.json` object beside the source
/// session's remote state file. The cloud backend checks for it before it
/// reads the session's state, and returns this error when it is there, so
/// the old copy refuses instead of forking the session.
///
/// The message begins with the error code, `session_migrated`, so every
/// command's existing error path carries it; `koto next` and `koto status`
/// downcast to this type to choose their exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMigrated {
    /// The session that was read.
    pub name: String,
    /// The session it was imported as.
    pub target: String,
    /// The workspace path the import ran in.
    pub workspace: String,
}

impl fmt::Display for SessionMigrated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "session_migrated: session '{}' was migrated to '{}' in {}; continue it there",
            self.name, self.target, self.workspace
        )
    }
}

impl std::error::Error for SessionMigrated {}

/// Where a session's own copy lives in the bucket: the prefix every key of
/// the session is built under, from
/// [`crate::session::cloud::CloudBackend::home_prefix`].
///
/// A session's own copy is the one under the prefix recorded when it was
/// created (`origin.store.prefix`), whichever directory a command runs in.
/// The local backend has no prefix: every session is in its own workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// The bucket prefix of the session's own copy; empty on the local
    /// backend.
    pub prefix: String,
    /// Whether `prefix` is the prefix of the directory the command runs in.
    /// Never for a [`HomeSource::Located`] home, whatever its prefix.
    /// A copy found any other way is read and written strictly: a failed
    /// bucket request is an error, never a fall-back to the local copy, and
    /// a push never replaces another session's copy there.
    pub own_workspace: bool,
    /// How the prefix was found.
    pub via: HomeSource,
}

/// How a session's [`Home`] was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSource {
    /// The `origin.store.prefix` its local header records.
    Recorded,
    /// The prefix of the directory the command runs in: the local backend,
    /// a session with no local copy on this host, or one recording no
    /// prefix whose own directory this is.
    Caller,
    /// The one candidate holding a copy of a session that records no
    /// prefix, read from outside its own directory: its anchor's prefix or
    /// the prefix this host's sync stamp names. The copy is taken as the
    /// session's own only when it carries the local header's `session_id`,
    /// which the first pull checks.
    Located,
    /// The prefix a home pointer under the directory's prefix names, for a
    /// session with no local copy that was set to run in a directory with
    /// that prefix ([`crate::session::cloud::CloudBackend::lookup_home`]).
    /// The copy there was confirmed to carry the pointer's `session_id`
    /// before it was taken.
    Pointer,
}

/// A command refused because koto can't tell which bucket copy is the
/// named session's own, so it reads and writes neither.
///
/// The message begins with the error code, `session_unlocated`, as
/// [`SessionMigrated`]'s does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlocated {
    /// The session that was named.
    pub session: String,
    /// Why no copy could be taken as its own.
    pub reason: UnlocatedReason,
}

/// Why a session is [`Unlocated`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlocatedReason {
    /// This host has no copy of the session, and the bucket holds none
    /// under the prefix of the directory the command runs in, while another
    /// directory's prefix holds one.
    NoLocalCopy {
        /// The prefix that was asked.
        prefix: String,
        /// The live sessions a replace left the name to, reached from a
        /// sealed copy of it under another directory's prefix: read only to
        /// say where the session lives now.
        live: Vec<crate::engine::types::SessionPlace>,
    },
    /// The session was created before koto recorded its prefix, the
    /// command runs outside the directory its records name, and its
    /// candidate copies didn't locate it ([`Fallback`]).
    NoRecordedPrefix {
        /// The directory the session is bound to, when its header names one.
        anchor: Option<String>,
        /// Why the candidates didn't locate it.
        fallback: Fallback,
    },
    /// The home pointer under the directory's prefix names a home whose
    /// copy is missing or carries another `session_id` than the pointer.
    PointerMismatch {
        /// The home the pointer names.
        prefix: String,
        /// The `session_id` the pointer names.
        expected: String,
        /// The `session_id` the copy there carries; `None` when it is
        /// missing or carries none.
        found: Option<String>,
    },
    /// The copy under the recorded prefix is missing, or is another
    /// session's (another `session_id`).
    RecordedCopyMismatch {
        /// The recorded prefix.
        prefix: String,
        /// The `session_id` the copy there carries; `None` when it is
        /// missing.
        found: Option<String>,
    },
}

/// Why the candidate copies of a session that records no prefix didn't
/// locate it. The candidates are its anchor's prefix and the prefix this
/// host's sync stamp names, listed once each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallback {
    /// No candidate holds a copy of the session.
    NoCopy {
        /// The prefixes listed, in the order they were asked.
        candidates: Vec<String>,
    },
    /// Both candidates hold a copy, so neither can be taken as its own.
    Ambiguous {
        /// The two prefixes.
        prefixes: Vec<String>,
    },
    /// The one candidate's copy carries another `session_id`, or one side
    /// carries none to confirm it by.
    Mismatch {
        /// The candidate.
        prefix: String,
        /// The `session_id` the copy there carries, when it carries one.
        found: Option<String>,
    },
    /// A candidate's listing failed, so koto can't tell what it holds.
    Unreadable {
        /// The candidate.
        prefix: String,
        /// What the bucket answered.
        error: String,
    },
}

impl UnlocatedReason {
    /// The reason as the error JSON's `reason` field carries it.
    pub fn as_str(&self) -> &'static str {
        match self {
            UnlocatedReason::NoLocalCopy { .. } => "no_local_copy",
            UnlocatedReason::RecordedCopyMismatch { .. } => "recorded_copy_mismatch",
            UnlocatedReason::PointerMismatch { .. } => "pointer_mismatch",
            UnlocatedReason::NoRecordedPrefix { fallback, .. } => match fallback {
                Fallback::NoCopy { .. } => "no_candidate_copy",
                Fallback::Ambiguous { .. } => "ambiguous_copies",
                Fallback::Mismatch { .. } => "candidate_copy_mismatch",
                Fallback::Unreadable { .. } => "candidate_unreadable",
            },
        }
    }

    /// The bucket prefixes the reason names, for the error JSON's
    /// `locations` field.
    pub fn locations(&self) -> Vec<String> {
        match self {
            UnlocatedReason::NoLocalCopy { prefix, live } => std::iter::once(prefix.clone())
                .chain(live.iter().map(|p| p.prefix.clone()))
                .collect(),
            UnlocatedReason::PointerMismatch { prefix, .. }
            | UnlocatedReason::RecordedCopyMismatch { prefix, .. } => vec![prefix.clone()],
            UnlocatedReason::NoRecordedPrefix { fallback, .. } => match fallback {
                Fallback::NoCopy { candidates } => candidates.clone(),
                Fallback::Ambiguous { prefixes } => prefixes.clone(),
                Fallback::Mismatch { prefix, .. } | Fallback::Unreadable { prefix, .. } => {
                    vec![prefix.clone()]
                }
            },
        }
    }
}

impl fmt::Display for Unlocated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.session;
        match &self.reason {
            UnlocatedReason::NoLocalCopy { prefix, live } => {
                write!(
                    f,
                    "session_unlocated: session '{name}' has no copy on this host and the \
                     bucket holds none under this directory's prefix {prefix}, so nothing was \
                     read; run the command from the directory the session was started in"
                )?;
                if !live.is_empty() {
                    let places: Vec<String> = live
                        .iter()
                        .map(|p| format!("{}/{}", p.prefix, p.name))
                        .collect();
                    write!(
                        f,
                        " (it was replaced, and the live session is at {})",
                        places.join(", ")
                    )?;
                }
                Ok(())
            }
            UnlocatedReason::NoRecordedPrefix { anchor, fallback } => {
                write!(
                    f,
                    "session_unlocated: session '{name}' records no prefix for its own copy, "
                )?;
                match fallback {
                    Fallback::NoCopy { candidates } => write!(
                        f,
                        "and the bucket holds no copy of it under {}",
                        candidates.join(" or ")
                    )?,
                    Fallback::Ambiguous { prefixes } => write!(
                        f,
                        "and the bucket holds a copy of it under both {}, and koto can't tell \
                         which is its own",
                        prefixes.join(" and ")
                    )?,
                    Fallback::Mismatch {
                        prefix,
                        found: Some(id),
                    } => write!(
                        f,
                        "and the copy under prefix {prefix} is another session's (session_id \
                         {id})"
                    )?,
                    Fallback::Mismatch {
                        prefix,
                        found: None,
                    } => write!(
                        f,
                        "and the copy under prefix {prefix} can't be confirmed as its own, \
                         since one side carries no session_id"
                    )?,
                    Fallback::Unreadable { prefix, error } => write!(
                        f,
                        "and listing its copy under prefix {prefix} failed ({error})"
                    )?,
                }
                let at = anchor
                    .as_deref()
                    .unwrap_or("the directory the session was started in");
                write!(
                    f,
                    ", so nothing was read or written; run the command from {at}, where it reads \
                     as before"
                )
            }
            UnlocatedReason::PointerMismatch {
                prefix,
                expected,
                found,
            } => {
                write!(
                    f,
                    "session_unlocated: session '{name}' has no copy on this host, and the home \
                     pointer under this directory's prefix names session_id {expected} under \
                     prefix {prefix}, "
                )?;
                match found {
                    Some(id) => write!(f, "but the copy there is another session's ({id})")?,
                    None => write!(f, "but no copy there carries that session_id")?,
                }
                write!(
                    f,
                    ", so nothing was read or written; run the command from the directory the \
                     session was started in"
                )
            }
            UnlocatedReason::RecordedCopyMismatch {
                prefix,
                found: None,
            } => write!(
                f,
                "session_unlocated: session '{name}' records its copy under prefix {prefix}, \
                 but the bucket holds no copy of it there, so nothing was read or written"
            ),
            UnlocatedReason::RecordedCopyMismatch {
                prefix,
                found: Some(id),
            } => write!(
                f,
                "session_unlocated: session '{name}' records its copy under prefix {prefix}, \
                 but the copy there is another session's (session_id {id}), so nothing was \
                 read or written"
            ),
        }
    }
}

impl std::error::Error for Unlocated {}

/// A command refused because koto couldn't finish looking for a session
/// with no copy on this host: the bucket couldn't be reached, or a listing
/// the lookup needed still failed once asked again, so koto can't tell
/// whether any workspace prefix holds the session. Its code,
/// [`LookupFailed::CODE`], is distinct from the reply for a name no
/// session has: the name may well be in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupFailed {
    /// The session that was named.
    pub session: String,
    /// What failed and what to do, as the command prints it.
    pub message: String,
    /// Why the lookup couldn't finish: the refusal's `reason` field.
    pub reason: LookupFailedReason,
    /// How the lookup read the bucket's name index: the refusal's `index`
    /// field.
    pub index: LookupIndex,
}

impl LookupFailed {
    /// The `code` field of the refusal.
    pub const CODE: &'static str = "session_lookup_failed";
}

/// Why a lookup couldn't finish ([`LookupFailed`]), so a caller can tell a
/// bucket that was only slow from one that refused (koto#675).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupFailedReason {
    /// A read got no answer before the lookup's deadline, or the deadline
    /// was spent before every prefix was asked. The bucket may only be
    /// slow, so asking again can succeed.
    TimedOut,
    /// The bucket couldn't be reached at all: the connection failed before
    /// any answer.
    Unreachable,
    /// The bucket answered a listing with a failure or a throttle, still,
    /// once asked again.
    ListingFailed,
    /// The bucket answered the existence check a create makes (a HEAD of
    /// the session's state object, no listing) with a failure other than
    /// not-found, such as a 5xx or a 403.
    CheckFailed,
}

impl LookupFailedReason {
    /// The value of the refusal's `reason` field.
    pub fn as_str(self) -> &'static str {
        match self {
            LookupFailedReason::TimedOut => "timed_out",
            LookupFailedReason::Unreachable => "unreachable",
            LookupFailedReason::ListingFailed => "listing_failed",
            LookupFailedReason::CheckFailed => "check_failed",
        }
    }
}

/// How a failed lookup read the bucket's name index
/// ([`crate::session::name_index`]). On an undeclared bucket a name no
/// session has costs a listing of every workspace prefix; on a declared one
/// it costs a few requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupIndex {
    /// The lookup read the index as declared complete.
    Declared,
    /// The lookup read the index as not declared, so it needed the
    /// bucket's top-level listing and a sweep of every prefix.
    Undeclared,
    /// The lookup failed before it read the declaration.
    Unknown,
}

impl LookupIndex {
    /// The value of the refusal's `index` field.
    pub fn as_str(self) -> &'static str {
        match self {
            LookupIndex::Declared => "declared",
            LookupIndex::Undeclared => "undeclared",
            LookupIndex::Unknown => "unknown",
        }
    }
}

impl fmt::Display for LookupFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LookupFailed {}

/// A removal of a cloud session that couldn't be confirmed, so this host's
/// copy was kept (DESIGN-koto-cloud-write-integrity, Decision 6). A copy is
/// removed only after nothing required is owed, so the bucket holds the
/// whole record, and the bucket then confirmed its delete; when either
/// doesn't hold, both copies stay as they were or the bucket's is partly
/// gone, and the local one is what a later removal starts from.
///
/// `koto session cleanup` and `koto session prune` print it as
/// [`RemovalUnconfirmed::CODE`], exit 3, `applied: false`; the last tick
/// reports the session retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalUnconfirmed {
    /// The session whose removal was refused.
    pub session: String,
    /// What stopped it.
    pub reason: RemovalReason,
    /// What this host's copy owes the bucket, when that stopped it.
    pub owed: Vec<owed::OwedObject>,
    /// The bucket's keys whose delete failed, still there.
    pub remaining: Vec<String>,
}

impl RemovalUnconfirmed {
    /// The `code` field of the refusal.
    pub const CODE: &'static str = "removal_unconfirmed";
}

/// Why a removal couldn't be confirmed ([`RemovalUnconfirmed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalReason {
    /// This host's copy owes the bucket a required object: the bucket
    /// doesn't hold the whole record, so the local copy is the only one.
    /// No delete was sent.
    Owed,
    /// A delete in the bucket failed; the keys still there are listed.
    DeleteFailed,
    /// The bucket couldn't list the session's objects, so nothing was
    /// deleted and what it holds is unknown.
    ListingFailed,
    /// The header of the bucket's copy couldn't be read, so koto couldn't
    /// confirm the copy is this session's and deleted nothing.
    CopyUnreadable,
    /// The command sends no request to the session's bucket (`--offline`,
    /// or `--allow-store-mismatch` on a session of another store), so the
    /// bucket's copy couldn't be deleted. Nothing was deleted.
    Offline,
}

impl RemovalReason {
    /// The value of the refusal's `reason` field.
    pub fn as_str(self) -> &'static str {
        match self {
            RemovalReason::Owed => "owed",
            RemovalReason::DeleteFailed => "delete_failed",
            RemovalReason::ListingFailed => "listing_failed",
            RemovalReason::CopyUnreadable => "copy_unreadable",
            RemovalReason::Offline => "offline",
        }
    }
}

impl fmt::Display for RemovalUnconfirmed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Fixed text: nothing the bucket or the endpoint said.
        match self.reason {
            RemovalReason::Owed => write!(
                f,
                "session '{}' owes the bucket writes it hasn't confirmed, so its copy here is \
                 the only whole one and was kept; nothing was deleted. Run `koto session flush \
                 {}`, then the removal again",
                self.session, self.session
            ),
            RemovalReason::DeleteFailed => write!(
                f,
                "the bucket didn't confirm the delete of session '{}', so its copy here was \
                 kept; run the removal again once the bucket answers",
                self.session
            ),
            RemovalReason::ListingFailed => write!(
                f,
                "the bucket couldn't list the objects of session '{}', so nothing was deleted \
                 and its copy here was kept; run the removal again once the bucket answers",
                self.session
            ),
            RemovalReason::CopyUnreadable => write!(
                f,
                "the bucket's copy of session '{}' couldn't be read to confirm it is this \
                 session, so nothing was deleted and its copy here was kept; run the removal \
                 again once the bucket answers",
                self.session
            ),
            RemovalReason::Offline => write!(
                f,
                "this command sends no request to the bucket of session '{}', so its copy \
                 there wasn't deleted and its copy here was kept; nothing was deleted. Run the \
                 removal again from a command on the session's own store",
                self.session
            ),
        }
    }
}

impl std::error::Error for RemovalUnconfirmed {}

/// Objects of a session a resolve, a rebind's carry or a rename couldn't
/// move, by their bucket key or context key. The command that met it names
/// them instead of reporting the move done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectsNotMoved {
    /// The session the objects belong to (under its new name for a rename).
    pub session: String,
    /// The keys that weren't moved.
    pub objects: Vec<String>,
}

impl fmt::Display for ObjectsNotMoved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} object(s) of session '{}' couldn't be moved: {}",
            self.objects.len(),
            self.session,
            self.objects.join(", ")
        )
    }
}

impl std::error::Error for ObjectsNotMoved {}

/// A bounded prefix read of one context key's local content, from
/// [`Backend::read_context_prefix`].
#[derive(Debug, Clone)]
pub struct PrefixRead {
    /// At most the requested bound of leading bytes.
    pub bytes: Vec<u8>,
    /// Whether `bytes` is the whole file.
    pub complete: bool,
}

/// RAII guard for an advisory `flock(LOCK_EX)` held on a session's
/// state file.
///
/// Acquired via [`SessionBackend::lock_state_file`]. The lock is
/// released automatically when the guard is dropped (the underlying
/// file handle closes, which the kernel converts into a `LOCK_UN`).
/// Process death also releases the lock through the same kernel
/// mechanism, so a crash between acquisition and drop cannot strand
/// the parent state file.
///
/// Callers should hold it for the duration of the critical section and
/// let it drop at the end of scope; there is no explicit `release` method
/// because the guard's entire job is to tie the lock lifetime to the Rust
/// scope.
#[cfg(unix)]
#[derive(Debug)]
pub struct SessionLock {
    // Never read: it holds the lock until it is dropped, and lets a write of
    // the same thread know whose lock it meets.
    _lock: crate::engine::persistence::StateLock,
}

/// Non-Unix fallback. koto does not support Windows today; this stub
/// lets downstream code reference the type without a `cfg(unix)` gate
/// everywhere, while `lock_state_file` itself returns
/// `SessionError::Other` on non-Unix targets.
#[cfg(not(unix))]
#[derive(Debug)]
pub struct SessionLock {
    _private: (),
}

pub use koto_session_reader::session::{state_file_name, SessionInfo};

/// The lock file in a session's directory that every top-level `koto next`
/// of the session holds shared for the whole tick, and that a same-host
/// import probes exclusive: a held lock means a tick is in flight. Created
/// empty with the session's state file; never removed by a tick.
pub const TICK_LOCK_FILE: &str = "tick.lock";

/// The key `koto init --supersede` writes in the successor once the carry
/// is complete. A re-run that finds it carries nothing. It lives here, not
/// beside the supersede command, so the session layer (replace's package
/// reader skips it) needs nothing from the CLI.
pub const CARRY_COMPLETE_KEY: &str = "koto/superseded-carry-complete";

/// What [`SessionBackend::list_checked`] found.
#[derive(Default)]
pub struct CheckedListing {
    /// The sessions whose header the listing read.
    pub sessions: Vec<SessionInfo>,
    /// The names listed without their header: a session only the bucket
    /// holds, or one whose local header can't be parsed. Reading the header
    /// says which session it is, or that there is none (a name can be left
    /// over with no state log).
    pub unread: Vec<String>,
}

/// Abstraction over where session artifacts are stored.
///
/// All backends produce a local filesystem path that agents can use
/// with file tools. Future backends (cloud, git) will implement this
/// trait alongside sync methods added when those features ship.
pub trait SessionBackend: Send + Sync {
    /// # Stability: Stage 1 — Frozen (Issue 19 / Decision 5)
    ///
    /// `create` is part of the four-method `SessionBackend` surface
    /// external Rust consumers import. Breaking changes — signature changes,
    /// removal, or rename — require a 6-week deprecation window per
    /// `docs/STABILITY.md`. Adding NEW methods to the trait is
    /// permitted in minor releases (additive-only policy).
    ///
    /// Create a new session directory. Returns the path.
    fn create(&self, id: &str) -> anyhow::Result<PathBuf>;

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; downstream consumers
    /// should not depend on this method's exact signature across
    /// minor releases. Additive evolution of the trait is permitted.
    ///
    /// Return the session directory path (no I/O, just path computation).
    fn session_dir(&self, id: &str) -> PathBuf;

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Check if a session exists (state file present, not just directory).
    fn exists(&self, id: &str) -> bool;

    /// How this store tells a program following it of its changes, for a
    /// caller that changes the store without going through this trait, such
    /// as one that renames a finished folder into place. Silent by default.
    fn home_wake(&self) -> crate::engine::home_wake::HomeWake {
        crate::engine::home_wake::HomeWake::silent()
    }

    /// [`SessionBackend::exists`] for a command that creates a session
    /// under `id` when it is absent (`koto init`, `koto session start`): a
    /// check that couldn't finish is an error ([`LookupFailed`] under the
    /// cloud backend), never "absent", since creating on it could put a
    /// second session beside one the bucket holds. A backend with nothing
    /// remote to ask answers as `exists` does.
    fn exists_checked(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.exists(id))
    }

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Remove all session artifacts. Idempotent on missing directories.
    /// Under the cloud backend the bucket's copy goes first, and this
    /// host's only once the bucket confirmed it ([`RemovalUnconfirmed`]).
    fn cleanup(&self, id: &str) -> anyhow::Result<()>;

    /// # Stability: Stage 1 — Frozen (Issue 19 / Decision 5)
    ///
    /// `list` is part of the four-method `SessionBackend` surface
    /// external Rust consumers import. Breaking changes require a 6-week
    /// deprecation window per `docs/STABILITY.md`.
    ///
    /// List all sessions with metadata extracted from state file headers.
    fn list(&self) -> anyhow::Result<Vec<SessionInfo>>;

    /// # Stability: additive-only
    ///
    /// [`list`](Self::list) for a caller that must not miss a session: it
    /// fails when any part of the store can't be listed, and names the
    /// sessions whose header the listing doesn't show, which `list` leaves
    /// out or returns with no metadata.
    ///
    /// The default is `list` with nothing unread.
    fn list_checked(&self) -> anyhow::Result<CheckedListing> {
        Ok(CheckedListing {
            sessions: self.list()?,
            unread: Vec::new(),
        })
    }

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Count session directories whose state file is present but whose header
    /// fails to parse. These sessions are silently excluded from [`list`], so
    /// surfacing them as a tally lets callers (e.g. the dashboard) report
    /// unreadable sessions instead of dropping them without a trace.
    ///
    /// The default implementation returns `0` for backends that cannot
    /// enumerate raw directories.
    ///
    /// [`list`]: SessionBackend::list
    fn count_unreadable(&self) -> usize {
        0
    }

    /// # Stability: additive-only
    ///
    /// The identity of this session store -- backend kind and canonical
    /// sessions directory -- recorded in a new session's origin record
    /// (`StateFileHeader.origin`) and compared by `koto init
    /// --attach-live`.
    ///
    /// The default returns `None` for backends with no stable identity;
    /// sessions they create carry no origin record, and `--attach-live`
    /// refuses them.
    fn store_identity(&self) -> Option<crate::engine::types::SessionStoreIdentity> {
        None
    }

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Append a header line to a new state file.
    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()>;

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Append an event to the state file.
    ///
    /// Fails, writing nothing, unless the log already exists and its first
    /// line is a header. Creating a session's log belongs to
    /// [`SessionBackend::init_state_file`]; an append that created one would
    /// leave a log no reader can parse (koto#236).
    fn append_event(&self, id: &str, payload: &EventPayload, timestamp: &str)
        -> anyhow::Result<()>;

    /// # Stability: additive-only
    ///
    /// `koto context add`'s three steps on `id`: read its header (as
    /// [`read_header`](Self::read_header) does, pull included), run
    /// `store_write`, then append `event` (as
    /// [`append_event`](Self::append_event) does). Each step runs only when
    /// the one before it succeeded, so a session with no header stores
    /// nothing.
    ///
    /// A backend with a state log on disk holds the log's append lock from
    /// before the header read to after the append, taking it once and
    /// passing it to each step, so no header rewrite or pull replaces the
    /// log in between and leaves the stored content with no event naming
    /// it. Its wait for the lock is bounded by
    /// [`LOG_REPLACE_LOCK_WAIT`](crate::engine::persistence::LOG_REPLACE_LOCK_WAIT)
    /// and runs out as
    /// [`StateLogBusy`](crate::engine::persistence::StateLogBusy), with
    /// nothing stored. The default runs the three steps in order with no
    /// lock across them.
    fn add_context_locked(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.read_header(id)?;
        store_write()?;
        self.append_event(id, event, timestamp)
    }

    /// Append a `context_read` that its reader already judged to be `id`'s
    /// own (the CLI's `read_log_target` answered `Session`: the read ran in
    /// `id`'s own tick) to `id`'s log. The CLI logs such a read only when
    /// the log has been quiet for a while or the spool wouldn't take it, and
    /// spools the others.
    ///
    /// [`SessionBackend::append_event`] on the cloud backend keeps a read
    /// made outside `id`'s own tick out of the log, in the read spool, since
    /// it can't tell an own read from another reader's; the reader can, so it
    /// says so here and the read goes into the log like any other event.
    /// Every other backend appends as `append_event` does.
    fn append_own_read(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.append_event(id, payload, timestamp)
    }

    /// # Stability: additive-only
    ///
    /// Append an event as [`append_event`](Self::append_event) does, with the
    /// records held for it: each goes into the log just before the event,
    /// with the time it was made. With none held this is `append_event`.
    ///
    /// The answer has the event's own result and says for each record whether
    /// it was written, dropped or failed. A record never keeps the event from
    /// being appended. This body drops every record, except in a debug build
    /// told to write them (`test_writes_held_records`): a backend that can
    /// write them safely has its own.
    fn append_event_with(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
        held: &[HeldRecord],
    ) -> AppendedWith {
        let append = |p: &EventPayload, t: &str| self.append_event(id, p, t);
        append_with(append, payload, timestamp, held, test_writes_held_records())
    }

    /// Atomically create a session's state file with the given header and
    /// initial events.
    ///
    /// Bundles the header line and all initial events into a single
    /// tempfile-then-rename operation. The rename is "fail if exists" so
    /// two racing callers on the same path cannot silently overwrite each
    /// other: exactly one wins and the other receives
    /// `SessionError::Collision`. Other I/O failures surface as
    /// `SessionError::Io` so callers can distinguish a racing spawn from
    /// a disk-full / permission / storage-layer error.
    ///
    /// A crash between the tempfile write and the rename leaves no
    /// partially-written state file at the target path. The tempfile
    /// itself may remain and is garbage-collected by a separate sweep.
    ///
    /// Implementations store the tempfile in the same directory as the
    /// target using the filename convention defined by
    /// `INIT_TMP_PREFIX` / `INIT_TMP_SUFFIX` in `session::local`. Sweep
    /// tooling that cleans up crashed initialisations relies on this
    /// convention.
    ///
    /// On Linux this uses `renameat2(RENAME_NOREPLACE)` for a single-
    /// syscall fail-if-exists check. On other Unixes it uses POSIX
    /// `link()` followed by `unlink()` of the tempfile.
    ///
    /// # Stability: Stage 1 — Frozen (Issue 19 / Decision 5)
    ///
    /// `init_state_file` is part of the four-method `SessionBackend`
    /// surface external Rust consumers import. Breaking changes — signature
    /// changes, removal, or rename — require a 6-week deprecation
    /// window per `docs/STABILITY.md`.
    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        initial_events: Vec<Event>,
    ) -> Result<(), SessionError>;

    /// # Stability: Stage 1 — Frozen (Issue 19 / Decision 5)
    ///
    /// `read_events` is part of the four-method `SessionBackend`
    /// surface external Rust consumers import. Breaking changes require a 6-week
    /// deprecation window per `docs/STABILITY.md`.
    ///
    /// Read all events from the state file.
    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)>;

    /// # Stability: additive-only
    ///
    /// Read all events from the local copy of the state file, without any
    /// remote sync first.
    ///
    /// For a backend with no remote half this is [`read_events`]. A
    /// backend that pulls before reading (`CloudBackend`) overrides it to
    /// read only the local file, so a caller holding a lock (the decider's
    /// per-session `decider.lock`) can read the log without a network round
    /// trip. A trial's `classifier-trial.lock` is another matter: `koto next`
    /// keeps it until the trial's records are handed over, and what it reads
    /// in between goes through [`read_events`].
    ///
    /// [`read_events`]: SessionBackend::read_events
    fn read_events_local(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        self.read_events(id)
    }

    /// # Stability: additive-only
    ///
    /// The compiled template the backend keeps for `id` away from this host,
    /// for a reader that can't read the file the log records: that path is
    /// one on the machine that created the session. The bytes always hash to
    /// `hash`, the one the session's header records.
    ///
    /// `None` when there is no copy to ask for: a backend with no remote half,
    /// or a run kept offline. Never a source of commands to run; see the override in
    /// `CloudBackend`.
    fn stored_template(&self, _id: &str, _hash: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Read just the header from the state file.
    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader>;

    /// # Stability: additive-only
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    ///
    /// Replace the state file's header with `f` applied to it, keeping the
    /// event log verbatim, and sync the result the way
    /// [`append_event`](Self::append_event) syncs an event.
    ///
    /// Every header rewrite in the CLI goes through here. A rewrite that
    /// wrote the local file directly would be undone on a backend that pulls
    /// before reading: the remote copy still carries the old header, and the
    /// next read restores it (koto#310). The two rewrites in
    /// `src/engine/claim.rs` (the assignment claim and the re-delegation
    /// epoch bump) take a state-file path and no backend; nothing outside
    /// tests reaches them today.
    ///
    /// The default rewrites the state file under
    /// [`session_dir`](Self::session_dir) in place (temp file, then rename)
    /// and then calls [`ensure_pushed`](Self::ensure_pushed), printing a
    /// warning to stderr if the push fails rather than failing the rewrite.
    /// A backend with no remote half gets a no-op push. A backend that syncs
    /// gets its rewrite pushed through its strict push, which is enough to
    /// keep the rewrite from being lost; it overrides this only to push the
    /// way its other writes do, as `CloudBackend` does.
    fn rewrite_header(
        &self,
        id: &str,
        f: &dyn Fn(StateFileHeader) -> StateFileHeader,
    ) -> anyhow::Result<()> {
        let path = self.session_dir(id).join(state_file_name(id));
        crate::engine::claim::rewrite_header_atomically(&path, f)?;
        if let Err(e) = self.ensure_pushed(id) {
            eprintln!("warning: session sync failed for state upload: {}", e);
        }
        Ok(())
    }

    /// Push any pending local state for `id` to durable remote storage
    /// and fail if the push cannot be confirmed.
    ///
    /// This exists so batch operations that must enforce "push parent
    /// before child mutation" ordering (see Decision 12 Q6 in the
    /// batch-child-spawning design) have a strict fail-fast probe. The
    /// default `append_event` path on `CloudBackend` treats S3 errors as
    /// warnings so single-writer workflows stay responsive when the
    /// network flaps; the retry-failed dispatcher cannot tolerate that
    /// laxity because a silently-dropped parent push lets child writes
    /// race ahead of a stale parent log on S3.
    ///
    /// # Semantics
    ///
    /// * `LocalBackend`: no-op. Returns `Ok(())` because the local
    ///   `append_event` write is already durable on the filesystem by
    ///   the time the caller reaches this method.
    /// * `CloudBackend`: performs a synchronous PUT of the local state
    ///   file to S3 and returns `Err(SessionError::Io)` /
    ///   `Err(SessionError::Other)` on any transport or non-success
    ///   response.
    ///
    /// Callers that do NOT care about cross-host ordering should
    /// continue to use `append_event`; this method is specifically for
    /// the narrow retry-failed / batch-resolve paths.
    ///
    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError>;

    /// Rename a session from `from` to `to`, updating the state file
    /// header to reflect the new identity.
    ///
    /// Renames the session directory, renames the state file within it,
    /// and rewrites the header's `workflow` field to `to` and
    /// `parent_workflow` to the parent derived from `to` (everything
    /// before the last `.` separator, or `None` if `to` contains no
    /// `.`).
    ///
    /// Returns `Err` if `from` doesn't exist or `to` already exists.
    ///
    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()>;

    /// # Stability: additive-only
    ///
    /// Whether the store's remote half holds nothing at all under `id`'s
    /// prefix, a migration marker included, asked by a checked listing of
    /// that prefix ending in `/` (so `x_r1` doesn't match `x_r10`). `Err`
    /// means the listing failed and nothing can be said. The local store is
    /// the caller's to check.
    ///
    /// The default, for a backend with no remote half, is `Ok(true)`.
    fn remote_prefix_free(&self, _id: &str) -> anyhow::Result<bool> {
        Ok(true)
    }

    /// # Stability: additive-only
    ///
    /// [`relocate`](Self::relocate) that fails rather than warns: the local
    /// session is renamed (with the header identity `relocate` writes), and
    /// a remote half gets a copy of every object under the new prefix,
    /// keeping the old ones, failing on any object it couldn't copy. The
    /// state log, whose object name embeds the session name, and a
    /// migration marker are not copied; the caller pushes the log under the
    /// new name with [`ensure_pushed`](Self::ensure_pushed).
    ///
    /// The default, for a backend with no remote half, is `relocate`.
    fn relocate_checked(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.relocate(from, to)
    }

    /// # Stability: additive-only
    ///
    /// Rename a session in the local store only, touching no remote copy:
    /// how a move that failed partway is undone, while the old remote
    /// prefix still holds everything. The header identity is written as
    /// `relocate` writes it; the caller restores the rest.
    ///
    /// The default, for a backend with no remote half, is `relocate`.
    fn relocate_local_only(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.relocate(from, to)
    }

    /// # Stability: additive-only
    ///
    /// Delete every object under `id`'s remote prefix except a migration
    /// marker, failing (after trying the rest) when the listing or any
    /// delete fails. The local copy is untouched.
    ///
    /// The default, for a backend with no remote half, does nothing.
    fn delete_remote_checked(&self, _id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// # Stability: additive-only
    ///
    /// What the store's remote half holds of `id`'s pin: the bucket check
    /// the removal guard makes before every delete
    /// ([`crate::session::pin::guard_removal`]). A fresh listing of the
    /// session's `ctx/koto/` objects, never a cached one, then a read of the
    /// pin object when it is there, or of the release record when there is
    /// none and `local_pin_id` names this host's pin, to tell whether that
    /// pin was released on another host.
    ///
    /// The default, for a backend with no remote half, is `NotApplicable`.
    fn bucket_pin(&self, _id: &str, _local_pin_id: Option<&str>) -> crate::session::pin::BucketPin {
        crate::session::pin::BucketPin::NotApplicable
    }

    /// # Stability: additive-only
    ///
    /// What the store's remote half holds beside `id` that the continues
    /// relation's check of a removal reads
    /// ([`crate::session::continues_bucket`]): the session's `ctx/koto/`
    /// listing, shared with [`SessionBackend::bucket_pin`] when the pin guard
    /// just made one (the pin and release keys and sizes, and the
    /// validated back-references its successors keep there), one delimiter
    /// listing of the session's prefix (a migration marker, the state
    /// object's ETag), and the same `ctx/koto/` listing under the session's
    /// `origin.store.prefix` when that differs.
    ///
    /// The default, for a backend with no remote half, is `None`.
    fn bucket_removal_facts(
        &self,
        _id: &str,
    ) -> Option<crate::session::continues_bucket::BucketRemovalFacts> {
        None
    }

    /// # Stability: additive-only
    ///
    /// The cloud backend this is, for the continues relation's bucket walk;
    /// `None` for a backend with no bucket.
    fn as_cloud(&self) -> Option<&cloud::CloudBackend> {
        None
    }

    /// # Stability: additive-only
    ///
    /// The command's [`Backend`] this is, for a write that takes one (the
    /// retry of an owed copy); `None` for any other implementation.
    fn as_backend(&self) -> Option<&Backend> {
        None
    }

    /// # Stability: additive-only
    ///
    /// Where `id`'s own copy lives, asked of the local copy alone with no
    /// request: its [`Home`], or [`Unlocated`] when no copy can be taken as
    /// its own.
    ///
    /// The default, for a backend with no remote half, is the caller's own
    /// workspace for every session.
    fn home_of(&self, _id: &str) -> Result<Home, Unlocated> {
        Ok(Home {
            prefix: String::new(),
            own_workspace: true,
            via: HomeSource::Caller,
        })
    }

    /// # Stability: additive-only
    ///
    /// After `old` moved to `new` for good (the same-name replace's
    /// move-aside, once every rename and push went through): carry the
    /// back-references `old`'s successors keep beside it to `new`, and take
    /// back the one `new`'s own relation named under its old name. Returns
    /// what wasn't carried or taken back, for the caller to report.
    ///
    /// The default, for a backend with no remote half, does nothing.
    fn repoint_after_move(&self, _old: &str, _new: &str) -> Vec<String> {
        Vec::new()
    }

    /// # Stability: additive-only
    ///
    /// Whether `id` is a migrated source: `koto session import` moved it to
    /// another workspace and left a migration marker under its prefix. Its
    /// pin is inert, since the moved copy holds it. Answered the way a write
    /// is checked: from this process's own listing, or a tick's check its
    /// local copy still matches, never from an answer another process lent.
    /// A check that can't be made answers `false`, so the pin keeps.
    ///
    /// The default, for a backend with no remote half, is `false`.
    fn is_migrated_source(&self, _id: &str) -> bool {
        false
    }

    /// Acquire a non-blocking advisory `flock(LOCK_EX | LOCK_NB)` on
    /// the session's state file.
    ///
    /// Intended for batch parents that must serialize concurrent tick
    /// calls (see Decision 12 in the batch-child-spawning design).
    /// Non-batch workflows never invoke this method -- the happy path
    /// is unchanged for them.
    ///
    /// # Semantics
    ///
    /// - On success, returns a [`SessionLock`] RAII guard. Dropping the
    ///   guard releases the lock. Process death releases the lock via
    ///   the kernel's `flock` semantics, so a crashed holder cannot
    ///   permanently strand the state file.
    /// - On contention, returns `SessionError::Locked { holder_pid }`
    ///   immediately -- this is a non-blocking acquisition, so callers
    ///   can surface a typed `ConcurrentTick` error without spinning.
    ///   `holder_pid` is best-effort; today it is always `None`.
    /// - If the state file does not yet exist, the method returns a
    ///   `SessionError::Io` with `ErrorKind::NotFound`. Callers are
    ///   expected to acquire the lock only after initialisation has
    ///   committed a state file.
    ///
    /// # Cloud backend
    ///
    /// `flock` is local-to-the-host. On `CloudBackend`, two processes
    /// running on different hosts both see the same remote state file
    /// in S3, but neither sees the other's file-descriptor lock.
    /// `lock_state_file` therefore only serializes intra-host
    /// contention under `CloudBackend`. Cross-host coordination is
    /// handled by the broader "push parent before child mutation"
    /// ordering described in the design's Decision 12 (Q6), not by
    /// this lock.
    ///
    /// # Not with an idempotent append on the same thread
    ///
    /// [`append_event_idempotent`](crate::engine::persistence::append_event_idempotent)
    /// takes a blocking `flock` on this same state file (then the sidecar
    /// append lock). `flock` locks belong to the open file, so a thread
    /// holding this guard that made an idempotent append to the same
    /// session would block on itself forever. Plain appends
    /// ([`append_event`](Self::append_event)) take only the sidecar lock and
    /// are safe under the guard. No production path makes that call today,
    /// and none may: debug builds record the holder in the guard and panic
    /// on the combination rather than hang.
    ///
    /// # Windows
    ///
    /// Not supported. koto targets Unix-like systems; on non-Unix
    /// targets this method returns a `SessionError::Other` describing
    /// the platform limitation.
    ///
    /// # Stability: additive-only (Issue 19 / Decision 5)
    ///
    /// Not part of the Stage 1 frozen four; signature evolution is
    /// permitted in minor releases.
    fn lock_state_file(&self, id: &str) -> Result<SessionLock, SessionError>;
}

/// Unified backend that dispatches to either `LocalBackend` or
/// `CloudBackend` depending on configuration.
///
/// This enum allows `build_backend()` to return a single concrete type
/// that implements both `SessionBackend` and `ContextStore`, regardless
/// of which backend is selected. One `Backend` is built per command, so the
/// size of the cloud variant costs nothing worth boxing it for.
#[allow(clippy::large_enum_variant)]
pub enum Backend {
    Local(LocalBackend),
    Cloud(cloud::CloudBackend),
}

impl Backend {
    /// Whether this backend supports cross-machine cloud sync.
    ///
    /// Delegates to `CloudBackend::is_cloud()` for the `Cloud` variant;
    /// always `false` for `Local`. Used to gate wording on new
    /// `template_source_dir` staleness surfaces (`koto status`, `koto
    /// init`'s collision path, `koto session list`) since a
    /// cloud-synced session can legitimately be resumed on a different
    /// machine than the one that recorded its `template_source_dir` --
    /// see `format_stale_template_source_note` in
    /// `crate::engine::template_source_status`.
    pub fn is_cloud(&self) -> bool {
        matches!(self, Backend::Cloud(_))
    }

    /// Start a tick of `id`: give it a new id, the window a cloud read made
    /// by its commands treats a session it already checked as fresh in
    /// (`sync_stamp`). The local backend asks no bucket and keeps none.
    pub fn begin_tick(&self, id: &str) {
        if let Backend::Cloud(b) = self {
            b.begin_tick(id);
        }
    }

    /// Pick the id [`Backend::begin_tick`] will write for a tick of `id`,
    /// writing nothing: the tick's reads use it before the tick is past its
    /// refusals and writes it.
    pub fn mint_tick(&self, id: &str) {
        if let Backend::Cloud(b) = self {
            b.mint_tick(id);
        }
    }

    /// Before a command writes or pushes `id` under the cloud backend: PUT
    /// the back-reference its continues relation calls for when one is owed
    /// (a relation recorded under the local backend, or by an earlier
    /// build, or under another name). A failure warns and keeps the
    /// relation out of the session's pushes. Under the local backend, the
    /// pointer beside its predecessor a failed write left owed
    /// ([`continued_by::ensure`]): one `stat` when nothing is owed.
    pub fn ensure_backref(&self, id: &str) {
        match self {
            Backend::Local(b) => continued_by::ensure(b.base_dir(), id),
            Backend::Cloud(b) => b.ensure_backref(id),
        }
    }

    /// Push the writes the commands of a tick on `id` deferred
    /// ([`batch`]); `koto next` calls it before it exits. The local backend
    /// has no remote half and nothing to push.
    pub fn flush_pending(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.flush_pending(id),
        }
    }

    /// Push what an earlier command left owed of `id` before this one
    /// writes ([`cloud::CloudBackend::settle_owed`]). The local backend owes
    /// nothing.
    pub fn settle_owed(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.settle_owed(id),
        }
    }

    /// Push the optional classes `id` owes, best effort
    /// ([`cloud::CloudBackend::settle_optional`]).
    pub fn settle_optional(&self, id: &str) {
        if let Backend::Cloud(b) = self {
            b.settle_optional(id);
        }
    }

    /// What the bucket hasn't confirmed of `id` ([`owed::owed`]), read from
    /// this host's files only. Always empty under the local backend.
    pub fn owed(&self, id: &str) -> Vec<owed::OwedObject> {
        match self {
            Backend::Local(_) => Vec::new(),
            Backend::Cloud(b) => owed::owed(&b.session_dir(id)),
        }
    }

    /// Whether another process pushes this process's writes to `id` (the
    /// tick that runs it, or a write window's flush). Never under the local
    /// backend.
    pub fn defers_to_another(&self, id: &str) -> bool {
        match self {
            Backend::Local(_) => false,
            Backend::Cloud(b) => b.defers_to_another(id),
        }
    }

    /// Close a write window on `id` (`koto session flush`): push the writes
    /// it deferred ([`batch`]) and say whether there were any. The local
    /// backend writes nothing it defers, so it has nothing to push.
    pub fn flush_window(&self, id: &str) -> anyhow::Result<bool> {
        match self {
            Backend::Local(_) => Ok(false),
            Backend::Cloud(b) => b.flush_window(id),
        }
    }

    /// Cut the unfinished last line off `id`'s log and leave its mark, for
    /// `koto session flush` and for the start of every `koto next`; `None` when
    /// it has none. The cloud backend looks at the bucket's copy first.
    pub fn cut_unfinished_line(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::engine::persistence::TailCut>> {
        match self {
            Backend::Local(b) => b.cut_unfinished_line(id),
            Backend::Cloud(b) => b.cut_unfinished_line(id),
        }
    }

    /// The local directory sessions are stored under.
    ///
    /// Both variants have one: `CloudBackend` keeps a `LocalBackend` for
    /// every filesystem operation and syncs on top of it. Maintenance verbs
    /// that address the store as a whole rather than one session -- `koto
    /// session recover` walking the migration quarantine -- need it under
    /// either backend, because the quarantine is written by the migration
    /// that runs for both.
    pub fn local_base_dir(&self) -> &std::path::Path {
        match self {
            Backend::Local(b) => b.base_dir(),
            Backend::Cloud(b) => b.local_base_dir(),
        }
    }

    /// Where this backend's run journal is written: the journal root of the
    /// local store it is, or, for the cloud backend, of the local store it
    /// keeps its copies in. `None` writes no journal. See `crate::telemetry`.
    pub(crate) fn journal_root(&self) -> Option<&std::path::Path> {
        match self {
            Backend::Local(b) => b.journal_root(),
            Backend::Cloud(b) => b.journal_root(),
        }
    }

    /// [`Backend::check_not_migrated`] for a command about to write `id`:
    /// the answer comes from a listing this process made, never one another
    /// process shared. Always `Ok` on the local backend.
    pub fn check_not_migrated_to_write(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.check_not_migrated_to_write(id),
        }
    }

    /// Refuse with [`SessionMigrated`] when `id` was imported into another
    /// workspace. Always `Ok` on the local backend, which has no remote
    /// copy to import from and makes no request.
    pub fn check_not_migrated(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.check_not_migrated(id),
        }
    }

    /// Refuse with [`Unlocated`] when koto can't tell which bucket copy is
    /// `id`'s own. Always `Ok` on the local backend, whose one store answers
    /// a name the same from every directory.
    pub fn check_located(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.check_located(id),
        }
    }

    /// [`Backend::check_located`] for a command that replaces one side of
    /// `id` with the other (`koto session resolve`): the same refusals, but
    /// a home under another directory's prefix is only confirmed to hold the
    /// session's own copy, never pulled. Always `Ok` on the local backend.
    pub fn check_located_to_replace(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(_) => Ok(()),
            Backend::Cloud(b) => b.check_located_to_replace(id),
        }
    }

    /// Read at most `bound` leading bytes of a key's LOCAL content, for
    /// bounded display (`crate::session_view`). Never a pull and never a
    /// remote request on either variant: a key with no local content is
    /// `Ok(None)`, whatever the remote holds. Refuses anything but a
    /// regular file, checked before the open (an `open` on a FIFO blocks
    /// before any handle check could run), and a path whose resolved
    /// parent leaves the session's `ctx/` directory.
    pub fn read_context_prefix(
        &self,
        session: &str,
        key: &str,
        bound: usize,
    ) -> anyhow::Result<Option<PrefixRead>> {
        match self {
            Backend::Local(b) => b.read_context_prefix(session, key, bound),
            Backend::Cloud(b) => b.read_context_prefix(session, key, bound),
        }
    }

    /// The local context manifest and, on the cloud backend, the remote
    /// one from the cached fetch its metadata paths already make (`None`
    /// on the local backend or when the fetch fails). One request at
    /// most, shared with the backend's own 5-second manifest cache.
    pub fn manifest_pair(&self, session: &str) -> (context::Manifest, Option<context::Manifest>) {
        match self {
            Backend::Local(b) => (b.read_manifest(session).unwrap_or_default(), None),
            Backend::Cloud(b) => b.manifest_pair(session),
        }
    }
}

/// Refuse to move session `from` while a background run of it is in
/// flight on this machine (PRD R24): its runner writes its result into the
/// session's directory and its processes hold the run's locks there, so a
/// move would leave the run behind. Undoing a failed move
/// (`relocate_local_only`) is never refused.
fn refuse_move_in_flight(backend: &Backend, from: &str) -> anyhow::Result<()> {
    #[cfg(unix)]
    if let Some(run_id) = crate::engine::background::run_in_flight(&backend.session_dir(from)) {
        anyhow::bail!(crate::engine::background::in_flight_refusal(from, &run_id));
    }
    #[cfg(not(unix))]
    let _ = (backend, from);
    Ok(())
}

/// Refuse a write to session `id` from this process when its header, as
/// this host holds it, records another session store
/// ([`store_context::check_session_dir`]). Called by the mutating methods
/// below that don't append; every append is checked in the append path.
fn refuse_store_mismatch(backend: &Backend, id: &str) -> anyhow::Result<()> {
    store_context::check_session_dir(&backend.session_dir(id), id)?;
    Ok(())
}

impl SessionBackend for Backend {
    fn home_wake(&self) -> crate::engine::home_wake::HomeWake {
        match self {
            Backend::Local(b) => b.home_wake(),
            Backend::Cloud(b) => b.home_wake(),
        }
    }

    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        match self {
            Backend::Local(b) => b.create(id),
            Backend::Cloud(b) => b.create(id),
        }
    }

    fn session_dir(&self, id: &str) -> PathBuf {
        match self {
            Backend::Local(b) => b.session_dir(id),
            Backend::Cloud(b) => b.session_dir(id),
        }
    }

    fn exists(&self, id: &str) -> bool {
        match self {
            Backend::Local(b) => b.exists(id),
            Backend::Cloud(b) => b.exists(id),
        }
    }

    fn exists_checked(&self, id: &str) -> anyhow::Result<bool> {
        match self {
            Backend::Local(b) => b.exists_checked(id),
            Backend::Cloud(b) => b.exists_checked(id),
        }
    }

    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        refuse_store_mismatch(self, id)?;
        match self {
            Backend::Local(b) => {
                // The pointer it left beside its predecessor goes first; the
                // cloud backend drops its bucket back-reference the same way.
                continued_by::drop_own(b.base_dir(), id);
                b.cleanup(id)
            }
            Backend::Cloud(b) => b.cleanup(id),
        }
    }

    fn list(&self) -> anyhow::Result<Vec<SessionInfo>> {
        match self {
            Backend::Local(b) => b.list(),
            Backend::Cloud(b) => b.list(),
        }
    }

    fn list_checked(&self) -> anyhow::Result<CheckedListing> {
        match self {
            Backend::Local(b) => b.list_checked(),
            Backend::Cloud(b) => b.list_checked(),
        }
    }

    fn count_unreadable(&self) -> usize {
        match self {
            Backend::Local(b) => b.count_unreadable(),
            Backend::Cloud(b) => b.count_unreadable(),
        }
    }

    fn store_identity(&self) -> Option<crate::engine::types::SessionStoreIdentity> {
        match self {
            Backend::Local(b) => b.store_identity(),
            Backend::Cloud(b) => b.store_identity(),
        }
    }

    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()> {
        match self {
            Backend::Local(b) => b.append_header(id, header),
            Backend::Cloud(b) => b.append_header(id, header),
        }
    }

    fn append_event(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        match self {
            Backend::Local(b) => b.append_event(id, payload, timestamp),
            Backend::Cloud(b) => b.append_event(id, payload, timestamp),
        }
    }

    fn append_own_read(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        match self {
            Backend::Local(b) => b.append_own_read(id, payload, timestamp),
            Backend::Cloud(b) => b.append_own_read(id, payload, timestamp),
        }
    }

    fn append_event_with(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
        held: &[HeldRecord],
    ) -> AppendedWith {
        match self {
            Backend::Local(b) => b.append_event_with(id, payload, timestamp, held),
            Backend::Cloud(b) => b.append_event_with(id, payload, timestamp, held),
        }
    }

    fn add_context_locked(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        refuse_store_mismatch(self, id)?;
        match self {
            Backend::Local(b) => b.add_context_locked(id, store_write, event, timestamp),
            Backend::Cloud(b) => b.add_context_locked(id, store_write, event, timestamp),
        }
    }

    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        match self {
            Backend::Local(b) => b.read_events(id),
            Backend::Cloud(b) => b.read_events(id),
        }
    }

    fn read_events_local(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        match self {
            Backend::Local(b) => b.read_events_local(id),
            Backend::Cloud(b) => b.read_events_local(id),
        }
    }

    fn stored_template(&self, id: &str, hash: &str) -> anyhow::Result<Option<Vec<u8>>> {
        match self {
            Backend::Local(b) => b.stored_template(id, hash),
            Backend::Cloud(b) => b.stored_template(id, hash),
        }
    }

    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        match self {
            Backend::Local(b) => b.read_header(id),
            Backend::Cloud(b) => b.read_header(id),
        }
    }

    fn rewrite_header(
        &self,
        id: &str,
        f: &dyn Fn(StateFileHeader) -> StateFileHeader,
    ) -> anyhow::Result<()> {
        refuse_store_mismatch(self, id)?;
        match self {
            Backend::Local(b) => b.rewrite_header(id, f),
            Backend::Cloud(b) => b.rewrite_header(id, f),
        }
    }

    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        initial_events: Vec<Event>,
    ) -> Result<(), SessionError> {
        match self {
            Backend::Local(b) => {
                b.init_state_file(id, header, initial_events)?;
                // Only after the state file landed, and only for the local
                // backend: a collided init leaves nothing behind, and a
                // cloud-backed session records no dispatch pointers.
                reports::make_dispatched_marker(b.base_dir(), id);
                Ok(())
            }
            Backend::Cloud(b) => b.init_state_file(id, header, initial_events),
        }
    }

    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        refuse_store_mismatch(self, from)?;
        refuse_move_in_flight(self, from)?;
        match self {
            Backend::Local(b) => {
                b.relocate(from, to)?;
                continued_by::after_rename(b.base_dir(), from, to);
                Ok(())
            }
            Backend::Cloud(b) => b.relocate(from, to),
        }
    }

    fn remote_prefix_free(&self, id: &str) -> anyhow::Result<bool> {
        match self {
            Backend::Local(b) => b.remote_prefix_free(id),
            Backend::Cloud(b) => b.remote_prefix_free(id),
        }
    }

    fn relocate_checked(&self, from: &str, to: &str) -> anyhow::Result<()> {
        refuse_store_mismatch(self, from)?;
        refuse_move_in_flight(self, from)?;
        match self {
            Backend::Local(b) => {
                b.relocate_checked(from, to)?;
                continued_by::after_rename(b.base_dir(), from, to);
                Ok(())
            }
            Backend::Cloud(b) => b.relocate_checked(from, to),
        }
    }

    fn relocate_local_only(&self, from: &str, to: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(b) => {
                b.relocate_local_only(from, to)?;
                continued_by::after_rename(b.base_dir(), from, to);
                Ok(())
            }
            Backend::Cloud(b) => b.relocate_local_only(from, to),
        }
    }

    fn bucket_pin(&self, id: &str, local_pin_id: Option<&str>) -> crate::session::pin::BucketPin {
        match self {
            Backend::Local(b) => b.bucket_pin(id, local_pin_id),
            Backend::Cloud(b) => b.bucket_pin(id, local_pin_id),
        }
    }

    fn is_migrated_source(&self, id: &str) -> bool {
        match self {
            Backend::Local(b) => b.is_migrated_source(id),
            Backend::Cloud(b) => b.is_migrated_source(id),
        }
    }

    fn bucket_removal_facts(
        &self,
        id: &str,
    ) -> Option<crate::session::continues_bucket::BucketRemovalFacts> {
        match self {
            Backend::Local(b) => b.bucket_removal_facts(id),
            Backend::Cloud(b) => b.bucket_removal_facts(id),
        }
    }

    fn as_backend(&self) -> Option<&Backend> {
        Some(self)
    }

    fn as_cloud(&self) -> Option<&cloud::CloudBackend> {
        match self {
            Backend::Local(_) => None,
            Backend::Cloud(b) => Some(b),
        }
    }

    fn home_of(&self, id: &str) -> Result<Home, Unlocated> {
        match self {
            Backend::Local(b) => b.home_of(id),
            Backend::Cloud(b) => b.home_of(id),
        }
    }

    fn repoint_after_move(&self, old: &str, new: &str) -> Vec<String> {
        match self {
            Backend::Local(b) => b.repoint_after_move(old, new),
            Backend::Cloud(b) => b.repoint_after_move(old, new),
        }
    }

    fn delete_remote_checked(&self, id: &str) -> anyhow::Result<()> {
        match self {
            Backend::Local(b) => b.delete_remote_checked(id),
            Backend::Cloud(b) => b.delete_remote_checked(id),
        }
    }

    fn lock_state_file(&self, id: &str) -> Result<SessionLock, SessionError> {
        match self {
            Backend::Local(b) => b.lock_state_file(id),
            Backend::Cloud(b) => b.lock_state_file(id),
        }
    }

    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError> {
        match self {
            Backend::Local(b) => b.ensure_pushed(id),
            Backend::Cloud(b) => b.ensure_pushed(id),
        }
    }
}

impl ContextStore for Backend {
    fn add(&self, session: &str, key: &str, content: &[u8]) -> anyhow::Result<()> {
        refuse_store_mismatch(self, session)?;
        match self {
            Backend::Local(b) => b.add(session, key, content),
            Backend::Cloud(b) => b.add(session, key, content),
        }
    }

    fn add_with_writer(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        refuse_store_mismatch(self, session)?;
        match self {
            Backend::Local(b) => b.add_with_writer(session, key, content, writer),
            Backend::Cloud(b) => b.add_with_writer(session, key, content, writer),
        }
    }

    fn add_confirmed(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        refuse_store_mismatch(self, session)?;
        match self {
            Backend::Local(b) => b.add_confirmed(session, key, content, writer),
            Backend::Cloud(b) => b.add_confirmed(session, key, content, writer),
        }
    }

    fn meta(&self, session: &str, key: &str) -> Option<context::KeyMeta> {
        match self {
            Backend::Local(b) => b.meta(session, key),
            Backend::Cloud(b) => b.meta(session, key),
        }
    }

    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        match self {
            Backend::Local(b) => b.get(session, key),
            Backend::Cloud(b) => b.get(session, key),
        }
    }

    fn get_local(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        match self {
            Backend::Local(b) => b.get_local(session, key),
            Backend::Cloud(b) => b.get_local(session, key),
        }
    }

    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        match self {
            Backend::Local(b) => b.ctx_exists(session, key),
            Backend::Cloud(b) => b.ctx_exists(session, key),
        }
    }

    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        refuse_store_mismatch(self, session)?;
        match self {
            Backend::Local(b) => b.remove(session, key),
            Backend::Cloud(b) => b.remove(session, key),
        }
    }

    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        match self {
            Backend::Local(b) => b.list_keys(session, prefix),
            Backend::Cloud(b) => b.list_keys(session, prefix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_event_with_reports_each_record_and_the_event() {
        let removed = |key: &str| EventPayload::ContextRemoved {
            key: key.to_string(),
            writer: None,
        };
        let held = ["one", "refused", "two"].map(|key| HeldRecord {
            payload: removed(key),
            timestamp: format!("time of {key}"),
            visit_seq: 2,
        });
        let run = |event: &str, write: bool| {
            let log = std::cell::RefCell::new(Vec::new());
            let append = |p: &EventPayload, t: &str| {
                let EventPayload::ContextRemoved { key, .. } = p else {
                    unreachable!()
                };
                log.borrow_mut().push((key.clone(), t.to_string()));
                anyhow::ensure!(key != "refused" && key != "bad event", "no room for {key}");
                Ok(())
            };
            let done = append_with(append, &removed(event), "now", &held, write);
            let outcomes: Vec<String> = done
                .held
                .iter()
                .map(|o| match o {
                    HeldOutcome::Failed(e) => e.to_string(),
                    other => format!("{other:?}"),
                })
                .collect();
            let event = done.event.map_err(|e| e.to_string());
            (event, outcomes, log.into_inner())
        };
        let entry = |key: &str, time: &str| (key.to_string(), time.to_string());
        for (event, result) in [
            ("event", Ok(())),
            ("bad event", Err("no room for bad event".to_string())),
        ] {
            let (got, outcomes, log) = run(event, true);
            assert_eq!(got, result);
            assert_eq!(outcomes, ["Written", "no room for refused", "Written"]);
            let mut expected = ["one", "refused", "two"]
                .map(|key| entry(key, &format!("time of {key}")))
                .to_vec();
            expected.push(entry(event, "now"));
            assert_eq!(log, expected);

            let (got, outcomes, log) = run(event, false);
            assert_eq!(got, result);
            assert_eq!(outcomes, ["Dropped"; 3]);
            assert_eq!(log, [entry(event, "now")]);
        }
    }

    /// A name that isn't a session's gives a path in the sessions folder
    /// that no file call takes, never one outside it.
    #[test]
    fn a_name_that_isnt_a_sessions_leads_nowhere() {
        let base = tempfile::TempDir::new().unwrap();
        for bad in [
            "", ".", "..", "/etc", "../up", "a/b", ".hidden", "a b", "1a",
        ] {
            assert_eq!(validate::check_session_name(bad).unwrap_err().name, bad);
            let dir = validate::session_folder(base.path(), bad);
            assert!(
                dir.starts_with(base.path()) && dir != base.path(),
                "{bad:?}"
            );
            let file = state_file_name(bad);
            for path in [&dir, &dir.join(&file), &base.path().join("n").join(&file)] {
                assert!(std::fs::metadata(path).is_err(), "{bad:?}");
                assert!(std::fs::create_dir_all(path).is_err(), "{bad:?}");
                assert!(std::fs::write(path, b"x").is_err(), "{bad:?}");
            }
        }
        for good in ["n", "parent.child", "root~1", "N_r1", "a-b"] {
            assert!(validate::check_session_name(good).is_ok());
            assert_eq!(
                validate::session_folder(base.path(), good),
                base.path().join(good)
            );
        }
    }

    #[test]
    fn session_migrated_message_leads_with_its_code_and_names_the_target() {
        let err = SessionMigrated {
            name: "coord".to_string(),
            target: "coord".to_string(),
            workspace: "/srv/ws-b".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "session_migrated: session 'coord' was migrated to 'coord' in /srv/ws-b; \
             continue it there"
        );
        // Through anyhow, as the backend returns it, the type survives for
        // callers that pick an exit code by it.
        let wrapped = anyhow::Error::new(err.clone());
        assert_eq!(wrapped.downcast_ref::<SessionMigrated>(), Some(&err));
    }

    /// A move of a session whose run holds its locks is refused, naming the
    /// run; once the locks are free it is not (PRD R24).
    #[cfg(unix)]
    #[test]
    fn relocate_refuses_while_a_background_run_is_in_flight() {
        use std::os::fd::AsRawFd;
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = Backend::Local(LocalBackend::with_base_dir(tmp.path().to_path_buf()));
        let run_dir = backend.session_dir("s").join("runs").join("r1");
        std::fs::create_dir_all(&run_dir).unwrap();
        let lock = std::fs::File::create(run_dir.join("run.lock")).unwrap();
        // SAFETY: flock on a descriptor this test owns.
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        for result in [
            backend.relocate("s", "t"),
            backend.relocate_checked("s", "t"),
        ] {
            let message = result.unwrap_err().to_string();
            assert!(
                message.starts_with("background_run_in_flight:") && message.contains("'r1'"),
                "{message}"
            );
        }
        drop(lock);
        assert!(refuse_move_in_flight(&backend, "s").is_ok());
    }

    #[test]
    fn local_backend_is_not_cloud() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = Backend::Local(LocalBackend::with_base_dir(tmp.path().to_path_buf()));
        assert!(!backend.is_cloud());
    }

    #[test]
    fn cloud_backend_is_cloud() {
        // A dummy bucket pointing at a non-routable endpoint is enough
        // to exercise the discriminant -- no S3 call happens here.
        let tmp = tempfile::TempDir::new().unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let region = s3::Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: "http://192.0.2.1:19000".to_string(), // RFC 5737 TEST-NET
        };
        let credentials =
            s3::creds::Credentials::new(Some("test-key"), Some("test-secret"), None, None, None)
                .unwrap();
        let bucket = s3::Bucket::new("test-bucket", region, credentials).unwrap();
        let cloud_backend =
            cloud::CloudBackend::with_parts(local, bucket, "test-prefix".to_string());
        let backend = Backend::Cloud(cloud_backend);
        assert!(backend.is_cloud());
    }
}
