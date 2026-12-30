//! Cloud-backed session storage using S3-compatible object storage.
//!
//! `CloudBackend` wraps `LocalBackend` so all filesystem operations happen
//! locally first (fast, works offline). After each mutating operation it
//! syncs the affected files to S3. S3 failures are non-fatal: the local
//! operation succeeds and a warning is printed to stderr.
//!
//! Context sync is per-key incremental: only the changed content file and
//! an updated manifest are transferred on each `add`/`remove`. A short TTL
//! cache on the remote manifest reduces redundant S3 GETs during rapid
//! sequential calls.
//!
//! The exception is a write a `koto next` tick's command makes to the tick's
//! own session: it goes to the local copy and a pending-writes journal, and
//! the tick flushes the whole batch once (see `crate::session::batch` and
//! [`CloudBackend::flush_pending`]). A write made inside a caller's write
//! window joins the same journal, and `koto session flush` pushes it
//! ([`CloudBackend::flush_window`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::session::gated::{is_cut_off, GatedBucket};
use crate::session::replace::cloud::AttemptRule;
use anyhow::Context;
use s3::creds::Credentials;
use s3::error::S3Error;
use s3::{Bucket, Region};

use crate::config::CloudConfig;
use crate::engine::atomic_fs::StagedFile;
use crate::engine::persistence::{whole_lines, AppendFailed, LogLeft, WholeLines};
use crate::engine::reentrancy;
use crate::session::batch::{self, BatchLock, Journal, Pending};
use crate::session::context::{is_host_local_key, is_pin_record_key, ContextStore};
use crate::session::context_event::{refused_before_append, ContextEventFailed};
use crate::session::id_check::session_id_changed;
use crate::session::local::{repo_id, LocalBackend};
use crate::session::name_index;
use crate::session::object_names;
use crate::session::owed::{self, OwedClass};
use crate::session::state_log;
use crate::session::store_context::{note_own_write, push_older_writes, take_back_own_write};
use crate::session::sync::{self, ManifestCache};
use crate::session::sync_stamp::{
    self, clear_summary_owed, mark_summary_owed, summary_owed, Stamp,
};
use crate::session::validate::{check_session_name, session_part, shown_name};
use crate::session::{
    state_file_name, CheckedListing, Fallback, Home, HomeSource, LookupFailed, LookupFailedReason,
    LookupIndex, ObjectsNotMoved, RemovalReason, RemovalUnconfirmed, SessionBackend, SessionError,
    SessionInfo, SessionLock, SessionMigrated, Unlocated, UnlocatedReason,
};

/// File name of the marker `koto session import` leaves beside a source
/// session's remote objects. Only `koto session prune --migrated-from`
/// deletes one, together with everything else under the source session's
/// prefix and only after the rest is gone (see
/// [`CloudBackend::delete_migrated_source`]).
pub(crate) const MIGRATED_MARKER: &str = "migrated.json";

/// File name of the compiled template a cloud session's init pushes beside
/// its state file, for `koto session import --trust-template`.
pub(crate) const TEMPLATE_OBJECT: &str = "template.json";

/// Whether `bytes` may be uploaded as the compiled template the session's
/// log records with `template_hash`: they hash to it and parse as a compiled
/// template. Both checks are needed because the log supplies the path to read
/// and the hash together. The reason names neither the bytes nor the parser's
/// own message, which can quote the file's content.
pub(crate) fn template_bytes_usable(bytes: &[u8], template_hash: &str) -> Result<(), String> {
    if crate::cache::sha256_hex(bytes) != template_hash {
        return Err("it doesn't match the session's template_hash".to_string());
    }
    if serde_json::from_slice::<crate::template::types::CompiledTemplate>(bytes).is_err() {
        return Err("it does not parse as a compiled template".to_string());
    }
    Ok(())
}

/// File name of the object that says a session's host holds writes the
/// bucket lacks: a batch of deferred writes is open
/// ([`crate::session::batch`]). Written with the batch's first write and
/// deleted by the flush that closes it, so `koto session import` can refuse
/// a source a stopped tick left mid-batch instead of carrying a copy without
/// those writes.
pub(crate) const BATCH_MARKER: &str = "batch-open.json";

/// Nanoseconds since the Unix epoch, which sets one writer's batch-open
/// marker apart from another's ([`CloudBackend::clear_unopened_batch`]
/// deletes only a marker whose bytes it wrote).
/// Whether this process sends no request for session `id`: `koto
/// --offline`, or `--allow-store-mismatch` on a session of another store
/// ([`crate::session::store_context::offline_for`]). Its writes are kept on
/// this host and owed, for the next command without the flag to push.
fn offline(id: &str) -> bool {
    crate::session::store_context::offline_for(id)
}

fn marker_nonce() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
        .to_string()
}

/// Per-child outcome emitted by [`CloudBackend::reconcile_child`].
///
/// Each variant corresponds to a concrete action or a refusal, and is
/// serialized into the JSON response body produced by `koto session
/// resolve --children`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum ChildResolution {
    /// Local and remote were identical. No action taken.
    Identical,
    /// Remote bytes extended local via the strict-prefix rule; local
    /// was updated (or the explicit `accept-remote` policy was used).
    AcceptedRemote,
    /// Local bytes extended remote via the strict-prefix rule; remote
    /// was updated (or the explicit `accept-local` policy was used).
    AcceptedLocal,
    /// The `skip` policy was applied — neither side was touched.
    Skipped,
    /// Strict-prefix classification saw divergence on both sides. A
    /// per-child `koto session resolve <child>` is required.
    Conflict,
    /// An I/O or network failure prevented reconciliation for this
    /// child. Other children still process.
    Errored {
        /// Human-readable error describing why this child could not be
        /// reconciled.
        message: String,
    },
}

/// What [`CloudBackend::remote_copy_check`] found in the bucket's copy of a
/// session, set against the local one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCopy {
    /// No remote copy, or one that is no newer than the local copy.
    Safe,
    /// The remote copy is ahead of the local one or diverged from it; the
    /// string says which.
    NotSafe(String),
    /// The check couldn't be made: the local log or a version file couldn't
    /// be read, or a version file didn't parse. The string says which.
    Unreadable(String),
    /// The listing of the session's prefix failed (`unreachable`) or came
    /// back unparseable, so the bucket couldn't be checked for anything, a
    /// pin included. The string says what failed.
    Unlisted(crate::session::pin::BucketError, String),
}

/// How a failed listing reads to the pin guard: a body koto couldn't parse
/// is `unparseable`, anything else `unreachable`.
pub(crate) fn listing_error(e: &S3Error) -> crate::session::pin::BucketError {
    use crate::session::pin::BucketError;
    match e {
        S3Error::SerdeXml(_) | S3Error::Utf8(_) | S3Error::FromUtf8(_) => BucketError::Unparseable,
        _ => BucketError::Unreachable,
    }
}

/// A migrated source copy, as [`CloudBackend::migrated_source_copy`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCopy {
    /// The objects under the copy's prefix that its removal deletes, the
    /// marker included: every one but the back-references its successors
    /// keep beside it, which are theirs.
    pub objects: usize,
    /// Its log's event lines, verbatim; none when it has no state file.
    pub events: Vec<String>,
    /// Its log header's session id, when it has a state file that records
    /// one.
    pub session_id: Option<String>,
}

/// What a migration marker's target holds, as
/// [`CloudBackend::marker_target_status`] finds it in the bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetStatus {
    /// The target carries a marker of its own: it moved on again.
    Migrated,
    /// The target's state file header names the marker's session id, and
    /// its whole log reads with no error and begins with every event of the
    /// source's log, unchanged.
    Present,
    /// A state file is there, but its header names another session id (a
    /// later session under the same name).
    Replaced(String),
    /// No state file under the target's prefix.
    Absent,
    /// The header names the marker's session id, but the copy can't be shown
    /// complete: the target's log doesn't read to the end, ends before the
    /// source's, holds a different event at some seq the source's reaches,
    /// or the source copy can't be listed or its log can't be read. The
    /// string says which.
    Unverified(String),
    /// The listing or the read failed, or the header couldn't be read; the
    /// string says which.
    Unknown(String),
}

impl TargetStatus {
    /// The word the prune prints for this status.
    pub fn as_str(&self) -> &'static str {
        match self {
            TargetStatus::Migrated => "migrated",
            TargetStatus::Present => "present",
            TargetStatus::Replaced(_) => "replaced",
            TargetStatus::Absent => "absent",
            TargetStatus::Unverified(_) => "unverified",
            TargetStatus::Unknown(_) => "unknown",
        }
    }
}

/// The bucket-level index of aimed records (koto#841). Each reversal,
/// answer and pass-up gets a pointer,
/// `koto-aimed/<target session id>/<holder's prefix>/<holder>/<record id>`,
/// with an empty body, written create-only before the record itself, so a
/// read that needs the records aimed at one target lists that target's
/// pointers instead of every session's `koto/aimed/` area.
pub(crate) const AIMED_INDEX_ROOT: &str = "koto-aimed/";

/// Written once a backfill has given every aimed record in the bucket its
/// pointer. Until it exists a reader can't trust that a target with no
/// pointer has no records, and sweeps as before.
pub(crate) const AIMED_INDEX_COMPLETE: &str = "koto-aimed/_complete";

/// How many listings and pointer writes [`CloudBackend::backfill_aimed_index`]
/// keeps in flight.
const BACKFILL_WORKERS: usize = 64;

/// What [`CloudBackend::backfill_aimed_index`] found and wrote.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct AimedBackfill {
    /// Workspace prefixes listed.
    pub workspaces: usize,
    /// Aimed records found.
    pub records: usize,
    /// Pointers this run wrote; the rest were already there.
    pub written: usize,
}

/// The index pointer of decision `key`, held by the session whose bucket
/// prefix is `session_prefix` (`<workspace>/<name>/`), when `key` is an
/// aimed record, `koto/aimed/<target>/<record>`: see [`AIMED_INDEX_ROOT`].
fn aimed_pointer(session_prefix: &str, key: &str) -> Option<String> {
    let (target, record) = key.strip_prefix("koto/aimed/")?.split_once('/')?;
    if target.is_empty() || record.is_empty() || record.contains('/') {
        return None;
    }
    Some(format!(
        "{AIMED_INDEX_ROOT}{target}/{session_prefix}{record}"
    ))
}

/// Whether `prefix` has the shape of a workspace prefix koto derives: 16
/// lowercase hex digits. A marker's `target.prefix` comes from the bucket,
/// so it is checked before any key is built from it.
pub(crate) fn is_workspace_prefix(prefix: &str) -> bool {
    prefix.len() == 16
        && prefix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// How many listings [`CloudBackend::held_elsewhere`] has in flight at once,
/// each on its own thread and connection.
///
/// A probe of a name that exists nowhere asks every other workspace prefix,
/// so its time is about ceil(N/64) round trips for N prefixes: a few for a
/// bucket of hundreds, where asking them in turn took minutes (koto#526).
/// What it costs is up to 64 listings in flight, each on its own request
/// thread and connection (rust-s3 opens one per request), plus the requests
/// koto stopped waiting for that haven't ended yet ([`bounded_ask`]). Both
/// together are capped at [`LOOKUP_LIVE_REQUESTS`], so even a bucket whose
/// every connect hangs holds at most 128 sockets, well under a process's
/// usual descriptor limit (256 soft on macOS), and stays under the
/// per-client connection limits of S3-compatible endpoints; a throttle it
/// does meet is asked again ([`list_retrying`]).
///
/// [`in_parallel`] uses 8 for a flush, which writes: each request carries a
/// body, runs on every tick, and sits in front of the command's own work.
/// This one is many tiny reads whose round trips are the whole cost, made
/// only for a name with no copy on this host, so it runs wider.
const HELD_ELSEWHERE_FANOUT: usize = 64;

/// How many times [`list_retrying`] asks for a listing the bucket throttled
/// or failed to answer, the first included. Each ask is one request plus
/// rust-s3's own retries of it, a second apart: one retry by default, none
/// in a process that called `s3::set_retries(0)`, as `koto dashboard` does.
///
/// A lookup's ask is bounded end to end ([`bounded_ask`]), so there
/// rust-s3's own retry only follows a failure that comes back quickly; a
/// request that stalls is asked again by koto instead.
const LIST_ATTEMPTS: u32 = 3;

/// [`list_retrying`]'s wait before its second ask, doubled before each ask
/// after that.
const LIST_BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a lookup's sweep of the other workspace prefixes
/// ([`CloudBackend::sweep`]) may take before koto prints
/// [`SLOW_SWEEP_HINT`] on stderr. A sweep costs about one round trip per
/// [`HELD_ELSEWHERE_FANOUT`] prefixes, so a few seconds means a bucket of
/// many hundreds of prefixes or a slow network, where indexing the
/// bucket's older sessions would let lookups skip it (koto#597).
const SLOW_SWEEP_HINT_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// The hint a slow sweep prints. Fixed text: it names no session, prefix
/// or anything else read from the bucket.
const SLOW_SWEEP_HINT: &str = "hint: cloud sync: looking this session up listed every \
     workspace prefix in the bucket; `koto session index audit` indexes the bucket's older \
     sessions so lookups can be answered from the name index instead";

/// What a failed lookup on an undeclared bucket adds to its message
/// (koto#675). There a name no session has needs the bucket's top-level
/// listing and a listing of every workspace prefix, which on a bucket of
/// many prefixes can't finish inside [`LOOKUP_DEADLINE`] however often it
/// is asked; a declared index answers the same lookup in a few requests.
/// Fixed text: it names nothing read from the bucket.
const UNDECLARED_LOOKUP_REMEDY: &str = ". This bucket's name index isn't declared \
     complete, so looking up a name no session has lists every workspace prefix in the \
     bucket; once an operator runs `koto session index audit` and then \
     `koto session index declare`, the lookup reads the index instead and needs a few \
     requests";

/// The request timeout of every request koto makes to the bucket, except a
/// lookup's and the probe path's reads ([`PROBE_DEADLINE`]), which use
/// [`LOOKUP_REQUEST_TIMEOUT`]. It is rust-s3's own
/// default, set here so a crate upgrade can't move it under
/// [`list_retrying`]'s retry policy.
pub(crate) const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long koto waits for each ask of a lookup ([`CloudBackend::held_elsewhere`]):
/// the own-prefix probe, the index listing, the declaration read, the
/// top-level listing and every `<prefix>/<id>/` listing. Each is a small
/// read, so one that hasn't answered in this long has stalled, and koto
/// stops waiting for it and asks again on a fresh connection. No ask waits
/// past the lookup's [`LOOKUP_DEADLINE`], which is shorter, so in a lookup
/// this is the transport's bound more than koto's ([`LookupRun::wait`]).
///
/// The wait is koto's own ([`bounded_ask`]) and covers the whole ask: name
/// resolution, connect, the request, the reply and rust-s3's own retry.
/// rust-s3 hands the transport only a timeout that starts once the
/// connection is up, so connect could take 30 s and name resolution had no
/// bound at all (koto#635). It is still set on the lookup's bucket
/// ([`lookup_bucket`]), so a read koto stopped waiting for ends by itself.
/// Under [`REQUEST_TIMEOUT`] the transport's own 30 s read timeout dropped
/// a stalled reply first, and the six requests a listing can make took
/// about three minutes before it failed (koto#634); here a listing's three
/// asks would take about 31 s, and the deadline cuts them shorter.
const LOOKUP_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The end-to-end deadline of a missing name's lookup
/// ([`CloudBackend::check_located`]), counted from its first request: the
/// own-prefix probe ([`CloudBackend::located_probe`]), the index,
/// declaration and top-level reads, and every confirming or sweeping
/// listing ([`CloudBackend::held_elsewhere`]) (koto#597).
///
/// Each ask waits at most the time left ([`LookupRun::wait`]), no ask
/// starts once it is spent, and a prefix not asked by then is recorded as
/// such ([`PrefixesUnanswered`]). A lookup that hasn't answered by then
/// refuses with [`LookupFailed`], never not-found; a hit confirmed before
/// it still wins. A bucket of a few thousand workspace prefixes can't be
/// swept inside a bound callers can wait for, so past this the reply is
/// "can't tell" rather than an exact answer that arrives minutes later.
/// 6 s covers a declared bucket's three requests and an own-prefix probe
/// throttled through all three of its asks (about 3.75 s), and a sweep of a
/// few hundred prefixes at a normal round trip.
const LOOKUP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(6);

/// The most lookup request threads alive at once in this process, in
/// flight and abandoned together ([`bounded_ask`]): twice
/// [`HELD_ELSEWHERE_FANOUT`]. A request koto stopped waiting for keeps its
/// socket until the transport's own timeouts end it, up to about a minute;
/// with every connect hanging, 64 workers asking three times each would
/// hold around 200 sockets, near the 256 soft descriptor limit on macOS.
const LOOKUP_LIVE_REQUESTS: usize = 2 * HELD_ELSEWHERE_FANOUT;

/// The process-wide count of live lookup request threads, capped at
/// [`LOOKUP_LIVE_REQUESTS`].
static LOOKUP_SLOTS: RequestSlots = RequestSlots::new(LOOKUP_LIVE_REQUESTS);

/// How long one of the probe path's reads may take, counted from its first
/// request (koto#605): the listing of a session's prefix
/// ([`CloudBackend::probe`]), the listings that locate a session recording
/// no prefix ([`CloudBackend::locate`]) and the HEAD of a session's state
/// object ([`CloudBackend::s3_session_exists`]).
///
/// Each is one ask ([`bounded_ask`]) of at most [`LOOKUP_REQUEST_TIMEOUT`],
/// with no koto retry, so the deadline is one full ask. On the sync bucket
/// a reply that never came held the command for about a minute: rust-s3's
/// retry a second later, after two 30 s read timeouts. Here a stalled
/// bucket costs a command about 10 s per session it probes; a failed
/// listing isn't asked again in the process.
const PROBE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The most probe request threads alive at once in this process, in flight
/// and abandoned together ([`bounded_ask`]). One koto stopped waiting for
/// ends within about 21 s (two 10 s transport timeouts and rust-s3's retry
/// between them), so a command probing session after session on a stalled
/// bucket holds a few. The fleet read looks up places side by side
/// ([`CloudBackend::home_within`]) and can hold them all; a lookup that gets
/// no slot in its time fails. Kept apart from [`LOOKUP_SLOTS`], so a sweep's
/// abandoned requests never starve a probe, nor a probe a sweep.
const PROBE_LIVE_REQUESTS: usize = 16;

/// The process-wide count of live probe request threads, capped at
/// [`PROBE_LIVE_REQUESTS`].
static PROBE_SLOTS: RequestSlots = RequestSlots::new(PROBE_LIVE_REQUESTS);

/// The folder beside a workspace's sessions that holds the object
/// [`CloudBackend::probe_conditional_puts`] writes. The object can outlive
/// the probe, so a listing can hold this name, and [`left_out`] doesn't warn
/// about it.
const PROBE_FOLDER: &str = ".koto-probe";

/// Where a source holds its replace attempts' records, under its own prefix.
pub(crate) const REPLACE_RECORD_AREA: &str = "replace/";

/// How much of a state object a delete reads to compare its header's
/// `session_id`: a header line is far shorter.
const DELETE_HEADER_BYTES: u64 = 64 * 1024;

/// How many conditional PUTs one push of a state file
/// ([`CloudBackend::put_state_stamped`]) sends, the first included, before a
/// copy that changes under every one of them leaves the push owed.
///
/// A judgment, not a measured figure. A process on this host that reads the
/// log after this push did holds all of its events, so when that process
/// wins the race this push is done; only a push that read the log earlier
/// can cost it another try, and few of those are ever under way at once.
/// Each lost try is a refused PUT, rust-s3's own repeat of it a second
/// later and a GET, so four lost tries take about four seconds and twelve
/// round trips. A flush of a batch holds the session's batch and version
/// locks for that long.
const STATE_PUT_TRIES: usize = 4;

/// How many times a forced push of a state file
/// ([`CloudBackend::put_state_over`]) reads the bucket's copy and PUTs on
/// its ETag, the first included, before it refuses a copy that keeps
/// changing under it. Each try is a GET and a conditional PUT, plus
/// rust-s3's own retry of a refused one a second later. A copy that changed
/// once (a flush that landed while the resolve ran) is written over on the
/// second try; one that changes on every try is being written by a live
/// host, which a resolve shouldn't race.
const FORCED_PUT_TRIES: usize = 3;

/// A delete of a session's bucket copy, resolved from its local copy before
/// that goes ([`CloudBackend::delete_target`]).
struct DeleteTarget {
    /// `<home>/<id>/`.
    prefix: String,
    /// The `session_id` the local header records.
    session_id: Option<String>,
}

/// The keys under `prefix` a delete of the session removes: all but its
/// migration marker, the back-references its successors keep beside it, the
/// records of replace attempts on it (each goes only by the deletion rule,
/// [`crate::session::replace::cloud::sweep_attempts`]), and, when the session
/// was replaced, its tombstone: the state object at `state` and
/// `ctx/koto/packs/replaced`, kept for good (DESIGN-session-replace.md,
/// Decision 1).
fn deletable_keys<'a>(
    prefix: &str,
    state: &str,
    pages: &'a [s3::serde_types::ListBucketResult],
) -> Vec<&'a str> {
    let listed = || pages.iter().flat_map(|page| page.contents.iter());
    let marker = format!("{prefix}ctx/{}", crate::decisions::REPLACED_MARKER);
    let replaced = listed().any(|obj| obj.key == marker);
    listed()
        .map(|obj| obj.key.as_str())
        .filter(|key| !kept_on_delete(prefix, state, replaced, key))
        .collect()
}

/// Whether a delete of the session at `prefix`, whose state object is
/// `state`, leaves `key` in the bucket ([`deletable_keys`]). `replaced`
/// says the session was sealed by a replace, so its tombstone stays.
pub(crate) fn kept_on_delete(prefix: &str, state: &str, replaced: bool, key: &str) -> bool {
    let marker = format!("{prefix}ctx/{}", crate::decisions::REPLACED_MARKER);
    is_migration_marker(prefix, key)
        || crate::session::continues_bucket::in_backref_area(prefix, key)
        || key.starts_with(&format!("{prefix}{REPLACE_RECORD_AREA}"))
        || (replaced && (key == marker || key == state))
}

/// Whether `line` is the header of a replace's successor before its release.
fn is_pending_header(line: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(line).is_ok_and(|h| {
        h["schema_version"].as_u64()
            == Some(u64::from(crate::engine::types::PENDING_SCHEMA_VERSION))
    })
}

/// A delete refused because the bucket's copy under the session's home
/// isn't the session's own: its state object carries another
/// `session_id`, or there is none to compare. Or the copy belongs to a
/// `koto session replace` that hasn't finished, and may be the only one the
/// re-run can finish from. Neither copy is removed; `koto session prune`
/// reports the session as skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyNotOwn {
    /// The session being removed.
    pub session: String,
    /// The session prefix the copy is under.
    pub prefix: String,
    /// The `session_id` the copy carries; `None` when it has no state
    /// object or no readable id.
    pub found: Option<String>,
    /// The copy is a replace's successor before its release, or a source
    /// sealed by one whose successor isn't released yet.
    pub replacing: bool,
}

impl std::fmt::Display for CopyNotOwn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.replacing {
            return write!(
                f,
                "a replace that takes in '{}' hasn't finished, so the bucket's copy under {} was \
                 left as it is; run the replace again to finish it",
                self.session, self.prefix
            );
        }
        match &self.found {
            Some(id) => write!(
                f,
                "the bucket's copy under {} is another session's (session_id {}), so neither \
                 copy of '{}' was removed",
                self.prefix, id, self.session
            ),
            None => write!(
                f,
                "the bucket's copy under {} has no state object naming this session, so \
                 neither copy of '{}' was removed",
                self.prefix, self.session
            ),
        }
    }
}

impl std::error::Error for CopyNotOwn {}

/// S3-backed session storage that delegates to `LocalBackend` for all
/// filesystem operations and syncs state to an S3-compatible bucket.
///
/// Context operations use per-key incremental sync via the helpers in
/// `sync.rs`. A `ManifestCache` avoids redundant remote manifest GETs
/// when multiple operations happen within a short window.
pub struct CloudBackend {
    local: LocalBackend,
    bucket: GatedBucket,
    prefix: String,
    manifest_cache: ManifestCache,
    /// Per-process answers of [`CloudBackend::check_not_migrated`], by
    /// session id: `Some` when the session carries a migration marker.
    /// A command reads a session's state many times; the marker costs one
    /// request per session per process.
    /// Each answer is kept with whether a listing this process made (or a
    /// tick check its local copy still matches) confirmed it, rather than a
    /// read borrowing it (koto#439); a write asks again for a borrowed one.
    /// Each session has a lock of its own, held while its request runs:
    /// threads asking for one session make one request between them, and
    /// threads asking for different sessions don't wait for each other.
    migration_checks: Mutex<HashMap<String, Arc<Mutex<MigrationCheck>>>>,
    /// Per-process answers of the local half of the migration check
    /// ([`CloudBackend::local_guard`]): `Some` when the local copy at the
    /// name is a session imported from this very workspace's copy, which a
    /// same-host import leaves behind. Each answer is kept with the
    /// identity of the state file it was read from, so a takeover that
    /// swaps the directory under a running process is noticed. Kept apart
    /// from `migration_checks`, which only the bucket's marker fills.
    /// Boxed so the backend stays small beside `LocalBackend` in `Backend`.
    local_migration_checks: Box<Mutex<HashMap<String, LocalCheck>>>,
    /// The sessions a tick has pulled in this process. A tick pulls its own
    /// session's state file once: after that, the local copy is the one its
    /// commands write to, and a second pull would only fetch what it pushed.
    /// Boxed for the same reason as `local_migration_checks`.
    pulled: Box<Mutex<HashSet<String>>>,
    /// Per-process answers of [`CloudBackend::probe`], the check window, and
    /// whether the backend only reads. Boxed for the same reason as
    /// `local_migration_checks`.
    probes: Box<Probes>,
}

/// A session's migration answer, and whether a listing this process made
/// confirmed it; `None` until it is asked for
/// ([`CloudBackend::check_migration`]).
type MigrationCheck = Option<(Option<SessionMigrated>, bool)>;

/// One probe answer: the listing, and whether it was another koto
/// process's, reused for the check window, which only a read takes.
type ProbeAnswer = (sync_stamp::Probe, bool);

/// This process's listings of sessions (`crate::session::sync_stamp`).
struct Probes {
    /// By session id: one listing of the session's prefix, which the
    /// migration check, the state pull and the manifest fetch all read.
    /// `None` when the listing failed: the process doesn't ask again.
    answers: Mutex<HashMap<String, Option<ProbeAnswer>>>,
    /// How long a listing another koto process on this host made of a
    /// session stands in for a new one (`session.cloud.check_window_secs`,
    /// koto#439). Zero, which [`CloudBackend::with_parts`] leaves it at,
    /// lists in every process as before.
    window: std::time::Duration,
    /// A reader of another workspace's prefix (`koto --workspace`,
    /// [`workspace_read`]): every write to the bucket and every append to a
    /// log refuses, and no tick marker in the environment applies, since a
    /// tick in the reader's own workspace never runs a session in this
    /// prefix. Kept here, in the box, so the backend stays small.
    read_only: bool,
    /// A read-only reader that serves a session carrying a migration
    /// marker from the copy it left in the bucket
    /// ([`workspace_read::WorkspaceReader::serve_migrated`]): its reads
    /// pass the migration check, while every write still refuses, as
    /// `read_only` makes them. Never set without `read_only`.
    serve_migrated: bool,
    /// The continues relation's bucket walk: its judgment-pass memo and the
    /// listings of a session the removal check that follows a pin guard or
    /// a remote-copy check shares. Kept here, in the box, for the same
    /// reason.
    walk: Mutex<continues::WalkState>,
    /// [`CloudBackend::home_prefix`]'s answers for sessions that record
    /// their prefix, by session id, each with the identity of the state
    /// file it was read from: a session moved or re-created under the name
    /// is read again. Kept here, in the box, for the same reason.
    homes: Mutex<HashMap<String, KnownHome>>,
    /// [`CloudBackend::locate`]'s answers for sessions that record no
    /// prefix, read from outside their own directory, by session id: the
    /// listings are made once per process. The answer stands even after a
    /// pull rewrites the stamp to the located prefix, which changes the
    /// candidates but not where the copy is.
    located: Mutex<HashMap<String, Result<Home, Unlocated>>>,
    /// [`CloudBackend::follow_home_pointer`]'s answers, by session id: the
    /// home a pointer under this directory's prefix named, once the copy
    /// there was confirmed to carry the pointer's `session_id`. Kept for the
    /// process, so the reads that follow the lookup, before the session has
    /// a local copy, go to that home.
    pointed: Mutex<HashMap<String, Home>>,
    /// The session whose writes `koto init --supersede`'s carry holds for
    /// one push ([`CloudBackend::defer_writes_to`]). Kept here, in the box,
    /// for the same reason.
    deferred_to: Mutex<Option<String>>,
    /// The name-index entries the bucket refused this process on a bucket
    /// that reads undeclared ([`CloudBackend::write_entry`]): a later push
    /// of the same copy in this process goes on without asking again, so
    /// the declaration is read once and the refusal's retry sleep is paid
    /// once. Kept here, in the box, for the same reason.
    entries_refused: Mutex<HashSet<String>>,
    /// The limits the probe path's reads ask under
    /// ([`LookupLimits::probe`]); short ones in tests. Kept here, in the
    /// box, for the same reason.
    limits: LookupLimits,
}

impl CloudBackend {
    /// Construct a `CloudBackend` from a working directory and cloud config.
    ///
    /// The working directory is used to derive the repo-id (same as
    /// `LocalBackend`). The cloud config provides S3 endpoint, bucket
    /// name, region, and credentials.
    pub fn new(working_dir: &Path, cloud_config: &CloudConfig) -> anyhow::Result<Self> {
        let local = LocalBackend::new()?;
        let prefix = repo_id(working_dir)?;
        let bucket = create_bucket(cloud_config)?;
        let mut backend = Self::with_parts(local, bucket, prefix);
        backend.probes.window = std::time::Duration::from_secs(cloud_config.check_window_secs());
        Ok(backend)
    }

    /// A read-only reader of the bucket `cloud_config` names, for
    /// `koto session needed`: every write to the bucket and every append
    /// refuses, and nothing here touches `base`, the sessions directory it
    /// is given in place of the one [`CloudBackend::new`] would migrate.
    /// Its workspace prefix is empty, since every read it serves
    /// ([`crate::session::continues_bucket::BucketReads`]) names its own.
    /// Constructing it makes no request.
    pub fn bucket_reader(base: PathBuf, cloud_config: &CloudConfig) -> anyhow::Result<Self> {
        let local = LocalBackend::with_base_dir(base);
        let mut backend = Self::with_parts(local, create_bucket(cloud_config)?, String::new());
        backend.probes.read_only = true;
        Ok(backend)
    }

    /// Construct a `CloudBackend` with an explicit `LocalBackend` and bucket.
    ///
    /// Intended for tests that need to control both the local storage
    /// location and the S3 bucket. Exposed to integration tests (not
    /// just unit tests) so the `tests/batch_session_resolve_test.rs`
    /// fixture can stand up a cloud backend pointed at an unreachable
    /// endpoint without duplicating internal plumbing.
    #[doc(hidden)]
    pub fn with_parts(local: LocalBackend, bucket: impl Into<GatedBucket>, prefix: String) -> Self {
        Self {
            local,
            bucket: bucket.into(),
            prefix,
            manifest_cache: ManifestCache::new(),
            migration_checks: Mutex::new(HashMap::new()),
            local_migration_checks: Box::new(Mutex::new(HashMap::new())),
            pulled: Box::new(Mutex::new(HashSet::new())),
            probes: Box::new(Probes {
                answers: Mutex::new(HashMap::new()),
                window: std::time::Duration::ZERO,
                read_only: false,
                serve_migrated: false,
                walk: Mutex::default(),
                homes: Mutex::default(),
                located: Mutex::default(),
                pointed: Mutex::default(),
                deferred_to: Mutex::default(),
                entries_refused: Mutex::default(),
                limits: LookupLimits::probe(),
            }),
        }
    }

    /// Refuse a write when this backend only reads another workspace's
    /// prefix (`koto --workspace`).
    fn refuse_if_read_only(&self, what: &str) -> anyhow::Result<()> {
        if self.probes.read_only {
            anyhow::bail!(
                "{} refused: this command reads workspace {} with --workspace, which never writes",
                what,
                self.prefix
            );
        }
        Ok(())
    }

    /// The session a `koto next` tick this process runs under advances
    /// ([`reentrancy::enclosing_tick`]); never one for a read-only backend,
    /// whose prefix no tick of this host's workspace runs.
    fn enclosing_tick(&self) -> Option<String> {
        if self.probes.read_only {
            return None;
        }
        #[cfg(test)]
        {
            if let Some(tick) = TEST_ENCLOSING_TICK.with(|t| t.borrow().clone()) {
                return Some(tick);
            }
        }
        reentrancy::enclosing_tick()
    }

    /// Delegate to the local store's bounded prefix read; never a remote
    /// request. See [`crate::session::Backend::read_context_prefix`].
    pub(crate) fn read_context_prefix(
        &self,
        session: &str,
        key: &str,
        bound: usize,
    ) -> anyhow::Result<Option<crate::session::PrefixRead>> {
        self.local.read_context_prefix(session, key, bound)
    }

    /// The local manifest plus the remote one, from the same cached fetch
    /// `list_keys` and `meta` use. A failed fetch is `None`, never an
    /// error: the metadata view degrades to local-only exactly as the
    /// store's own reads do.
    pub(crate) fn manifest_pair(
        &self,
        session: &str,
    ) -> (
        crate::session::context::Manifest,
        Option<crate::session::context::Manifest>,
    ) {
        let local = self.local.read_manifest(session).unwrap_or_default();
        let manifest_key = format!(
            "{}/{}/ctx/manifest.json",
            self.home(session),
            session_part(session)
        );
        let remote =
            sync::fetch_remote_manifest(&self.bucket, &manifest_key, session, &self.manifest_cache);
        (local, remote)
    }

    /// Refuse when `id` was imported into another workspace.
    ///
    /// The first time a process asks about `id`, the answer comes from the
    /// session's probe ([`CloudBackend::probe`]): one listing of
    /// `<prefix>/<id>/`, which the state pull and the manifest read share,
    /// so the check adds no request of its own. The listing answers 200
    /// whether or not the marker is there, so a session that was never
    /// migrated costs no retry (a GET of a missing object is a 404, which
    /// rust-s3 retries after a one-second sleep). Only when the listing
    /// shows the marker is its body fetched. The answer is remembered for
    /// the process.
    ///
    /// Inside a tick that already checked `id` (its stamp names the tick,
    /// and the local state file is still the stamped bytes), the bucket
    /// isn't asked again: the marker was absent when the tick checked, and
    /// an import another host makes later in the tick is refused at the
    /// tick's push, which asks the bucket uncached before it writes
    /// ([`CloudBackend::flush_pending`]). The stamp is also written by this
    /// host's own push of `id`, after which the bucket holds what this host
    /// wrote.
    ///
    /// A marker returns [`SessionMigrated`] naming the session it was
    /// imported as and that session's workspace. A listing that fails means
    /// the check can't tell: it warns and lets the read proceed, so an
    /// unreachable bucket doesn't stop a host from working on its local
    /// copy.
    ///
    /// A marker whose body can't be read or parsed still refuses: its
    /// presence is the signal, and a marker written by a newer koto must
    /// not fork the session on an older one.
    pub fn check_not_migrated(&self, id: &str) -> anyhow::Result<()> {
        self.check_migration(id, false)
    }

    /// [`CloudBackend::check_not_migrated`] for a write. Its answer comes
    /// from a listing this process made, or from a tick that checked `id`
    /// and whose local copy is still what it checked, as every write's has;
    /// never from a check another process shared or from the tick's batch
    /// standing in for the copy it checked. Those shortcuts are for reads
    /// (koto#439): a write on a borrowed answer could reach a session
    /// imported elsewhere in the meantime.
    pub(crate) fn check_not_migrated_to_write(&self, id: &str) -> anyhow::Result<()> {
        self.check_migration(id, true)
    }

    /// Before a push of `id`'s state file on its own: when this process's
    /// migration answer for `id` was borrowed by a read, confirm it with a
    /// listing first. A process holding no answer, or a confirmed one, is
    /// unchanged by this.
    fn confirm_borrowed_migration_check(&self, id: &str) -> anyhow::Result<()> {
        let borrowed = self
            .migration_check_of(id)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(_, confirmed)| !confirmed);
        if borrowed {
            self.check_not_migrated_to_write(id)?;
        }
        Ok(())
    }

    /// The place `id`'s migration answer is kept, behind `id`'s own lock.
    ///
    /// The map's lock is dropped before the session's is taken, and nothing
    /// run under a session's lock may check a migration again, for that
    /// session (it would wait for itself) or for another: a thread never
    /// holds two, so there is no order to take them in. The lock guards
    /// this process's answer only, not anything a check or a caller writes;
    /// what sessions share, such as a parent's copies, has its own rules.
    fn migration_check_of(&self, id: &str) -> Arc<Mutex<MigrationCheck>> {
        self.migration_checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// The migration check behind [`CloudBackend::check_not_migrated`] and
    /// [`CloudBackend::check_not_migrated_to_write`]. Each process keeps its
    /// answer per session with whether a listing of its own confirmed it; a
    /// write asks again when the answer it finds was borrowed.
    fn check_migration(&self, id: &str, write: bool) -> anyhow::Result<()> {
        check_session_name(id)?;
        // A reader serving a migrated source reads the copy the source left
        // behind: its reads pass, and its writes refuse, as every write of
        // a read-only backend does, before or after this check.
        if !write && self.probes.read_only && self.probes.serve_migrated {
            return Ok(());
        }
        self.local_guard(id)?;
        // `--offline` or `--allow-store-mismatch`: no request, and the
        // settle a later command makes checks the bucket before it pushes.
        if offline(id) {
            return Ok(());
        }
        // A marker under this prefix belongs to another workspace's session
        // of the same name, not to `id`'s local copy (koto#457).
        if self.home_prefix(id).is_err() {
            return Ok(());
        }
        let check = self.migration_check_of(id);
        let mut check = check.lock().unwrap_or_else(|e| e.into_inner());
        let cached = check
            .as_ref()
            .filter(|(_, confirmed)| *confirmed || !write)
            .map(|(answer, _)| answer.clone());
        let answer = match cached {
            Some(answer) => answer,
            None => {
                // A tick that already checked `id` saw no marker; otherwise
                // the session's probe says, in the listing the state pull
                // and the manifest read take their ETags from.
                let stamp = self.stamp(id);
                let (checked, confirmed) = if self.tick_fresh(id, stamp.as_ref(), false) {
                    (Ok(None), true)
                } else if !write && self.tick_fresh(id, stamp.as_ref(), true) {
                    (Ok(None), false)
                } else {
                    match self.probe_for(id, !write) {
                        Ok((probe, shared)) => (self.marker_in(id, &probe), !shared),
                        Err(e) => (Err(e), true),
                    }
                };
                // A listing that failed confirms nothing: a write after a
                // read that met the failure asks again.
                let confirmed = confirmed && checked.is_ok();
                let answer = match checked {
                    Ok(answer) => answer,
                    // Before a write the answer is unknown, not "no
                    // marker": the write is kept here and nothing is sent,
                    // as for a version record that can't be read.
                    Err(e) if write => {
                        self.withhold_pushes(
                            id,
                            &e,
                            "the migration check couldn't list the bucket",
                        );
                        None
                    }
                    Err(e) => {
                        eprintln!(
                            "warning: cloud sync: migration check failed: {}",
                            without_url_userinfo(&format!("{:#}", e))
                        );
                        None
                    }
                };
                *check = Some((answer.clone(), confirmed));
                answer
            }
        };
        match answer {
            Some(migrated) => Err(anyhow::Error::new(migrated)),
            None => Ok(()),
        }
    }

    /// [`CloudBackend::read_migration_marker_of`] through the session's
    /// probe: the marker's body is fetched only when the listing shows it.
    fn marker_in(
        &self,
        id: &str,
        probe: &sync_stamp::Probe,
    ) -> anyhow::Result<Option<SessionMigrated>> {
        if !probe.marker {
            return Ok(None);
        }
        Ok(match self.fetch_object(&self.marker_key(id)) {
            Ok(Some(bytes)) => Some(migrated_from_marker(id, &bytes)),
            Ok(None) => None,
            Err(_) => Some(migrated_from_marker(id, b"")),
        })
    }

    /// Ask the bucket, uncached, whether `id` carries a migration marker.
    /// `Err` when the listing failed and the answer is unknown.
    fn read_migration_marker_of(&self, id: &str) -> anyhow::Result<Option<SessionMigrated>> {
        let key = self.marker_key(id);
        if !self.object_listed(&key)? {
            return Ok(None);
        }
        Ok(match self.fetch_object(&key) {
            Ok(Some(bytes)) => Some(migrated_from_marker(id, &bytes)),
            // Removed between the listing and the GET.
            Ok(None) => None,
            Err(_) => Some(migrated_from_marker(id, b"")),
        })
    }

    /// The local half of the migration check, which never makes a request.
    ///
    /// On one host every workspace shares the local store, so a same-host
    /// import leaves the imported session at the name the source's copy
    /// used. Two things refuse here, before any pull could write over the
    /// other side's copy:
    ///
    /// - a `.takeover-<id>` directory in the store: an import of `id` is
    ///   between its push and its last step (or stopped there), and neither
    ///   workspace may read or write the name until it is run again;
    /// - a local copy whose latest `session_imported` event names this
    ///   backend's own workspace and this name as its source: the copy is
    ///   the session this workspace's copy was imported into, so this
    ///   workspace refuses with `session_migrated` even when the bucket's
    ///   marker can't be listed.
    ///
    /// The second answer is cached per process, like the marker's.
    pub fn local_guard(&self, id: &str) -> anyhow::Result<()> {
        check_session_name(id)?;
        let pending = takeover_dir(self.local.base_dir(), id);
        if std::fs::symlink_metadata(&pending).is_ok() {
            anyhow::bail!(
                "session '{}' is being imported on this host and the import hasn't finished \
                 ({} exists); run the same `koto session import {}` again from the importing \
                 workspace to finish it",
                id,
                pending.display(),
                id
            );
        }
        let file = file_identity(&self.local.session_dir(id).join(state_file_name(id)));
        let mut checks = self
            .local_migration_checks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let answer = match checks.get(id) {
            Some((seen, answer)) if *seen == file => answer.clone(),
            _ => {
                let answer = self.local_import_from_here(id);
                checks.insert(id.to_string(), (file, answer.clone()));
                answer
            }
        };
        match answer {
            Some(migrated) => Err(anyhow::Error::new(migrated)),
            None => Ok(()),
        }
    }

    /// `Some` when the local copy at `id` is an import of this workspace's
    /// own copy of `id`.
    fn local_import_from_here(&self, id: &str) -> Option<SessionMigrated> {
        let bytes = std::fs::read(self.local.session_dir(id).join(state_file_name(id))).ok()?;
        let imported = ImportedAs::read(&bytes)?;
        if imported.from_session != id {
            return None;
        }
        let from = crate::session::local::prefix_for_workspace(Path::new(&imported.from_workspace))
            .ok()?;
        if from != self.prefix {
            return None;
        }
        let workspace = header_anchor(&bytes).unwrap_or_else(|| "another workspace".to_string());
        Some(SessionMigrated {
            name: id.to_string(),
            target: id.to_string(),
            workspace,
        })
    }

    /// The bucket prefix of the copy of `id` a [`SessionMigrated`] refusal
    /// is about: the copy this workspace's command would have read.
    ///
    /// A same-host import leaves the imported session at the name in the
    /// shared local store, so when the local copy is an import of this
    /// workspace's own copy ([`CloudBackend::local_guard`]), the source is
    /// under this directory's prefix, whatever the local header records.
    /// Otherwise the marker was found under `id`'s home
    /// ([`CloudBackend::home`]), beside the source's state file.
    pub(crate) fn migrated_source_prefix(&self, id: &str) -> String {
        if self.local_import_from_here(id).is_some() {
            return self.prefix.clone();
        }
        self.home(id)
    }

    /// The bucket this backend reads, for a reader of another prefix in it
    /// ([`workspace_read::WorkspaceReader::for_migrated_source`]).
    pub(crate) fn bucket_handle(&self) -> GatedBucket {
        self.bucket.clone()
    }

    /// Whether this backend is a read-only reader (`koto --workspace`, or a
    /// served read of a migrated source).
    pub(crate) fn is_read_only(&self) -> bool {
        self.probes.read_only
    }

    /// Refuse a command that names `id` when koto can't tell which bucket
    /// copy is the session's own ([`Unlocated`]), before the command reads
    /// or writes it.
    ///
    /// The local guard answers first: a session this workspace's copy was
    /// imported into on this host refuses with [`SessionMigrated`], which
    /// says where it went. Then [`CloudBackend::home_prefix`] decides from
    /// the local header, and two cases are confirmed against the bucket,
    /// each with the listing the command's state pull makes anyway:
    ///
    /// - with no local copy, the only candidate is this directory's prefix,
    ///   and a bucket holding no state there for `id` is `NoLocalCopy` when
    ///   another workspace's prefix holds it ([`CloudBackend::held_elsewhere`]).
    ///   A session the bucket holds nowhere was never used, and the command
    ///   goes on to answer it absent, as before (koto#518). When the bucket
    ///   can't be reached ([`CloudBackend::located_probe`]), or that listing
    ///   or the other prefixes' can't all be answered, koto can't tell
    ///   whether one holds it, and the command fails with [`LookupFailed`]
    ///   rather than answer it absent (koto#528, koto#531, koto#638). The
    ///   one exception is a name this host holds a finished record for
    ///   whose own-prefix probe got no answer: it goes on, as before, and
    ///   the command answers from the record;
    /// - a home that isn't this directory's own is pulled now, strictly
    ///   ([`CloudBackend::sync_pull_state`]): a bucket that can't answer is
    ///   an error, and a copy there that is missing or another session's is
    ///   `Unlocated`, before anything is read or written.
    pub fn check_located(&self, id: &str) -> anyhow::Result<()> {
        self.check_located_with(id, true)
    }

    /// [`CloudBackend::check_located`] for `koto session resolve`, which
    /// replaces one side of `id` with the other: every refusal is the same,
    /// but a home that isn't this directory's own isn't pulled. Its copy is
    /// only confirmed to be the session's own
    /// ([`CloudBackend::confirm_home_copy`]), so `--keep local` can't write
    /// over another session's copy, nor `--keep remote` bring one here.
    ///
    /// The pull would defeat the resolve. With a batch open it flushes the
    /// batch first, and a flush that meets the very version conflict the
    /// resolve is run to settle refuses. With none open it merges the logs,
    /// which turns a local log the bucket's extends into the bucket's before
    /// `--keep local` pushes it, and refuses on a diverged one. The resolve
    /// replaces one side whole either way, so there is nothing to merge.
    pub fn check_located_to_replace(&self, id: &str) -> anyhow::Result<()> {
        self.check_located_with(id, false)
    }

    /// [`CloudBackend::check_located`], with a home that isn't this
    /// directory's own pulled when `pull`, or only its copy confirmed as
    /// the session's own when not.
    fn check_located_with(&self, id: &str, pull: bool) -> anyhow::Result<()> {
        self.local_guard(id)?;
        // The command names `id`: its first pull may follow a replace that
        // kept the name to the live session.
        if pull {
            follow::note_named(id);
        }
        // No request under `--offline` or `--allow-store-mismatch`: this
        // host's copy is the one written, or there is none to write.
        if offline(id) {
            if !self.local.exists(id) {
                anyhow::bail!(
                    "session '{}' has no copy on this host, and the command runs with no \
                     request to the bucket",
                    id
                );
            }
            return Ok(());
        }
        let home = self.home_prefix(id).map_err(anyhow::Error::new)?;
        if self.probes.read_only {
            return Ok(());
        }
        if !self.local.exists(id) {
            let failed = |message: String, reason: LookupFailedReason, index: LookupIndex| {
                Err(anyhow::Error::new(LookupFailed {
                    session: id.to_string(),
                    message,
                    reason,
                    index,
                }))
            };
            // The lookup's deadline counts from here, the first request it
            // makes ([`LOOKUP_DEADLINE`]).
            let run = LookupRun::new(LookupLimits::lookup());
            let bucket = match lookup_bucket(&self.bucket) {
                Ok(bucket) => bucket,
                Err(e) => {
                    return failed(
                        format!(
                            "session '{id}' has no copy on this host, and koto can't tell \
                             whether the bucket holds it: {e:#}; nothing was read"
                        ),
                        LookupFailedReason::Unreachable,
                        LookupIndex::Unknown,
                    )
                }
            };
            let bucket = &bucket;
            let probe = match self.located_probe(id, run, bucket) {
                Ok(LocatedProbe::Answered(probe)) => probe,
                Ok(LocatedProbe::Unreachable(e)) => {
                    // A session koto removed itself on this host left its
                    // finished record, which the command answers from, as
                    // it did before a bucket it couldn't reach was a
                    // refusal (koto#638).
                    if self.has_finished_record(id) {
                        return Ok(());
                    }
                    let (cause, reason) = if is_timed_out(&e) {
                        (
                            "the bucket gave no answer within the lookup's deadline",
                            LookupFailedReason::TimedOut,
                        )
                    } else {
                        (
                            "the bucket couldn't be reached",
                            LookupFailedReason::Unreachable,
                        )
                    };
                    return failed(
                        format!(
                            "session '{id}' has no copy on this host, and koto can't tell \
                             whether the bucket holds it under this directory's prefix {} or \
                             another directory's, because {cause}: {e:#}; nothing was read, so \
                             run the command again once the bucket answers",
                            home.prefix
                        ),
                        reason,
                        LookupIndex::Unknown,
                    );
                }
                Err(e) => {
                    return failed(
                        format!(
                            "session '{id}' has no copy on this host, and koto can't tell \
                             whether the bucket holds it under this directory's prefix {}: \
                             {e:#}; nothing was read, so run the command again once the \
                             bucket answers",
                            home.prefix
                        ),
                        LookupFailedReason::ListingFailed,
                        LookupIndex::Unknown,
                    )
                }
            };
            if probe.state_etag.is_some() {
                return Ok(());
            }
            // The session was set to run in a directory with this prefix:
            // the pointer names its home, whose copy is then read as any
            // home that isn't this directory's.
            if probe.pointer {
                if let Some(home) = self.follow_home_pointer(id, run, bucket)? {
                    self.check_not_migrated(id)?;
                    return if pull {
                        self.sync_pull_state(id)
                    } else {
                        self.confirm_home_copy(id, &home)
                    };
                }
            }
            let mut index = LookupIndex::Unknown;
            let mut indexed = IndexSeen::default();
            return match self.held_elsewhere(id, run, bucket, &mut index, &mut indexed) {
                // The index still names this workspace's prefix, which holds
                // no log: a root removed by hand. A successor under its own
                // prefix whose root is this workspace's is the session.
                Ok(true)
                    if pull
                        && indexed.own_listed
                        && self.adopt_by_index(id, &indexed.prefixes)? =>
                {
                    self.sync_pull_state(id)
                }
                Ok(true) => Err(anyhow::Error::new(Unlocated {
                    session: id.to_string(),
                    reason: UnlocatedReason::NoLocalCopy {
                        live: self.live_places_elsewhere(id, &indexed.prefixes),
                        prefix: home.prefix,
                    },
                })),
                Ok(false) => Ok(()),
                Err(e) => {
                    // The own-prefix probe answered, so the bucket is
                    // reachable. A lookup that spent its deadline was cut
                    // short by a slow bucket; one with time left got a
                    // listing the bucket still failed once asked again.
                    let reason = if run.deadline_left().is_zero() {
                        LookupFailedReason::TimedOut
                    } else {
                        LookupFailedReason::ListingFailed
                    };
                    let next = match reason {
                        LookupFailedReason::TimedOut => {
                            "the bucket didn't answer within the lookup's deadline, so asking \
                             again can succeed"
                        }
                        _ => "run the command again once the bucket answers",
                    };
                    let mut message = format!(
                        "session '{id}' has no copy on this host and the bucket holds none \
                         under this directory's prefix {}, and koto can't tell whether another \
                         directory's prefix holds it: {e:#}; nothing was read, and {next}",
                        home.prefix
                    );
                    if index == LookupIndex::Undeclared {
                        message.push_str(UNDECLARED_LOOKUP_REMEDY);
                    }
                    failed(message, reason, index)
                }
            };
        }
        if !home.own_workspace {
            self.check_not_migrated(id)?;
            if pull {
                self.sync_pull_state(id)?;
            } else {
                self.confirm_home_copy(id, &home)?;
            }
        }
        Ok(())
    }

    /// Whether `home`'s copy is the session's own, without pulling it: the
    /// refusals a strict pull ([`CloudBackend::sync_pull_state`]) makes of
    /// a missing copy or another session's, asked of the copy's header
    /// alone (one listing, which the probe may already hold, and one ranged
    /// GET). Nothing is written locally, no sync is recorded, and an open
    /// batch is left as it is.
    fn confirm_home_copy(&self, id: &str, home: &Home) -> anyhow::Result<()> {
        let probe = self.probe(id).map_err(|e| {
            e.context(format!(
                "cloud sync: the bucket's copy of session '{}' under prefix {} couldn't be \
                 checked",
                id, home.prefix
            ))
        })?;
        if probe.state_etag.is_none() {
            return Err(anyhow::Error::new(self.copy_mismatch(id, home, None, true)));
        }
        let key = self.state_key(id);
        let response = self
            .bucket
            .get_object_range(&key, 0, Some(DELETE_HEADER_BYTES))
            .map_err(|e| {
                anyhow::anyhow!(
                    "cloud sync: reading the header of {} failed: {}",
                    key,
                    without_url_userinfo(&e.to_string())
                )
            })?;
        match response.status_code() {
            200 | 206 => {}
            404 => return Err(anyhow::Error::new(self.copy_mismatch(id, home, None, true))),
            status => anyhow::bail!(
                "cloud sync: reading the header of {} answered {}",
                key,
                status
            ),
        }
        let state_path = self.local.session_dir(id).join(state_file_name(id));
        let local_id = first_line(&state_path)
            .and_then(|line| header_session_id(line.as_bytes()))
            .filter(|s| !s.is_empty());
        let remote_id = header_session_id(response.bytes()).filter(|s| !s.is_empty());
        if !copy_is_own(local_id.as_deref(), remote_id.as_deref(), home.via) {
            return Err(anyhow::Error::new(
                self.copy_mismatch(id, home, remote_id, false),
            ));
        }
        Ok(())
    }

    /// [`CloudBackend::check_located`]'s probe of `id` under this directory's
    /// prefix, for a session with no local copy.
    ///
    /// It is [`CloudBackend::probe`]'s listing, made as one of the lookup's
    /// own reads on `bucket` ([`lookup_bucket`]) within `run`'s deadline
    /// ([`lookup_list`]): each ask bounded, and one that fails transiently
    /// asked again while the deadline allows. Its answer is this process's
    /// probe of `id`, as [`CloudBackend::probe`]'s would be.
    ///
    /// [`LocatedProbe::Unreachable`] when the listing failed without the
    /// bucket answering it (a connection that failed, no answer within the
    /// deadline, an answer it couldn't make sense of), or failed earlier in
    /// the process. One the bucket still answered with a throttle or a
    /// failure on its side ([`is_answered_failure`]) once asked again is
    /// `Err` (koto#531). Either failure leaves koto unable to tell whether
    /// any prefix holds the session, so the caller refuses with
    /// [`LookupFailed`] rather than read the name as absent (koto#638).
    fn located_probe(
        &self,
        id: &str,
        run: LookupRun,
        bucket: &GatedBucket,
    ) -> anyhow::Result<LocatedProbe> {
        let listed = self.probe_with(id, true, |prefix| {
            lookup_list(run, bucket, &prefix, None).map_err(Unanswered::into_error)
        });
        let failed = match listed {
            Ok((probe, _)) => return Ok(LocatedProbe::Answered(probe)),
            Err(e) => e,
        };
        if failed
            .downcast_ref::<ListingFailed>()
            .is_some_and(|f| is_answered_failure(&f.source))
        {
            return Err(failed);
        }
        Ok(LocatedProbe::Unreachable(failed))
    }

    /// Whether this host's local store holds a readable finished record for
    /// `id` ([`crate::session::finished`]): a session koto removed itself
    /// here, whose status is answered from the record.
    fn has_finished_record(&self, id: &str) -> bool {
        matches!(
            crate::session::finished::read(self.local.base_dir(), id),
            Ok(Some(_))
        )
    }

    /// Whether a workspace prefix other than this directory's holds `id`'s
    /// state object. Asked only for a session with no local copy and no
    /// state under this directory's prefix.
    ///
    /// The lookup reads the bucket's name index first
    /// ([`crate::session::name_index`]), in three steps:
    ///
    /// 1. Up to three requests go out together
    ///    ([`CloudBackend::start_lookup`]): the index listing of
    ///    `koto-names/<id>/`, the read of the declaration, and the listing
    ///    of the bucket's top level, which names the workspace prefixes.
    ///    The host's memo ([`name_index::Memo`]) chooses which: a
    ///    remembered "declared" skips the top-level listing and reads the
    ///    declaration with a GET alone, and one younger than the check
    ///    window skips the read too. With no memo, or one that says "not
    ///    declared", all three go out, the declaration listed first.
    /// 2. Each prefix the index names is confirmed by listing its
    ///    `<prefix>/<id>/` and looking for the state object, as the sweep
    ///    does, so a stale or forged entry costs one listing and never
    ///    answers on its own.
    /// 3. The answer, which depends on whether the bucket reads declared
    ///    ([`CloudBackend::reads_declared`]).
    ///
    /// On a declared bucket the index is trusted: a confirmed hit is
    /// `Ok(true)` and no hit is `Ok(false)`, with no sweep and whatever the
    /// top-level listing found. A failed index listing, or a confirming
    /// listing that still fails once asked again ([`list_retrying`]), is
    /// `Err`. A name whose listing stopped at
    /// [`name_index::MAX_ENTRIES_PER_LOOKUP`] confirms nothing and sweeps
    /// every other prefix instead, so a flooded name costs what it did
    /// before the index.
    ///
    /// On an undeclared bucket a confirmed hit is `Ok(true)`, and a miss
    /// sweeps every other prefix the top-level listing names, less those
    /// step 2 already found without the session ([`CloudBackend::sweep`]),
    /// so a session only an older release wrote, with no entry, is still
    /// found. `Ok(false)` only when every other prefix was asked and
    /// answered that it holds no state for `id`. A failed top-level listing
    /// is `Err` whatever the index found, since an undeclared bucket can't
    /// be read without it, and so is a confirming or sweeping listing that
    /// still fails once asked again: koto can't tell what that prefix
    /// holds, and the caller reports it rather than read the session as
    /// absent (koto#528). A failed index listing changes nothing: the
    /// sweep covers every prefix the index would have spared it.
    ///
    /// koto waits at most [`LOOKUP_REQUEST_TIMEOUT`] for each ask the lookup
    /// makes, name resolution and connect included ([`bounded_ask`]), so a
    /// stalled listing is asked again within seconds instead of holding the
    /// lookup for minutes (koto#634, koto#635). A failed listing doesn't stop
    /// the other prefixes being asked, so a hit elsewhere still wins
    /// (koto#645). Every ask runs within `run`'s deadline
    /// ([`LOOKUP_DEADLINE`]), which began with the own-prefix probe: once it
    /// is spent no ask starts, and an [`any_holds`] call's error names the
    /// listings that failed and the prefixes left unasked
    /// ([`PrefixesUnanswered`]), so a sweep that can't finish in time is
    /// `Err`, never `Ok(false)` (koto#597). `bucket` is the lookup's own
    /// ([`lookup_bucket`]).
    ///
    /// `read_as` is set to how the lookup read the name index once it has
    /// decided, so a caller reporting an `Err` can say whether the bucket
    /// read undeclared (koto#675); it stays as given when the lookup never
    /// got that far.
    fn held_elsewhere(
        &self,
        id: &str,
        run: LookupRun,
        bucket: &GatedBucket,
        read_as: &mut LookupIndex,
        indexed: &mut IndexSeen,
    ) -> anyhow::Result<bool> {
        use crate::session::name_index::Memo;

        let endpoint = self.bucket.region().endpoint();
        let bucket_name = self.bucket.name();
        let memo_dir = self.local.journal_root();
        let carried = memo_dir.and_then(|dir| Memo::load(dir, &endpoint, &bucket_name));
        let started = std::time::SystemTime::now();
        let remembered = carried.filter(|memo| memo.declared);
        let remembered_within = |limit: std::time::Duration| {
            remembered.as_ref().is_some_and(|memo| {
                !self.probes.window.is_zero()
                    && started
                        .duration_since(memo.read_at)
                        .is_ok_and(|age| age < limit)
            })
        };

        // Step 1. A remembered "declared" at any age only decides which
        // requests go out first: the top-level listing waits until the
        // declaration has been read again and found missing.
        let ask = if remembered_within(self.probes.window) {
            DeclarationAsk::Skip
        } else if remembered.is_some() {
            DeclarationAsk::Get
        } else {
            DeclarationAsk::ListFirst
        };
        let LookupStart {
            index,
            declaration,
            top_level,
        } = self.start_lookup(run, bucket, id, ask, remembered.is_none());
        if let (Some(dir), Some(read)) = (memo_dir, &declaration) {
            Memo::record(
                dir,
                &endpoint,
                &bucket_name,
                read,
                std::time::SystemTime::now(),
            );
        }
        let declared = Self::reads_declared(
            declaration.as_ref(),
            remembered_within(name_index::MAX_DECLARATION_CARRY),
        );
        *read_as = if declared {
            LookupIndex::Declared
        } else {
            LookupIndex::Undeclared
        };
        let top_level = || match top_level {
            Some(listed) => listed,
            None => top_level_prefixes(run, bucket, &self.prefix),
        };

        if declared {
            // Step 2 and 3, on a declared bucket. A failed top-level
            // listing changes nothing unless the sweep needs it.
            let read = index?;
            if !read.capped {
                indexed.prefixes.clone_from(&read.prefixes);
                indexed.own_listed = read.own_listed;
                return any_holds(run, bucket, id, &read.prefixes);
            }
            return Self::sweep(run, bucket, id, &top_level()?, &[]);
        }
        let top_level = top_level()?;

        // Step 2. A failed index listing, and one cut off at
        // `MAX_ENTRIES_PER_LOOKUP`, confirm nothing and spare the sweep
        // nothing. On this undeclared path a failed index's Err is dropped
        // on purpose: the sweep asks every prefix the index would have named
        // and fails on its own if one can't be read. Returning that Err
        // would turn a lookup the sweep can still answer into "can't tell".
        let confirmed_absent = match index {
            Ok(read) if !read.capped => {
                indexed.prefixes.clone_from(&read.prefixes);
                indexed.own_listed = read.own_listed;
                if any_holds(run, bucket, id, &read.prefixes)? {
                    return Ok(true);
                }
                read.prefixes
            }
            _ => Vec::new(),
        };

        // Step 3, on an undeclared bucket.
        Self::sweep(run, bucket, id, &top_level, &confirmed_absent)
    }

    /// Whether [`CloudBackend::held_elsewhere`] reads the bucket as
    /// declared, from this lookup's read of the declaration (`None` when
    /// the memo was fresh enough that none was made) and whether the
    /// memo's "declared" is still within [`name_index::MAX_DECLARATION_CARRY`]
    /// of its last answered read.
    ///
    /// A declaration that parses reads declared, and one that is missing,
    /// too large or doesn't parse reads undeclared, whatever the memo says.
    /// A read that got no answer reads declared only while the carry
    /// holds: with a check window of 0 nothing is carried, and the lookup
    /// takes the exact sweep.
    fn reads_declared(read: Option<&name_index::DeclarationRead>, carry_holds: bool) -> bool {
        use crate::session::name_index::DeclarationRead;
        match read {
            None | Some(DeclarationRead::Present) => true,
            Some(DeclarationRead::Absent) => false,
            Some(DeclarationRead::Unreadable(_)) => carry_holds,
        }
    }

    /// [`CloudBackend::held_elsewhere`]'s first step: the index listing of
    /// `koto-names/<id>/`, and with it, as asked for, the declaration read
    /// and the top-level listing, every one on its own thread so they cost
    /// one round trip. Each ask is bounded by `run`'s ask deadline
    /// ([`bounded_ask`]), so the scope joins within a few of them.
    fn start_lookup(
        &self,
        run: LookupRun,
        bucket: &GatedBucket,
        id: &str,
        declaration: DeclarationAsk,
        top_level: bool,
    ) -> LookupStart {
        let own = self.prefix.as_str();
        std::thread::scope(|scope| {
            let index = scope.spawn(|| read_index(run, bucket, id, own));
            let declaration = match declaration {
                DeclarationAsk::Skip => None,
                DeclarationAsk::ListFirst => {
                    Some(scope.spawn(|| read_declaration_within(run, bucket)))
                }
                DeclarationAsk::Get => Some(scope.spawn(|| get_declaration_retrying(run, bucket))),
            };
            let top_level = top_level.then(|| scope.spawn(|| top_level_prefixes(run, bucket, own)));
            LookupStart {
                index: joined(index),
                declaration: declaration.map(joined),
                top_level: top_level.map(joined),
            }
        })
    }

    /// The exact fallback: ask every prefix in `top_level` but those in
    /// `confirmed_absent` whether it holds `id`, as every lookup did before
    /// the name index. A sweep that takes longer than
    /// [`SLOW_SWEEP_HINT_AFTER`] prints a hint on stderr naming the command
    /// that lets lookups skip it.
    fn sweep(
        run: LookupRun,
        bucket: &GatedBucket,
        id: &str,
        top_level: &[String],
        confirmed_absent: &[String],
    ) -> anyhow::Result<bool> {
        let rest: Vec<String> = top_level
            .iter()
            .filter(|p| !confirmed_absent.contains(p))
            .cloned()
            .collect();
        let started = std::time::Instant::now();
        let held = any_holds(run, bucket, id, &rest);
        if started.elapsed() > SLOW_SWEEP_HINT_AFTER {
            eprintln!("{SLOW_SWEEP_HINT}");
        }
        held
    }

    /// Where `id`'s own copy lives in the bucket, asked of its local header
    /// alone with no request.
    ///
    /// Every workspace on a host shares one local store, but this backend's
    /// prefix comes from the directory the command runs in. The session's
    /// own copy is the one under the prefix it was created under, which its
    /// header records as `origin.store.prefix`; every key of the session is
    /// built under that home, so a session reads and writes one copy from
    /// any directory (koto#465, koto#466). A recorded value of any shape but
    /// the one [`repo_id`] derives (16 lowercase hex) is treated as missing.
    ///
    /// The answers for recorded prefixes are kept for the process, by the
    /// state file's identity. Everything else is read each time:
    ///
    /// - with no local copy, the only candidate is this directory's prefix,
    ///   as it was before (the session read from its own workspace on a
    ///   second host);
    /// - a session recorded before koto named the prefix is bound to its
    ///   execution anchor (`execution_dir`, else `origin.anchor`), and with
    ///   no anchor either to the prefix of this host's sync stamp; from that
    ///   directory, or when it records none of these, its home is this
    ///   directory's prefix, as before, with no request. From anywhere else
    ///   it is located among two candidates, the anchor's prefix and the
    ///   stamp's, listed once each ([`CloudBackend::locate`]). The stamp
    ///   comes last because any sync rewrites it to the prefix the syncing
    ///   command ran under.
    ///
    /// A read-only backend (`koto --workspace`) always answers its own
    /// prefix: its local copy is a scratch one it pulled from that very
    /// prefix.
    pub fn home_prefix(&self, id: &str) -> Result<Home, Unlocated> {
        self.home_prefix_in(id, self.probes.limits)
    }

    /// [`CloudBackend::home_prefix`], its listings under `limits`.
    fn home_prefix_in(&self, id: &str, limits: LookupLimits) -> Result<Home, Unlocated> {
        let caller = || Home {
            prefix: self.prefix.clone(),
            own_workspace: true,
            via: HomeSource::Caller,
        };
        let dir = self.local.session_dir(id);
        let path = dir.join(state_file_name(id));
        // A home a pointer led to holds until this host's copy records it:
        // a read-only reader's scratch copy never does, and anyone else's
        // first pull writes a header that records it.
        if let Some(home) = self
            .probes
            .pointed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            if self.probes.read_only || !path.exists() {
                return Ok(home.clone());
            }
        }
        if self.probes.read_only {
            return Ok(caller());
        }
        let identity = file_identity(&path);
        if let Some(identity) = identity {
            let homes = self.probes.homes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((seen, home)) = homes.get(id) {
                if *seen == identity {
                    return Ok(home.clone());
                }
            }
        }
        let Some(line) = first_line(&path) else {
            return Ok(caller());
        };
        let header: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
        self.home_of_header(id, header, identity, true, limits)
    }

    /// Whether this workspace's prefix could be the home of `id`, judged
    /// from this host's files alone, with no request. The store migration
    /// asks it before [`CloudBackend::home_prefix`], so an anchor of another
    /// workspace costs it no listing (koto#985).
    ///
    /// It follows [`CloudBackend::home_prefix`]'s rule and answers false
    /// only where that rule can't settle on this prefix: the header records
    /// another prefix, or the prefix it would look in is another
    /// workspace's (the anchor's directory hashes there, or, with no
    /// directory recorded, the sync stamp names it), no candidate is this
    /// workspace's, and the sync stamp shows the session was pushed, so a
    /// listing would find its copy there. A session never pushed (an open
    /// cut off before its first push, say) has no copy to find, and
    /// `home_prefix` falls back to this workspace's prefix for it, so it
    /// answers true. A recorded directory that doesn't hash (a relative
    /// path) answers true too, as `home_prefix` takes it for this one.
    pub(crate) fn may_be_home_here(&self, id: &str) -> bool {
        let dir = self.local.session_dir(id);
        let Some(line) = first_line(&dir.join(state_file_name(id))) else {
            return true;
        };
        let header: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
        let field = |pointer: &str| {
            header
                .as_ref()
                .and_then(|h| h.pointer(pointer))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        if let Some(prefix) = field("/origin/store/prefix").filter(|p| is_workspace_prefix(p)) {
            return prefix == self.prefix;
        }
        let anchor = field("/execution_dir").or_else(|| field("/origin/anchor"));
        let anchored = anchor
            .as_deref()
            .and_then(|a| crate::session::local::prefix_for_workspace(Path::new(a)).ok());
        let stamped = Stamp::load(&dir).and_then(|s| {
            s.state_key
                .split('/')
                .next()
                .filter(|p| is_workspace_prefix(p))
                .map(str::to_string)
        });
        let own = if anchor.is_some() {
            anchored.clone()
        } else {
            stamped.clone()
        };
        let here = |p: &Option<String>| p.as_deref() == Some(self.prefix.as_str());
        match own {
            None => true,
            Some(own) if own == self.prefix => true,
            Some(_) => stamped.is_none() || here(&anchored) || here(&stamped),
        }
    }

    /// [`CloudBackend::home_prefix`]'s rule, applied to `header`.
    fn home_of_header(
        &self,
        id: &str,
        header: Option<serde_json::Value>,
        identity: Option<(u64, u64)>,
        cached: bool,
        limits: LookupLimits,
    ) -> Result<Home, Unlocated> {
        let dir = self.local.session_dir(id);
        let field = |pointer: &str| {
            header
                .as_ref()
                .and_then(|h| h.pointer(pointer))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        if let Some(prefix) = field("/origin/store/prefix").filter(|p| is_workspace_prefix(p)) {
            let home = Home {
                own_workspace: prefix == self.prefix,
                prefix,
                via: HomeSource::Recorded,
            };
            if let Some(identity) = identity {
                self.probes
                    .homes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.to_string(), (identity, home.clone()));
            }
            return Ok(home);
        }
        let anchor = field("/execution_dir").or_else(|| field("/origin/anchor"));
        match self.unrecorded_candidates(&dir, anchor.as_deref()) {
            Some(candidates) => self.locate(id, anchor, candidates, cached, limits),
            None => Ok(Home {
                prefix: self.prefix.clone(),
                own_workspace: true,
                via: HomeSource::Caller,
            }),
        }
    }

    /// The prefixes that may be the home of a session whose header records
    /// none, in the order they are asked: its `anchor` directory's, then the
    /// one the sync stamp in `dir` names. `None` when its home is this
    /// directory's prefix, with nothing to ask.
    fn unrecorded_candidates(&self, dir: &Path, anchor: Option<&str>) -> Option<Vec<String>> {
        let anchored =
            anchor.and_then(|a| crate::session::local::prefix_for_workspace(Path::new(a)).ok());
        let stamped = Stamp::load(dir).and_then(|s| {
            s.state_key
                .split('/')
                .next()
                .filter(|p| is_workspace_prefix(p))
                .map(str::to_string)
        });
        let own = if anchor.is_some() {
            anchored.clone()
        } else {
            stamped.clone()
        };
        if own? == self.prefix {
            return None;
        }
        let mut candidates: Vec<String> = anchored.into_iter().collect();
        if let Some(stamped) = stamped.filter(|s| !candidates.contains(s)) {
            candidates.push(stamped);
        }
        Some(candidates)
    }

    /// The prefixes this host's copy of `id` may have its home under, by the
    /// rule of [`CloudBackend::home_prefix`] and with no request: one, or the
    /// candidates a listing has to choose between. Empty with no local copy.
    pub(crate) fn local_home_candidates(&self, id: &str) -> Vec<String> {
        let dir = self.local.session_dir(id);
        let Some(line) = first_line(&dir.join(state_file_name(id))) else {
            return Vec::new();
        };
        let header: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
        let field = |pointer: &str| header.as_ref()?.pointer(pointer)?.as_str();
        if let Some(prefix) = field("/origin/store/prefix").filter(|p| is_workspace_prefix(p)) {
            return vec![prefix.to_string()];
        }
        let anchor = field("/execution_dir").or_else(|| field("/origin/anchor"));
        self.unrecorded_candidates(&dir, anchor)
            .unwrap_or_else(|| vec![self.prefix.clone()])
    }

    /// The home of `id`, a session that records no prefix, named from
    /// outside the directory its records name: the one of `candidates` (its
    /// anchor's prefix, then the prefix this host's sync stamp names, with
    /// no prefix twice) whose listing shows the session's state object.
    ///
    /// Each candidate is listed once per process when `cached`, with a delimiter, so the
    /// listing reads only the session's top level. Every listing is one
    /// bounded ask ([`probe_ask`]), and all of them together end within the
    /// deadline of `limits`, [`PROBE_DEADLINE`] at most; one with no answer
    /// by then is a listing that failed (koto#605). No candidate holding the
    /// state object, both holding one, and a listing that fails are
    /// [`Unlocated`], naming every candidate concerned. A listing alone
    /// can't say whose copy it found: the copy is the session's own only
    /// when it carries the local header's `session_id`, and the first pull
    /// checks that ([`CloudBackend::sync_pull_state`]), so locating it costs
    /// no extra fetch.
    fn locate(
        &self,
        id: &str,
        anchor: Option<String>,
        candidates: Vec<String>,
        cached: bool,
        limits: LookupLimits,
    ) -> Result<Home, Unlocated> {
        if let Some(answer) = self
            .probes
            .located
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .filter(|_| cached)
        {
            return answer.clone();
        }
        let unlocated = |fallback| Unlocated {
            session: id.to_string(),
            reason: UnlocatedReason::NoRecordedPrefix {
                anchor: anchor.clone(),
                fallback,
            },
        };
        let mut held = Vec::new();
        let mut failed = None;
        // One deadline for every candidate: a later one gets the time left.
        let run = LookupRun::new(limits);
        for candidate in &candidates {
            let session = format!("{candidate}/{}/", session_part(id));
            let state = format!("{session}{}", state_file_name(id));
            let bucket = self.probe_bucket();
            match probe_ask(run, move || bucket.list(session, Some("/".to_string()))) {
                Ok(pages) => {
                    if pages
                        .iter()
                        .flat_map(|page| page.contents.iter())
                        .any(|obj| obj.key == state)
                    {
                        held.push(candidate.clone());
                    }
                }
                Err(e) => {
                    failed = Some(Fallback::Unreadable {
                        prefix: candidate.clone(),
                        error: without_url_userinfo(&e.to_string()),
                    });
                    break;
                }
            }
        }
        let answer = match (failed, held.as_slice()) {
            (Some(fallback), _) => Err(unlocated(fallback)),
            // Never this directory's own, even when the stamp names its
            // prefix: a located copy is read strictly and never replaced.
            (None, [prefix]) => Ok(Home {
                own_workspace: false,
                prefix: prefix.clone(),
                via: HomeSource::Located,
            }),
            (None, []) => Err(unlocated(Fallback::NoCopy {
                candidates: candidates.clone(),
            })),
            (None, _) => Err(unlocated(Fallback::Ambiguous { prefixes: held })),
        };
        self.probes
            .located
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(cached.then(|| (id.to_string(), answer.clone())));
        answer
    }

    /// The refusal of a strict pull that found `home`'s copy missing
    /// (`found` is `None` and `missing`) or carrying `found` as its
    /// `session_id`: [`UnlocatedReason::RecordedCopyMismatch`] for a
    /// recorded home, and for a located one the fallback's own reason,
    /// naming the session's anchor as the place it still reads from.
    fn copy_mismatch(
        &self,
        id: &str,
        home: &Home,
        found: Option<String>,
        missing: bool,
    ) -> Unlocated {
        let prefix = home.prefix.clone();
        let reason = if home.via == HomeSource::Located {
            let header = first_line(&self.local.session_dir(id).join(state_file_name(id)))
                .and_then(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok());
            let anchor = header.as_ref().and_then(|h| {
                h.get("execution_dir")
                    .or_else(|| h.pointer("/origin/anchor"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
            let fallback = if missing {
                Fallback::NoCopy {
                    candidates: vec![prefix],
                }
            } else {
                Fallback::Mismatch { prefix, found }
            };
            UnlocatedReason::NoRecordedPrefix { anchor, fallback }
        } else {
            UnlocatedReason::RecordedCopyMismatch { prefix, found }
        };
        Unlocated {
            session: id.to_string(),
            reason,
        }
    }

    /// The home of session `id` and how it was found, confirmed against the
    /// bucket before anything is read or written, as a command that names a
    /// session does: [`CloudBackend::check_located_to_replace`], then
    /// [`CloudBackend::home_prefix`]. A recorded prefix wins. With no local
    /// copy, the session is found under this directory's prefix, or through
    /// a home pointer there whose named copy carries the pointer's
    /// `session_id` ([`CloudBackend::follow_home_pointer`]), or not at all.
    /// A session that records no prefix is located among its candidates.
    /// Nothing is pulled; every answer is kept for the process.
    ///
    /// Code that needs a session's one copy before it touches it, such as a
    /// replacement of the session in its working tree, calls this rather
    /// than repeat the steps.
    pub fn lookup_home(&self, id: &str) -> anyhow::Result<Home> {
        self.check_located_to_replace(id)?;
        self.home_prefix(id).map_err(anyhow::Error::new)
    }

    /// Follow the home pointer under this directory's prefix for `id`, a
    /// session with no local copy whose state this prefix doesn't hold,
    /// within the lookup `run`, on the lookup's `bucket`.
    ///
    /// The pointer is read from the bucket, so it is checked before any key
    /// is built from it: a pointer that doesn't parse, names no session id,
    /// or names a home that isn't a workspace prefix, or this one, is
    /// `Ok(None)`, and the lookup goes on as without one. The copy it names
    /// is taken only when its header carries the pointer's `session_id`;
    /// one that is missing or carries another is [`Unlocated`]
    /// ([`UnlocatedReason::PointerMismatch`]), with nothing read. A read
    /// that fails is `Err`. A home taken is kept for the process, and this
    /// prefix's probe is dropped, so the reads that follow go to the home.
    fn follow_home_pointer(
        &self,
        id: &str,
        run: LookupRun,
        bucket: &GatedBucket,
    ) -> anyhow::Result<Option<Home>> {
        let key = home_pointer_key(&self.prefix, id);
        let Some(bytes) = lookup_get(run, bucket, &key, None)? else {
            return Ok(None);
        };
        let Ok(pointer) = serde_json::from_slice::<HomePointer>(&bytes) else {
            return Ok(None);
        };
        if !is_workspace_prefix(&pointer.home)
            || pointer.home == self.prefix
            || pointer.session_id.is_empty()
        {
            return Ok(None);
        }
        let state = format!(
            "{}/{}/{}",
            pointer.home,
            session_part(id),
            state_file_name(id)
        );
        let found = lookup_get(run, bucket, &state, Some(DELETE_HEADER_BYTES))?
            .and_then(|header| header_session_id(&header))
            .filter(|found| !found.is_empty());
        if found.as_deref() != Some(pointer.session_id.as_str()) {
            return Err(anyhow::Error::new(Unlocated {
                session: id.to_string(),
                reason: UnlocatedReason::PointerMismatch {
                    prefix: pointer.home,
                    expected: pointer.session_id,
                    found,
                },
            }));
        }
        let home = Home {
            prefix: pointer.home,
            own_workspace: false,
            via: HomeSource::Pointer,
        };
        self.probes
            .pointed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), home.clone());
        self.forget_probe(id);
        Ok(Some(home))
    }

    /// PUT session `id`'s home pointer under `at`, the prefix of a directory
    /// the session was set to run in, naming `home` and `session_id`
    /// ([`HomePointer`]): a host running there with no copy of the session
    /// finds it by name through it ([`CloudBackend::follow_home_pointer`]).
    /// Fails unless the bucket confirms it. The key is built from checked
    /// parts only.
    pub(crate) fn put_home_pointer(
        &self,
        id: &str,
        at: &str,
        home: &str,
        session_id: &str,
    ) -> anyhow::Result<()> {
        use crate::session::validate::validate_session_id;

        self.refuse_if_read_only("writing a home pointer")?;
        anyhow::ensure!(
            is_workspace_prefix(at)
                && is_workspace_prefix(home)
                && validate_session_id(id).is_ok()
                && !session_id.is_empty(),
            "the home pointer for '{id}' under '{at}' can't be built: a prefix or a name doesn't \
             check out"
        );
        let body = serde_json::to_vec(&HomePointer {
            home: home.to_string(),
            session_id: session_id.to_string(),
        })?;
        let key = home_pointer_key(at, id);
        self.bucket.put_object(&key, &body).map_err(|e| {
            anyhow::anyhow!("PUT {key} failed: {}", without_url_userinfo(&e.to_string()))
        })?;
        Ok(())
    }

    /// Delete the home pointers this host's copy of `id` lists in its
    /// header (`origin.pointers`), as [`CloudBackend::delete_home_pointers`]
    /// does. A copy with no header, or a header listing none, deletes
    /// nothing.
    fn delete_local_header_pointers(&self, id: &str) -> Vec<String> {
        let Some(header) = first_line(&self.local.session_dir(id).join(state_file_name(id)))
            .and_then(|line| {
                serde_json::from_str::<crate::engine::types::StateFileHeader>(line.trim()).ok()
            })
        else {
            return Vec::new();
        };
        let pointers = header.origin.map(|o| o.pointers).unwrap_or_default();
        if pointers.is_empty() || header.session_id.is_empty() {
            return Vec::new();
        }
        self.delete_home_pointers(id, &pointers, &header.session_id)
    }

    /// Delete the home pointers of `id` under each of `prefixes` (its
    /// header's `origin.pointers`) that name `session_id`, so a pointer to
    /// a removed session doesn't outlive it. A pointer that is missing, or
    /// names another session (one created later under the same name and
    /// moved there), is left alone. Returns the keys whose read or delete
    /// failed.
    fn delete_home_pointers(&self, id: &str, prefixes: &[String], session_id: &str) -> Vec<String> {
        let mut remaining = Vec::new();
        for prefix in prefixes.iter().filter(|p| is_workspace_prefix(p)) {
            let key = home_pointer_key(prefix, id);
            let names_this = match self.get_object_if_present(&key) {
                Ok(Some(bytes)) => serde_json::from_slice::<HomePointer>(&bytes)
                    .is_ok_and(|pointer| pointer.session_id == session_id),
                Ok(None) => false,
                Err(e) => {
                    eprintln!("koto: reading {key} failed: {e:#}");
                    remaining.push(key);
                    continue;
                }
            };
            if names_this {
                if let Err(e) = self.delete_object(&key) {
                    eprintln!(
                        "koto: deleting {} failed: {}",
                        key,
                        without_url_userinfo(&e.to_string())
                    );
                    remaining.push(key);
                }
            }
        }
        remaining
    }

    /// The prefix every key of `id` is built under: its home
    /// ([`CloudBackend::home_prefix`]), or this directory's prefix for a
    /// session with none, as before. The commands that name a session
    /// refuse one with no home before they get here
    /// ([`CloudBackend::check_located`]).
    pub(crate) fn home(&self, id: &str) -> String {
        self.home_and_own(id).0
    }

    /// [`CloudBackend::home`] of `id`, and whether it is this directory's
    /// own prefix, from one lookup. A session whose home isn't found counts
    /// as this directory's.
    pub(crate) fn home_and_own(&self, id: &str) -> (String, bool) {
        match self.home_prefix(id) {
            Ok(home) => (home.prefix, home.own_workspace),
            Err(_) => (self.prefix.clone(), true),
        }
    }

    /// [`CloudBackend::home_and_own`] for a read with a deadline: each
    /// listing the lookup needs is waited for at most `ask`, and all of
    /// them together at most `whole`, neither longer than a probe's own
    /// limits ([`PROBE_DEADLINE`]). `Err` is a lookup that failed or ran
    /// out of time, and `Ok(None)` one that found two copies, neither known
    /// to be the session's. One that found no copy counts as this
    /// directory's, as it does for `home_and_own`.
    ///
    /// The answer is kept for the rest of the command, a failure included:
    /// after a lookup that ran out of the time given here, `home` and
    /// `home_and_own` answer with this directory's prefix and don't ask
    /// again.
    pub(crate) fn home_within(
        &self,
        id: &str,
        ask: std::time::Duration,
        whole: std::time::Duration,
    ) -> Result<Option<(String, bool)>, String> {
        let limits = LookupLimits {
            ask_deadline: self.probes.limits.ask_deadline.min(ask),
            deadline: self.probes.limits.deadline.min(whole),
            ..self.probes.limits
        };
        let unlocated = match self.home_prefix_in(id, limits) {
            Ok(home) => return Ok(Some((home.prefix, home.own_workspace))),
            Err(unlocated) => unlocated,
        };
        match &unlocated.reason {
            UnlocatedReason::NoRecordedPrefix { fallback, .. } => match fallback {
                Fallback::NoCopy { .. } => Ok(Some((self.prefix.clone(), true))),
                Fallback::Ambiguous { .. } => Ok(None),
                Fallback::Unreadable { error, .. } => Err(error.clone()),
                Fallback::Mismatch { .. } => Err(unlocated.to_string()),
            },
            _ => Err(unlocated.to_string()),
        }
    }

    /// PUT the holds pointer `body` naming `workflow` under anchor
    /// `anchor`, at `<Ap>/<anchor>/ctx/koto/holds/<Wp>/<workflow>`: `Ap` is
    /// the anchor's home, `Wp` the prefix the workflow's header records, so
    /// two workspaces sharing an anchor name keep their pointers apart. A
    /// header that records none was written by an older koto, and this
    /// directory's prefix stands in. Fails unless the bucket confirms the
    /// write in the time `put` gives it; a failure of the bucket's, a lookup
    /// of `Ap` that failed included, is a
    /// [`PointerRefused`](crate::session::anchor::PointerRefused).
    ///
    /// `Ok(false)` when `put` is [`PointerPut::Missing`] and the bucket has a
    /// pointer there by now, which stays as it is. A bucket that answers 501
    /// to the condition gets the write without it, as a push of the state
    /// does.
    ///
    /// [`PointerPut::Missing`]: crate::session::anchor::PointerPut::Missing
    ///
    /// The key is built from checked parts only. The object sits outside the
    /// anchor's manifest, as the pin record does, so no sync copies it back
    /// or counts it as context.
    pub(crate) fn put_holds_pointer(
        &self,
        anchor: &str,
        workflow: &str,
        body: &[u8],
        put: crate::session::anchor::PointerPut,
    ) -> anyhow::Result<bool> {
        use crate::session::anchor::{PointerPut, PointerRefused, PointerWait, POINTER_WAIT};
        use crate::session::continues_bucket::is_workspace_prefix;
        use crate::session::validate::validate_session_id;

        self.refuse_if_read_only("writing a holds pointer")?;
        // Before the lookup below, which may ask the bucket.
        if crate::session::store_context::offline() {
            return Err(PointerRefused::new(
                "--offline was given, so the pointer wasn't sent to the bucket",
            )
            .into());
        }
        // Not cut short by `put`'s time: a lookup that ran out of time is
        // remembered, and the activity event a tick writes next would then
        // go under this directory's prefix. One that failed leaves the
        // pointer owed: this directory's prefix would be a guess, a read may
        // not find the pointer there, and a later lookup can still answer.
        // One that answered, but with no copy or with two, has nothing more
        // to say later, so this directory's prefix stands in.
        let anchor_prefix =
            match self.home_within(anchor, std::time::Duration::MAX, std::time::Duration::MAX) {
                // This directory's prefix too when no copy was found.
                Ok(Some((prefix, _))) => prefix,
                // Two copies, neither known to be the anchor's.
                Ok(None) => self.prefix.clone(),
                Err(e) => {
                    return Err(
                        PointerRefused::new(&format!("looking up the anchor failed: {e}")).into(),
                    )
                }
            };
        let bucket = match put {
            PointerPut::Own(PointerWait::Full) => self.bucket.clone(),
            PointerPut::Own(PointerWait::Short) => self
                .bucket
                .ending_at(std::time::Instant::now() + POINTER_WAIT),
            PointerPut::Missing { until } => self.bucket.ending_at(until),
        };
        let workflow_prefix = crate::session::anchor::recorded_prefix(&self.local, workflow)
            .unwrap_or_else(|| self.prefix.clone());
        anyhow::ensure!(
            is_workspace_prefix(&anchor_prefix)
                && is_workspace_prefix(&workflow_prefix)
                && validate_session_id(anchor).is_ok()
                && validate_session_id(workflow).is_ok(),
            "the holds pointer for '{workflow}' under '{anchor}' can't be built: a prefix or a \
             name doesn't check out"
        );
        let key = format!(
            "{anchor_prefix}/{anchor}/ctx/{}/{}/{workflow}",
            crate::session::anchor::HOLDS_AREA,
            workflow_prefix
        );
        let sent = match put {
            PointerPut::Own(_) => bucket.put_object(&key, body),
            PointerPut::Missing { .. } => {
                let mut headers = http::HeaderMap::new();
                headers.insert(
                    http::header::IF_NONE_MATCH,
                    http::HeaderValue::from_static("*"),
                );
                match bucket.put_object_with_headers(&key, body, Some(headers)) {
                    Err(e) if is_precondition_failed(&e) => return Ok(false),
                    Err(S3Error::HttpFailWithBody(501, _)) => bucket.put_object(&key, body),
                    sent => sent,
                }
            }
        };
        sent.map_err(|e| {
            PointerRefused::new(&format!(
                "PUT {key} failed: {}",
                without_url_userinfo(&e.to_string())
            ))
        })?;
        Ok(true)
    }

    /// Take back a refusal of the bucket's version floor that only a holds
    /// pointer met: the command's answer names the pointer instead. A write
    /// after it asks for the floor again, and a refusal it meets counts.
    pub(crate) fn drop_floor_refusal(&self) {
        if crate::session::floor::drop_refusal() {
            if let Some(guard) = self.bucket.floor_guard() {
                guard.drop_answer();
            }
        }
    }

    /// How long a listing made on this host stands in for a new one
    /// (`session.cloud.check_window_secs`).
    pub(crate) fn check_window(&self) -> std::time::Duration {
        self.probes.window
    }

    /// Whether `id`'s home is this directory's own prefix
    /// ([`CloudBackend::home_and_own`]).
    fn home_is_own(&self, id: &str) -> bool {
        self.home_and_own(id).1
    }

    /// S3 key of a session's migration marker under this backend's prefix.
    fn marker_key(&self, id: &str) -> String {
        format!("{}{}", self.session_prefix(id), MIGRATED_MARKER)
    }

    // -----------------------------------------------------------------
    // Freshness (koto#428): see `crate::session::sync_stamp`.
    // -----------------------------------------------------------------

    /// S3 key of a session's context manifest.
    fn manifest_key(&self, id: &str) -> String {
        format!("{}ctx/manifest.json", self.session_prefix(id))
    }

    /// One listing of `id`'s prefix: whether the migration marker is there,
    /// and the bucket's ETags for the state file and the manifest. Asked
    /// once per session per process; [`CloudBackend::forget_probe`] drops
    /// the answer after this process writes the session.
    ///
    /// An object listed without an ETag reads as present with an empty one,
    /// which no stamp matches, so it is always fetched. A listing that
    /// failed fails every later probe of `id` in the process without a
    /// request: an unreachable bucket costs a process one failed listing,
    /// not one per read.
    fn probe(&self, id: &str) -> anyhow::Result<sync_stamp::Probe> {
        self.probe_for(id, true).map(|(probe, _)| probe)
    }

    /// [`CloudBackend::probe`], with whether the answer was another koto
    /// process's listing, reused for the check window (koto#439). Only a
    /// read takes a shared answer (`allow_shared`); a write's probe is a
    /// listing this process made, as it always was.
    ///
    /// The listing is one bounded ask ([`probe_ask`]) that ends within
    /// [`PROBE_DEADLINE`], counted from when it starts, so a bucket that
    /// accepts the request and never answers fails the probe in about 10 s
    /// rather than holding the command for a minute (koto#605).
    fn probe_for(&self, id: &str, allow_shared: bool) -> anyhow::Result<ProbeAnswer> {
        check_session_name(id)?;
        self.probe_with(id, allow_shared, |prefix| {
            let run = LookupRun::new(self.probes.limits);
            let bucket = self.probe_bucket();
            probe_ask(run, move || bucket.list(prefix, None))
        })
    }

    /// The bucket the probe path's reads ask on: a copy of the sync bucket
    /// with [`LOOKUP_REQUEST_TIMEOUT`] as its request timeout
    /// ([`lookup_bucket`]), so a read koto stopped waiting for ends by
    /// itself sooner. The sync bucket itself if the copy can't be made;
    /// [`bounded_ask`] is the bound either way.
    fn probe_bucket(&self) -> GatedBucket {
        lookup_bucket(&self.bucket).unwrap_or_else(|_| self.bucket.clone())
    }

    /// [`CloudBackend::probe_for`], with the listing of `id`'s prefix made
    /// by `list` when no answer is kept: one bounded ask
    /// ([`CloudBackend::probe_for`]), or a lookup's bounded listing
    /// ([`CloudBackend::located_probe`]).
    fn probe_with(
        &self,
        id: &str,
        allow_shared: bool,
        list: impl FnOnce(String) -> Result<Vec<s3::serde_types::ListBucketResult>, S3Error>,
    ) -> anyhow::Result<ProbeAnswer> {
        if let Some(answer) = self
            .probes
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .filter(|answer| allow_shared || !answer.as_ref().is_some_and(|(_, shared)| *shared))
        {
            return answer.clone().ok_or_else(|| {
                anyhow::anyhow!("listing {} failed earlier", self.session_prefix(id))
            });
        }
        // Another koto process on this host listed the session within the
        // check window: its answer stands in for a new listing (koto#439).
        let dir = self.local.session_dir(id);
        let now = std::time::SystemTime::now();
        if allow_shared {
            if let Some(shared) = sync_stamp::load_check(
                &dir,
                &self.bucket.url(),
                &self.state_key(id),
                self.probes.window,
                now,
            ) {
                self.probes
                    .answers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.to_string(), Some((shared.clone(), true)));
                return Ok((shared, true));
            }
        }
        let prefix = self.session_prefix(id);
        let results = match list(prefix.clone()) {
            Ok(results) => results,
            Err(e) => {
                self.probes
                    .answers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.to_string(), None);
                return Err(anyhow::Error::new(ListingFailed { prefix, source: e }));
            }
        };
        Ok((self.record_probe(id, &results, now), false))
    }

    /// The probe a listing of `id`'s prefix answered, kept as this process's
    /// answer for `id` and, with a check window, for this host's other
    /// processes.
    fn record_probe(
        &self,
        id: &str,
        results: &[s3::serde_types::ListBucketResult],
        now: std::time::SystemTime,
    ) -> sync_stamp::Probe {
        let (marker, state, manifest) = (
            self.marker_key(id),
            self.state_key(id),
            self.manifest_key(id),
        );
        let pointer = format!("{}{HOME_POINTER}", self.session_prefix(id));
        let mut probe = sync_stamp::Probe::default();
        for obj in results.iter().flat_map(|page| page.contents.iter()) {
            let etag = || {
                Some(
                    obj.e_tag
                        .as_deref()
                        .map(sync_stamp::normalize_etag)
                        .unwrap_or_default(),
                )
            };
            if obj.key == marker {
                probe.marker = true;
            } else if obj.key == state {
                probe.state_etag = etag();
            } else if obj.key == manifest {
                probe.manifest_etag = etag();
            } else if obj.key == pointer {
                probe.pointer = true;
            }
        }
        if !self.probes.window.is_zero() {
            sync_stamp::save_check(
                &self.local.session_dir(id),
                &self.bucket.url(),
                &self.state_key(id),
                &probe,
                now,
            );
        }
        self.probes
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), Some((probe.clone(), false)));
        probe
    }

    /// Start a tick of `id`: write the id its commands read as the current
    /// tick ([`CloudBackend::current_tick`]). Nothing is written for a
    /// session the local guard refuses (an import of it is pending, or it is
    /// the other side of a same-host import): the tick refuses it before
    /// touching it.
    ///
    /// Only the id [`CloudBackend::mint_tick`] gave this process is written.
    /// With none minted for `id` nothing is: a fresh id made here would be
    /// one the tick's own earlier reads never used, so its commands would
    /// take reads the tick already made as another tick's.
    pub fn begin_tick(&self, id: &str) {
        if self.local_guard(id).is_ok() {
            if let Some(tick) = minted_tick(id) {
                sync_stamp::write_tick_id(&self.local.session_dir(id), &tick);
            }
        }
    }

    /// Give the tick of `id` this process is about to run its id, without
    /// writing it: the tick's own reads use it from here on
    /// ([`CloudBackend::current_tick`]), and [`CloudBackend::begin_tick`]
    /// writes it for the tick's commands once the tick is past its
    /// refusals, so a refused tick leaves no `cloud-tick.id`.
    pub fn mint_tick(&self, id: &str) {
        *MINTED_TICK.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((id.to_string(), sync_stamp::new_tick_id()));
    }

    /// Drop this process's probe of `id`, and the check this host's other
    /// processes would reuse, after a write that changed what the bucket
    /// holds for it.
    fn forget_probe(&self, id: &str) {
        self.probes
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        sync_stamp::forget_check(&self.local.session_dir(id));
    }

    /// After this host pushed `id`'s manifest: drop the probe, and forget the
    /// manifest cached beside the session, so no later read, in this process
    /// or another command of the same tick, takes the manifest from before
    /// the push. The next read fetches the manifest again.
    fn forget_remote_manifest(&self, id: &str) {
        self.forget_probe(id);
        if let Some(mut stamp) = self.stamp(id) {
            if stamp.manifest_etag.take().is_some() {
                stamp.save(&self.local.session_dir(id));
            }
        }
    }

    /// `id`'s stamp, when it is for `id`'s state key.
    fn stamp(&self, id: &str) -> Option<Stamp> {
        Stamp::load(&self.local.session_dir(id)).filter(|s| s.state_key == self.state_key(id))
    }

    /// The id of the tick this process runs under, read from the ticked
    /// session's directory; `None` outside a tick.
    fn current_tick(&self) -> Option<String> {
        let tick = self.enclosing_tick()?;
        minted_tick(&tick).or_else(|| sync_stamp::tick_id(&self.local.session_dir(&tick)))
    }

    /// Whether the current tick already checked `id` against the bucket and
    /// its local state file is still the bytes it checked: the tick is the
    /// freshness window, so no request is made.
    ///
    /// With `batch_counts`, which only a read passes, `id`'s own tick or a
    /// command it runs is fresh too while its batch is open: the writes of
    /// the tick and its commands (koto#548), kept in that batch, are what
    /// changed the local copy, not the bucket, and the tick checks the
    /// bucket again before it pushes them (koto#439). A
    /// write doesn't pass it, so each write still checks for a migration
    /// marker that landed during the tick. A process in a write window
    /// defers too, but runs under no tick, so it is never fresh here.
    fn tick_fresh(&self, id: &str, stamp: Option<&Stamp>, batch_counts: bool) -> bool {
        let Some(stamp) = stamp else {
            return false;
        };
        let Some(tick) = self.current_tick() else {
            return false;
        };
        if stamp.verified_tick.as_deref() != Some(tick.as_str()) {
            return false;
        }
        if batch_counts && self.defers(id) && self.journal(id).is_open() {
            return true;
        }
        let path = self.local.session_dir(id).join(state_file_name(id));
        std::fs::read(path).is_ok_and(|bytes| stamp.matches(&bytes))
    }

    /// Stamp `id` with the current tick, after a probe found its local copy
    /// current.
    fn mark_verified(&self, id: &str, mut stamp: Stamp) {
        let previous_tick = stamp.verified_tick.take();
        stamp.verified_tick = self.current_tick();
        self.drop_unchecked_manifest_etag(id, &mut stamp, previous_tick.as_deref());
        stamp.save(&self.local.session_dir(id));
    }

    /// Drop `stamp`'s manifest ETag, which `stamp` is about to carry into
    /// its `verified_tick`, unless that tick checked it. A stamp that
    /// carries the current tick is trusted for the rest of the tick, the
    /// manifest ETag and the copy beside it included
    /// ([`CloudBackend::prime_manifest`]), without asking the bucket, and
    /// another host may have moved the manifest since this host last wrote
    /// or read it. [`CloudBackend::mark_verified`] and
    /// [`CloudBackend::record_synced`], the two places that set
    /// `verified_tick`, call this; a new one must too.
    ///
    /// With this process's listing of `id` in hand, the ETag stays only if
    /// the listing shows the same one; a listing with no manifest drops it.
    /// Without one, as after a push ([`CloudBackend::put_state`] drops the
    /// listing first, and a flush pushes without pulling), it stays only if
    /// the stamp it replaces, `previous_tick`, was already the current
    /// tick's, or if the stamp carries no tick and nothing trusts it
    /// unasked. Dropping an ETag costs the next read one manifest fetch;
    /// keeping a wrong one would have the tick read a manifest the bucket no
    /// longer holds.
    fn drop_unchecked_manifest_etag(
        &self,
        id: &str,
        stamp: &mut Stamp,
        previous_tick: Option<&str>,
    ) {
        let listed = self
            .probes
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .flatten();
        let checked = match listed {
            Some((probe, _)) => stamp.manifest_etag == probe.manifest_etag,
            None => {
                stamp.verified_tick.is_none() || previous_tick == stamp.verified_tick.as_deref()
            }
        };
        if !checked {
            stamp.manifest_etag = None;
        }
    }

    /// Stamp `id` as holding `bytes`, which the bucket holds under `etag`:
    /// after a pull or a push of its state file.
    ///
    /// `indexed` is what [`CloudBackend::ensure_indexed`] returned for a
    /// push; a pull passes `false`, so it keeps what the previous stamp for
    /// the key said and never marks a copy indexed that this host hasn't
    /// written the entry for.
    fn record_synced(&self, id: &str, etag: Option<&str>, bytes: &[u8], indexed: bool) {
        let dir = self.local.session_dir(id);
        let previous = self.stamp(id);
        let carried = previous.as_ref().is_some_and(|p| p.indexed);
        let mut stamp = match etag.filter(|e| !e.is_empty()) {
            Some(etag) => {
                let mut stamp =
                    Stamp::for_bytes(previous.as_ref(), &self.state_key(id), etag, bytes);
                stamp.verified_tick = self.current_tick();
                let previous_tick = previous.as_ref().and_then(|p| p.verified_tick.as_deref());
                self.drop_unchecked_manifest_etag(id, &mut stamp, previous_tick);
                stamp
            }
            // No ETag to compare with: drop the stamp, so the next read
            // fetches the state file.
            None => Stamp {
                state_key: self.state_key(id),
                manifest_etag: previous.and_then(|p| p.manifest_etag),
                ..Stamp::default()
            },
        };
        stamp.indexed = indexed || carried;
        stamp.save(&dir);
    }

    /// Make sure the name-index entry of `id`'s copy is in the bucket
    /// before its state object goes up ([`crate::session::name_index`]): PUT
    /// it unless the stamp says it is there, or the bucket already refused
    /// it in this process. Returns whether the entry is now known to be
    /// there, for [`CloudBackend::record_synced`].
    fn ensure_indexed(&self, id: &str) -> anyhow::Result<bool> {
        if self.stamp(id).is_some_and(|s| s.indexed) {
            return Ok(true);
        }
        if offline(id) {
            return Ok(false);
        }
        self.write_entry(id, &self.home(id))
    }

    /// PUT the empty entry `koto-names/<name>/<prefix>`. `Ok(true)` when it
    /// went up; `Ok(false)` when the push may go on without it.
    ///
    /// A transient failure is returned as a failed state PUT would be, so
    /// the push is owed. A refusal (403) reads the declaration once: on a
    /// bucket that reads undeclared, nothing yet trusts the index, so the
    /// push warns and goes on with the entry owed; on a declared bucket, or
    /// one whose declaration can't be read, the push fails, since a
    /// declared bucket would otherwise read this copy as missing.
    fn write_entry(&self, name: &str, prefix: &str) -> anyhow::Result<bool> {
        use crate::session::name_index::DeclarationRead;

        // Only a made-up prefix, never one koto derives or records, fails
        // here; such a copy can't be indexed and is pushed as before.
        let Ok(key) = name_index::entry_key(name, prefix) else {
            return Ok(false);
        };
        let refused = || {
            self.probes
                .entries_refused
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        if refused().contains(&key) {
            return Ok(false);
        }
        // The entry is the session's optional `name_index` class
        // ([`crate::session::owed`]): owed while the bucket lacks it.
        let dir = self.local.session_dir(name);
        match self.bucket.put_object(&key, b"") {
            Ok(_) => {
                if let Err(e) = owed::clear(&dir, OwedClass::NameIndex) {
                    eprintln!(
                        "warning: cloud sync: recording what the bucket confirmed failed: {e:#}"
                    );
                }
                Ok(true)
            }
            Err(S3Error::HttpFailWithBody(403, _)) => {
                owed::mark_failed(&dir, OwedClass::NameIndex);
                let found = match name_index::read_declaration(&self.bucket) {
                    DeclarationRead::Absent => {
                        eprintln!(
                            "warning: cloud sync: the bucket refused the name-index entry {} \
                             for session '{}', so the push goes on and the entry is owed to a \
                             later push",
                            key, name
                        );
                        refused().insert(key);
                        return Ok(false);
                    }
                    DeclarationRead::Present => format!(
                        "the bucket declares its name index complete ({})",
                        name_index::DECLARATION_KEY
                    ),
                    DeclarationRead::Unreadable(why) => format!(
                        "whether the bucket declares its name index complete couldn't be read \
                         ({})",
                        why
                    ),
                };
                // A 403: the push's typed failure reads it as refused
                // credentials.
                Err(BucketRequestFailed::with_reason(
                    PushReason::CredentialsRejected,
                    format!(
                        "cloud sync: the bucket refused the name-index entry {} for session \
                         '{}', and {}: these credentials need PUT permission under {} to push",
                        key,
                        name,
                        found,
                        name_index::ENTRY_ROOT
                    ),
                ))
            }
            Err(e) => {
                owed::mark_failed(&dir, OwedClass::NameIndex);
                Err(e).with_context(|| format!("S3 PUT failed for key: {}", key))
            }
        }
    }

    /// PUT `id`'s state file and stamp what went up, only over the copy
    /// this host last synced (koto#477).
    ///
    /// The PUT carries `If-Match` on the stamp's ETag when the stamp is for
    /// this key, else `If-None-Match: *`, so a copy that moved underneath the
    /// push is never overwritten. Each time the precondition fails, the
    /// bucket's copy is fetched and compared with `data`
    /// ([`state_log::compare`]):
    ///
    /// - A copy that holds every event of `data` and more needs nothing, and
    ///   the push is done.
    /// - A copy whose every event `data` holds, or another session's under
    ///   the same name, is replaced: the PUT is sent again on that copy's
    ///   ETag.
    /// - When the copy is gone, the PUT is sent again, only where no object
    ///   is.
    /// - When each side holds an event the other lacks, the push refuses
    ///   with a `session conflict`.
    /// - A copy that can't be fetched fails the push with an error that says
    ///   so, since nothing is known about how the two logs stand.
    ///
    /// Only the copy's whole lines count, whatever part of an event it ends
    /// in.
    ///
    /// After [`STATE_PUT_TRIES`] refused PUTs whose copies never diverged, a
    /// last copy that is `data` byte for byte ends the push as done; otherwise
    /// it fails as [`PushReason::Unreachable`] and stays owed.
    ///
    /// `stamped` is the state ETag this host had recorded synced. A caller
    /// that reads the local log reads the stamp first: read after the bytes, a stamp another process on this host
    /// recorded in between would name a copy that already holds more than
    /// `data`, and the conditional PUT would write the shorter log over it.
    fn put_state_stamped(
        &self,
        id: &str,
        data: &[u8],
        stamped: Option<String>,
    ) -> anyhow::Result<()> {
        let key = self.state_key(id);
        self.refuse_if_read_only(&format!("S3 PUT of {}", key))?;
        self.refuse_if_offline(&key)?;
        let indexed = self.ensure_indexed(id)?;
        // A copy the session's successor fenced refuses the push as
        // `session_superseded`, not as a conflict to resolve.
        let refused = |remote: &[u8]| {
            supersede::superseded_refusal(id, data, remote).unwrap_or_else(|| {
                state_log::conflict(id, &key, "the push was refused", data, remote)
            })
        };
        let mut sent = self.put_state_if(&key, data, stamped.as_deref());
        if sent
            .as_ref()
            .is_err_and(|e| matches!(e, S3Error::HttpFailWithBody(501, _)))
        {
            // A provider that doesn't implement conditional writes: push as
            // before, without the check, and say so.
            eprintln!(
                "warning: cloud sync: the bucket doesn't support conditional writes, so the push \
                 of session '{}' couldn't check that its copy hadn't moved",
                id
            );
            sent = self.bucket.put_object(&key, data);
        }
        let mut tries = 1;
        while sent.as_ref().is_err_and(is_precondition_failed) {
            // The copy moved, or appeared, since this host last saw it.
            let current = self
                .fetch_state_with_etag(&key)?
                .map(|(remote, etag)| (whole_lines(remote), etag));
            let last = tries == STATE_PUT_TRIES;
            if let Some((copy, _)) = &current {
                let remote = &copy.data;
                // The push holds every event the copy has: more of them, or
                // the same under a header this host rewrote. Another
                // session's copy under the name (a re-created session) is
                // replaced too, but only under this directory's own prefix:
                // a home found any other way never has another workspace's
                // session written over.
                let order = state_log::compare(data, remote);
                if order == state_log::LogOrder::RemoteExtends
                    || (last && order == state_log::LogOrder::Same && !copy.left_out)
                {
                    // The bucket already holds every event of this push,
                    // most often with more after them: another process
                    // pushed a longer log first, often one on this host
                    // settling what a concurrent write left owed. Nothing
                    // of this push is missing from the bucket, so it is
                    // done, and writing it would drop the events the bucket
                    // has beyond it. This host's stamp still names its
                    // older copy, so the next push reads the bucket again
                    // before it writes. A copy equal to the push is PUT
                    // again while there is a try left, which stamps it.
                    return Ok(());
                }
                let replaces = match order {
                    state_log::LogOrder::Same
                    | state_log::LogOrder::LocalExtends
                    | state_log::LogOrder::HeaderOnly => true,
                    state_log::LogOrder::Unrelated => self.home_is_own(id),
                    _ => false,
                };
                if !replaces {
                    return Err(refused(remote));
                }
            }
            if last {
                // Nothing diverged: the log is owed, and the next push of
                // the session carries it.
                return Err(BucketRequestFailed::with_reason(
                    PushReason::Unreachable,
                    format!(
                        "the bucket's copy at {key} kept changing: {STATE_PUT_TRIES} tries to \
                         push the state log of session '{id}' each found that the copy had \
                         changed or was gone. The log is kept on this host and still owed to \
                         the bucket"
                    ),
                ));
            }
            tries += 1;
            let etag = current.as_ref().map(|(_, etag)| etag.as_str());
            sent = self.put_state_if(&key, data, etag);
        }
        let response = sent.with_context(|| format!("S3 PUT failed for key: {}", key))?;
        self.forget_probe(id);
        let etag = response_etag(&response);
        self.record_synced(id, etag.as_deref(), data, indexed);
        self.put_summary(id, data, etag.as_deref());
        Ok(())
    }

    /// PUT `<home>/<id>/summary.json` for the state `data` the bucket now
    /// holds under `state_etag`, after a push of the session's own state
    /// ([`crate::session::summary`]). Internal sessions get none. A failed
    /// PUT warns and never fails the push: the state is already in the
    /// bucket. It leaves [`sync_stamp::SUMMARY_OWED_FILE`] in the session's
    /// local directory, so the next flush writes the summary even when the
    /// state didn't change ([`CloudBackend::put_owed_summary`]); a PUT that
    /// succeeds removes it.
    fn put_summary(&self, id: &str, data: &[u8], state_etag: Option<&str>) {
        use crate::session::summary::{SessionSummary, SUMMARY_FILE};
        if self.probes.read_only {
            return;
        }
        let home = self.home(id);
        let dir = self.local.session_dir(id);
        if offline(id) {
            // Owed, with no request: the next push writes it.
            mark_summary_owed(&dir);
            return;
        }
        let Some(summary) =
            SessionSummary::build(id, &home, data, &dir, state_etag.unwrap_or_default())
        else {
            clear_summary_owed(&dir);
            return;
        };
        let key = format!("{}/{}/{}", home, session_part(id), SUMMARY_FILE);
        match self.bucket.put_object(&key, &summary.to_bytes()) {
            Ok(_) => clear_summary_owed(&dir),
            Err(e) => {
                eprintln!(
                    "warning: cloud sync: publishing the summary of session '{}' to {} failed: {}",
                    id,
                    key,
                    without_url_userinfo(&e.to_string())
                );
                mark_summary_owed(&dir);
            }
        }
    }

    /// The summary a failed PUT left owed ([`sync_stamp::SUMMARY_OWED_FILE`]),
    /// PUT for the local state file and the state ETag this host last
    /// synced, by a flush that has no state to push. No state file goes up,
    /// and with nothing owed nothing is asked of the bucket. The ETag names the
    /// stamped bytes only, so a local state file that isn't them (by length
    /// and SHA-256) keeps the mark and PUTs nothing: the push that sends
    /// those bytes writes their summary.
    fn put_owed_summary(&self, id: &str) {
        let dir = self.local.session_dir(id);
        if self.probes.read_only || !summary_owed(&dir) {
            return;
        }
        let Ok(log) = std::fs::read(dir.join(state_file_name(id))) else {
            clear_summary_owed(&dir);
            return;
        };
        // The stamp is of what a push sent.
        let data = whole_lines(log).data;
        let Some(stamp) = self.stamp(id).filter(|s| s.matches(&data)) else {
            return;
        };
        self.put_summary(id, &data, stamp.state_etag.as_deref());
    }

    /// One PUT of a state file: on `etag` when given, else only where no
    /// object is.
    fn put_state_if(
        &self,
        key: &str,
        data: &[u8],
        etag: Option<&str>,
    ) -> Result<s3::request::ResponseData, S3Error> {
        let mut headers = http::HeaderMap::new();
        let (name, value) = match etag.filter(|e| !e.is_empty()) {
            Some(etag) => (http::header::IF_MATCH, format!("\"{}\"", etag)),
            None => (http::header::IF_NONE_MATCH, "*".to_string()),
        };
        if let Ok(value) = http::HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
        self.bucket
            .put_object_with_headers(key, data, Some(headers))
    }

    /// GET a state file and its ETag, for a push whose precondition failed;
    /// `None` when the object is gone.
    fn fetch_state_with_etag(&self, key: &str) -> anyhow::Result<Option<(Vec<u8>, String)>> {
        match self.bucket.get_object(key) {
            Ok(response) if response.status_code() == 200 => Ok(Some((
                response.bytes().to_vec(),
                response_etag(&response).unwrap_or_default(),
            ))),
            Ok(response) if response.status_code() == 404 => Ok(None),
            Err(e) if is_not_found(&e) => Ok(None),
            failed => anyhow::bail!(
                "cloud sync: the bucket's copy at {} changed under this push and fetching it \
                 failed: {}",
                key,
                match failed {
                    Ok(response) => format!("status {}", response.status_code()),
                    Err(e) => without_url_userinfo(&e.to_string()),
                }
            ),
        }
    }

    /// PUT `id`'s state file over the bucket's copy, and stamp it: for a
    /// caller that chose this host's copy over the bucket's (`koto session
    /// resolve --keep local`, `--children accept-local`).
    ///
    /// Each try GETs the bucket's copy with its ETag and PUTs on that ETag,
    /// or only where no object is when there is none, so a write landing
    /// between the read and the PUT is never written over. Whatever else the copy holds is replaced: that is the choice the
    /// caller made. A superseded session is deliberately not refused here,
    /// unlike the other writes (`superseded_refusal`): a forced resolve is
    /// the operator's choice of this host's copy. A PUT the bucket refuses
    /// with 412 means the copy changed since the read, and the next try reads
    /// it again. Once [`FORCED_PUT_TRIES`] tries have each met a copy that
    /// changed under them, the copy is read once more and the push refuses
    /// with a `session conflict`, with nothing written.
    ///
    /// A bucket that doesn't implement conditional writes answers 501: the
    /// state goes up without a condition, with a warning.
    fn put_state_over(&self, id: &str, data: &[u8]) -> anyhow::Result<()> {
        let key = self.state_key(id);
        self.refuse_if_read_only(&format!("S3 PUT of {}", key))?;
        let indexed = self.ensure_indexed(id)?;
        let mut taken = None;
        for _ in 0..FORCED_PUT_TRIES {
            let current = self.fetch_state_with_etag(&key)?;
            let etag = current.as_ref().map(|(_, etag)| etag.as_str());
            let mut sent = self.put_state_if(&key, data, etag);
            if sent
                .as_ref()
                .is_err_and(|e| matches!(e, S3Error::HttpFailWithBody(501, _)))
            {
                eprintln!(
                    "warning: cloud sync: the bucket doesn't support conditional writes, so the \
                     forced push of session '{}' couldn't check that its copy hadn't moved",
                    id
                );
                sent = self.bucket.put_object(&key, data);
            }
            if sent.as_ref().is_err_and(is_precondition_failed) {
                // The copy changed, or appeared, since the read: read it
                // again.
                continue;
            }
            taken = Some(sent.with_context(|| format!("S3 PUT failed for key: {}", key))?);
            break;
        }
        let Some(response) = taken else {
            // Every try met a copy that changed under it: a conflict.
            let remote = self
                .fetch_state_with_etag(&key)?
                .map(|(remote, _)| remote)
                .unwrap_or_default();
            return Err(state_log::conflict(
                id,
                &key,
                &format!(
                    "the forced push met a copy that changed under it on each of its \
                     {FORCED_PUT_TRIES} tries"
                ),
                data,
                &remote,
            ));
        };
        self.forget_probe(id);
        let etag = response_etag(&response);
        self.record_synced(id, etag.as_deref(), data, indexed);
        self.put_summary(id, data, etag.as_deref());
        Ok(())
    }

    /// Put the remote manifest of `id` in this process's manifest cache
    /// before a context read consults it, from the copy cached beside the
    /// session when the bucket's manifest is still the one cached, so a
    /// read whose local copy is current fetches no manifest. Inside a tick
    /// that already checked `id`, the cached copy is used without asking
    /// the bucket. When the bucket has no manifest, an empty one is cached,
    /// so the read asks for nothing more. Anything that fails here leaves
    /// the cache empty, and the read fetches the manifest as it always has.
    fn prime_manifest(&self, id: &str) {
        if self.manifest_cache.get(id).is_some() {
            return;
        }
        let dir = self.local.session_dir(id);
        let stamp = self.stamp(id);
        let cached = |etag: &str| -> Option<crate::session::context::Manifest> {
            if etag.is_empty() || stamp.as_ref()?.manifest_etag.as_deref() != Some(etag) {
                return None;
            }
            let mut manifest: crate::session::context::Manifest =
                serde_json::from_slice(&sync_stamp::load_manifest(&dir)?).ok()?;
            manifest.drop_host_local();
            Some(manifest)
        };
        if self.tick_fresh(id, stamp.as_ref(), true) {
            if let Some(etag) = stamp.as_ref().and_then(|s| s.manifest_etag.clone()) {
                if let Some(manifest) = cached(&etag) {
                    self.manifest_cache.set(id, manifest);
                    return;
                }
            }
        }
        let Ok(probe) = self.probe(id) else {
            return;
        };
        let Some(etag) = probe.manifest_etag else {
            self.manifest_cache
                .set(id, crate::session::context::Manifest::default());
            return;
        };
        if let Some(manifest) = cached(&etag) {
            self.manifest_cache.set(id, manifest);
            return;
        }
        let Ok(response) = self.bucket.get_object(self.manifest_key(id)) else {
            return;
        };
        if response.status_code() != 200 {
            return;
        }
        let Ok(mut manifest) =
            serde_json::from_slice::<crate::session::context::Manifest>(response.bytes())
        else {
            return;
        };
        sync_stamp::save_manifest(&dir, response.bytes());
        let mut stamp = stamp.unwrap_or_else(|| Stamp {
            state_key: self.state_key(id),
            ..Stamp::default()
        });
        // The listing's ETag, which the next probe is compared with.
        stamp.manifest_etag = Some(etag);
        stamp.save(&dir);
        manifest.drop_host_local();
        self.manifest_cache.set(id, manifest);
    }

    /// Whether an object exists, asked by listing with its key as the
    /// prefix rather than by HEAD or GET.
    ///
    /// rust-s3 is built with `fail-on-err`, so a missing object's 404
    /// arrives as an `Err`, and the crate retries every `Err` once after a
    /// one-second sleep. A listing answers 200 with zero or one matching
    /// key either way, so asking about an object that is expected to be
    /// absent costs one request and no sleep. `Err` means the listing
    /// itself failed: the caller can't tell either way.
    fn object_listed(&self, key: &str) -> anyhow::Result<bool> {
        let results = self.bucket.list(key.to_string(), None).map_err(|e| {
            BucketRequestFailed::error(&e, format!("listing {} failed: {}", key, e))
        })?;
        Ok(results
            .iter()
            .any(|page| page.contents.iter().any(|obj| obj.key == key)))
    }

    /// GET an object expected to exist, telling a missing one (`Ok(None)`)
    /// apart from a request that failed (`Err`). Only a 404 counts as
    /// missing. Callers that expect the object may be absent probe with
    /// [`CloudBackend::object_listed`] first, or use
    /// [`CloudBackend::get_object_if_present`], so that no expected 404
    /// pays rust-s3's retry sleep.
    fn fetch_object(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        match self.bucket.get_object(key) {
            Ok(response) => match response.status_code() {
                200 => Ok(Some(response.bytes().to_vec())),
                404 => Ok(None),
                status => Err(anyhow::anyhow!("GET {} returned status {}", key, status)),
            },
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(BucketRequestFailed::error(
                &e,
                format!("GET {} failed: {}", key, e),
            )),
        }
    }

    /// GET an object expected to exist, asked again while it fails with a
    /// [transient](is_transient) error, as [`asked_retrying`] asks a
    /// listing. `Ok(None)` is a 404; a response other than a 200 is a
    /// failure of its status, so a 5xx the bucket answered is asked again.
    fn fetch_object_retrying(&self, key: &str) -> Result<Option<Vec<u8>>, S3Error> {
        let fetched = asked_retrying(
            || {
                let started = std::time::Instant::now();
                match self.bucket.get_object(key) {
                    Ok(response) if response.status_code() == 200 => Ok(response),
                    Ok(response) => Err((
                        S3Error::HttpFailWithBody(
                            response.status_code(),
                            String::from_utf8_lossy(response.bytes()).into_owned(),
                        ),
                        started.elapsed(),
                    )),
                    Err(e) => Err((e, started.elapsed())),
                }
            },
            is_transient,
        );
        match fetched {
            Ok(response) => Ok(Some(response.bytes().to_vec())),
            Err((e, _)) if is_not_found(&e) => Ok(None),
            Err((e, _)) => Err(e),
        }
    }

    /// Where an import into `target` keeps the source's context keys it
    /// has fetched and checked, so a run the bucket stopped partway leaves
    /// them for the next. Like a staging directory, no session is named
    /// like it.
    fn fetched_dir(&self, target: &str) -> PathBuf {
        self.local
            .base_dir()
            .join(format!(".import-fetched-{}", target))
    }

    /// Fetch an object that may well be absent: list for it, and GET it
    /// only when the listing shows it.
    fn get_object_if_present(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if !self.object_listed(key)? {
            return Ok(None);
        }
        self.fetch_object(key)
    }

    /// The workspace prefix of the directory this backend was made for.
    pub(crate) fn own_prefix(&self) -> &str {
        &self.prefix
    }

    /// The local directory sessions are stored under. Reached through
    /// `Backend::local_base_dir`; see its docs for why a cloud backend has
    /// one at all.
    pub(crate) fn local_base_dir(&self) -> &Path {
        self.local.base_dir()
    }

    /// The run journal root of the local store this backend keeps its
    /// copies in. Reached through `Backend::journal_root`.
    pub(crate) fn journal_root(&self) -> Option<&Path> {
        self.local.journal_root()
    }

    /// S3 key for a session's state file.
    fn state_key(&self, id: &str) -> String {
        format!(
            "{}/{}/{}",
            self.home(id),
            session_part(id),
            state_file_name(id)
        )
    }

    /// S3 key prefix for a session (all artifacts).
    fn session_prefix(&self, id: &str) -> String {
        format!("{}/{}/", self.home(id), session_part(id))
    }

    /// The S3 key prefix `id` has under this directory's own prefix,
    /// whatever its local copy records: where an import puts the session it
    /// creates, which on the same host may share its name with the source
    /// whose local copy records the source's prefix.
    pub(super) fn own_session_prefix(&self, id: &str) -> String {
        format!("{}/{}/", self.prefix, session_part(id))
    }

    /// The state file's key under [`CloudBackend::own_session_prefix`].
    pub(super) fn own_state_key(&self, id: &str) -> String {
        format!("{}{}", self.own_session_prefix(id), state_file_name(id))
    }

    /// Upload the state file to S3. Non-fatal on failure.
    ///
    /// With a batch open, the upload is the batch's flush, which pushes the
    /// state file after the keys its events name. A flush that fails leaves
    /// the state file unpushed too: on its own it would name keys the
    /// bucket doesn't hold.
    ///
    /// A push refused as a `session conflict` is only printed here. After a
    /// write of the log, use [`CloudBackend::push_state_after_write`], which
    /// returns that refusal as the write's error (koto#477).
    fn sync_push_state(&self, id: &str) {
        if let Err(e) = self.strict_push_state(id) {
            print_state_push_error(&e);
        }
    }

    /// Strict variant of [`sync_push_state`] that surfaces the `Result`.
    ///
    /// Used by [`CloudBackend::ensure_pushed`] to enforce "push parent
    /// before child mutation" ordering (Decision 12 Q6). Callers that
    /// cannot tolerate a swallowed S3 error must use this path; the
    /// best-effort `sync_push_state` is retained for the single-writer
    /// happy path.
    ///
    /// A failed push records the state log owed
    /// ([`crate::session::owed`]), and one the bucket confirms clears it;
    /// the error carries the typed failure ([`PushFailure::of`]) when the
    /// bucket's answer gives one.
    fn strict_push_state(&self, id: &str) -> anyhow::Result<()> {
        self.strict_push_state_untyped(id)
            .map_err(|e| self.push_failed(id, e))
    }

    /// [`CloudBackend::strict_push_state`] before its error is typed.
    fn strict_push_state_untyped(&self, id: &str) -> anyhow::Result<()> {
        self.local_guard(id)?;
        // Kept here and owed, with no request (`--offline`).
        if offline(id) {
            owed::mark_failed(&self.local.session_dir(id), OwedClass::StateLog);
            return Ok(());
        }
        // An open batch is pushed whole, from any process: a state file
        // pushed on its own would name keys the bucket doesn't hold, and a
        // caller of `ensure_pushed` needs the bucket to have everything,
        // even when it is a command the tick that owns the batch runs.
        if self.journal(id).is_open() {
            return self.flush_batch(id);
        }
        // No batch is open, so this push goes up on its own; a marker a
        // stopped opener left would still make imports refuse. A migration
        // answer this process only borrowed for a read is confirmed first.
        self.confirm_borrowed_migration_check(id)?;
        self.try_clear_unopened_batch(id);
        let state_path = self.local.session_dir(id).join(state_file_name(id));
        if !state_path.exists() {
            // Nothing to push; mirrors the old no-op behavior. Callers
            // relying on ordering ensure the append happened before the
            // probe, so this path is reachable only in degenerate tests.
            return Ok(());
        }
        crash_before_push();
        // Read before the bytes, so a write marked after them stays owed,
        // and the stamp before them too (`put_state_stamped`).
        let dir = self.local.session_dir(id);
        let seen = owed::pending(&dir, OwedClass::StateLog);
        let stamped = self.stamp(id).and_then(|s| s.state_etag);
        let log = self.log_to_push(id)?;
        self.carry_pin_records(id);
        self.settle_owed_manifest(id);
        self.put_state_stamped(id, &log.data, stamped)
            .inspect_err(|_| owed::mark_failed(&dir, OwedClass::StateLog))?;
        // A log that wasn't owed when this push began gets no mark for a line
        // left out: its writer may have finished and pushed it by now.
        match seen {
            Some(_) if log.left_out => owed::keep_log(&dir, seen),
            _ => owed::confirm(&dir, OwedClass::StateLog, seen),
        }
        Ok(())
    }

    /// What a push sends of `id`'s local log: its whole lines. Every push
    /// reads the log here. A line left out isn't in the bucket, so the push
    /// doesn't confirm the log.
    fn log_to_push(&self, id: &str) -> anyhow::Result<WholeLines> {
        let path = self.local.session_dir(id).join(state_file_name(id));
        let log = std::fs::read(&path)
            .with_context(|| format!("reading local state file: {}", path.display()))?;
        Ok(whole_lines(log))
    }

    /// `e`, the error a push of `id` failed with, carrying its typed
    /// failure ([`FailedPush`]) when it has one: a `session conflict`, or a
    /// bucket request's failure. A refusal (the session imported elsewhere
    /// or superseded) and a failure no request made are returned
    /// as they are, as is an error already typed.
    fn push_failed(&self, id: &str, e: anyhow::Error) -> anyhow::Error {
        if e.downcast_ref::<FailedPush>().is_some()
            || e.downcast_ref::<SessionMigrated>().is_some()
            || crate::engine::persistence::session_superseded(&e).is_some()
        {
            if e.downcast_ref::<FailedPush>().is_none() {
                // The command reports the refusal, not a push owed.
                crate::session::store_context::note_push_refused(id, push_refusal_of(&e));
            }
            return e;
        }
        let owed = owed::owed(&self.local.session_dir(id));
        let failure = if e.to_string().starts_with("session conflict:") {
            PushFailure::Conflict { owed }
        } else if let Some(reason) = PushReason::in_chain(&e) {
            PushFailure::Owed { reason, owed }
        } else {
            return e;
        };
        // Noted for the command that made the write, which reports it at
        // its print whatever this push's caller does with the error.
        crate::session::store_context::note_push_failure(id, &failure);
        anyhow::Error::new(FailedPush { failure, cause: e })
    }

    /// Put `id`'s manifest back in the bucket when a key it would list isn't
    /// recorded synced at its hash: a key whose manifest another writer
    /// replaced (koto#838). A sync that owes nothing sends nothing. A key the
    /// bucket's manifest still lacks afterwards is an error printed naming
    /// it, so a terminal tick that leaves the bucket short says so.
    fn settle_owed_manifest(&self, id: &str) {
        if self.refuse_if_read_only("settling the manifest").is_err() {
            return;
        }
        let withheld = self.withheld_keys(id);
        let home = self.home(id);
        let manifest_key = format!("{}/{}/ctx/manifest.json", home, session_part(id));
        let dir = self.local.session_dir(id);
        match sync::settle_manifest(&self.bucket, &dir, &home, &manifest_key, &withheld, false) {
            Ok(false) => {}
            // The settle recorded the manifest it read back, ETag included;
            // only the probe's listing is out of date.
            Ok(true) => {
                self.manifest_cache.invalidate();
                self.forget_probe(id);
            }
            Err(e) => {
                self.manifest_cache.invalidate();
                self.forget_remote_manifest(id);
                eprintln!("error: {:#} (session '{}')", e, id);
            }
        }
    }

    /// S3 key of a session's compiled template.
    fn template_key(&self, id: &str) -> String {
        format!("{}{}", self.session_prefix(id), TEMPLATE_OBJECT)
    }

    /// Upload the compiled template a session was initialized with, as
    /// `template.json`, so `koto session import --trust-template` on
    /// another host can take it. Non-fatal on failure, like every other
    /// push: the import then needs the template compiled on its host.
    ///
    /// `template_path` is the one the `workflow_initialized` event records,
    /// resolved against the session directory the way every state reader
    /// resolves it.
    ///
    /// The template is recorded owed until the bucket confirms it
    /// ([`crate::session::owed`]). A failure is still only a warning to
    /// the caller, which discards the typed failure this returns. A template
    /// read that fails here, before any request, reads as
    /// [`PushReason::Unreachable`], since the bucket lacks it all the same; a
    /// template that doesn't match the session's record reads as
    /// [`PushReason::Refused`], which a later flush can't change.
    fn push_template(&self, id: &str, template_path: &str) -> Result<(), PushFailure> {
        let session_dir = self.local.session_dir(id);
        let path = crate::engine::persistence::resolve_template_path_in_session(
            template_path,
            &session_dir,
        );
        if offline(id) {
            // Kept here and owed, with no request.
            owed::mark_failed(&session_dir, OwedClass::Template);
            return Ok(());
        }
        let seen = owed::pending(&session_dir, OwedClass::Template);
        // A template is uploaded only when its bytes hash to the session's own
        // `template_hash` and parse as a compiled template. Both checks are
        // needed because the log supplies the path to read and the hash
        // together. A read that doesn't match the record is refused, not
        // retried; the message names the session and where the template was
        // named, never its content.
        let want_hash = self.local.read_header(id).ok().map(|h| h.template_hash);
        let result = (|| -> Result<(), (anyhow::Error, PushReason)> {
            if path.is_empty() {
                return Err((
                    anyhow::anyhow!(
                        "session '{id}': its log names {template_path:?} as its compiled template, \
                         which is neither in the template cache nor the session's own copy, so \
                         koto doesn't upload it; nothing was sent. {}",
                        crate::engine::persistence::TEMPLATE_ELSEWHERE
                    ),
                    PushReason::Refused,
                ));
            }
            let bytes = std::fs::read(&path)
                .with_context(|| format!("reading compiled template {}", path))
                .map_err(|e| (e, PushReason::Unreachable))?;
            let hash = want_hash.as_deref().ok_or_else(|| {
                (
                    anyhow::anyhow!(
                        "session '{id}': its template_hash can't be read, so the compiled \
                         template named in its log can't be checked before upload; nothing was \
                         sent. Leave this session as it is and start a new one for the work, and \
                         check who can write to the store"
                    ),
                    PushReason::Refused,
                )
            })?;
            template_bytes_usable(&bytes, hash).map_err(|why| {
                (
                    anyhow::anyhow!(
                        "session '{id}': the compiled template named in its log can't be \
                         uploaded because {why}; nothing was sent. Leave this session as it is \
                         and start a new one for the work, and check who can write to the store"
                    ),
                    PushReason::Refused,
                )
            })?;
            self.put_object(&self.template_key(id), &bytes)
                .map_err(|e| {
                    let reason = PushReason::in_chain(&e).unwrap_or(PushReason::Unreachable);
                    (e, reason)
                })
        })();
        match result {
            Ok(()) => {
                owed::confirm(&session_dir, OwedClass::Template, seen);
                Ok(())
            }
            Err((e, reason)) => {
                eprintln!("warning: cloud sync failed for template upload: {:#}", e);
                owed::mark_failed(&session_dir, OwedClass::Template);
                let failure = PushFailure::Owed {
                    reason,
                    owed: owed::owed(&session_dir),
                };
                crate::session::store_context::note_push_failure(id, &failure);
                Err(failure)
            }
        }
    }

    /// Before a context key is downloaded over the local copy: the bucket's
    /// state file for `session` must not be the other side of an import of
    /// the local one ([`refuse_cross_import_pull`]). A state file the bucket
    /// can't serve lets the pull go on, as the state pull does.
    ///
    /// Unlike the local guards ([`CloudBackend::local_guard`]), which make no
    /// request, this check reads the bucket's state file: the identity it
    /// compares lives there. It is asked only when a download is already due,
    /// after the manifests' hashes differ, so a read whose hashes match makes
    /// no extra request, and the cross-host carrier's recorded requests are
    /// unchanged.
    fn check_context_pull(&self, session: &str) -> anyhow::Result<()> {
        let state_path = self
            .local
            .session_dir(session)
            .join(state_file_name(session));
        match self.bucket.get_object(self.state_key(session)) {
            Ok(response) if response.status_code() == 200 => {
                refuse_cross_import_pull(session, &state_path, response.bytes())
            }
            _ => Ok(()),
        }
    }

    /// Download the state file from S3 to the local session directory, when
    /// the bucket's copy holds every local event. Non-fatal when S3 is
    /// unreachable: local state is used as-is.
    ///
    /// Two refusals are errors, and both leave the local file as it was.
    /// [`refuse_cross_import_pull`]'s: the bucket's copy and the local one
    /// are the two sides of an import, which only a same-host import can
    /// bring together, and writing one over the other would destroy a
    /// session. And a `session conflict` ([`state_log::conflict`]): the two
    /// copies each hold an event the other lacks (koto#477).
    ///
    /// A fetched copy doesn't always replace the local file
    /// ([`state_log::compare`]). It does when it holds every local event,
    /// when it is another session's under the same name (as before koto#477),
    /// or when only its header differs and the local file is still what this
    /// host last synced. Otherwise, when the local log holds every event of
    /// the copy and more, or only its own header differs, the local log is
    /// kept and stamped with the copy's ETag, so the next push goes up
    /// conditional on that copy.
    ///
    /// Four cases make no request. A command a tick on `id` runs reads the
    /// local copy as it is: the tick pulled it, and the writes it and its
    /// commands made since are there and not yet in the bucket. So does a
    /// process in a write window on `id` whose batch is open. A tick
    /// pulls its own session once per process, and that first pull pushes a
    /// batch an earlier process left open; after it the tick's writes wait
    /// in its batch like its commands'. A command of a tick that
    /// already checked `id` reads the local copy as that check left it
    /// (`crate::session::sync_stamp`). And a pull never writes over an open
    /// batch: the batch is flushed instead, after which the local copy is
    /// the bucket's; a flush that fails leaves the local copy as it is, and
    /// refuses when the failure is a migration marker or a version conflict.
    ///
    /// Otherwise the session's probe lists its prefix, and the state file is
    /// fetched only when the bucket's ETag moved since this host's stamp, or
    /// the local file is neither the stamped bytes nor those bytes with more
    /// appended.
    ///
    /// A batch begun and never opened (its process killed, or its marker
    /// PUT failed) is cleared first ([`CloudBackend::clear_unopened_batch`]):
    /// the only requests a pull adds, and only when such a batch is there.
    fn sync_pull_state(&self, id: &str) -> anyhow::Result<()> {
        self.sync_pull_state_held(id, None)
    }

    /// [`CloudBackend::sync_pull_state`], for a caller that may already hold
    /// the local log's append lock: with `held`, the replacement runs under
    /// that guard instead of taking the lock again, which would wait on the
    /// guard itself and come back busy.
    fn sync_pull_state_held(
        &self,
        id: &str,
        held: Option<&crate::engine::persistence::HeldLogLock>,
    ) -> anyhow::Result<()> {
        // The first pull of a name the command named follows a replace seal
        // it leaves here to the live session (`cloud_follow.rs`).
        let named = follow::take_named(id);
        // Inside its own tick or write window the session was settled by the
        // tick's first pull, and its batch is this process's own: the follow
        // asks the bucket nothing then (koto#548's one pull per tick).
        let settled = named
            && ((self.ticks(id) && self.has_pulled(id))
                || (self.defers_to_another(id)
                    && (reentrancy::runs_inside_tick_of(id) || self.journal(id).is_open())));
        let pulled = self.pull_state(id, held);
        if !named {
            return pulled;
        }
        // A batch this host never pushed meets the seal when the pull
        // flushes it: the follow still goes on, from the bucket's copy.
        let mut seal_reported = false;
        if let Err(e) = &pulled {
            seal_reported = crate::engine::persistence::session_superseded(e)
                .is_some_and(|s| s.fence.is_replace_seal() && s.fence.by == id);
            if !seal_reported {
                return pulled;
            }
        }
        if self.follow_named(id, held, seal_reported, settled)? {
            return Ok(());
        }
        pulled
    }

    /// [`CloudBackend::sync_pull_state_held`]'s pull, with no follow.
    fn pull_state(
        &self,
        id: &str,
        held: Option<&crate::engine::persistence::HeldLogLock>,
    ) -> anyhow::Result<()> {
        // Before anything else: a pull writes what it fetches.
        check_session_name(id)?;
        // This host's copy is the one written, with no request.
        if offline(id) {
            return Ok(());
        }
        let own_tick = self.ticks(id);
        // The tick pulls its own session once. From then on the writes it
        // and its commands make wait in its batch, and the local copy is
        // the only one that holds them: a pull would have nothing newer to
        // bring, and a flush here would push the batch once per read
        // instead of once per tick (koto#548).
        if own_tick && self.has_pulled(id) {
            return Ok(());
        }
        // A write window's process pulls until its batch is open, so the
        // window's first write starts from the bucket's copy, as a write
        // outside a window does; from then on the batch's writes are the
        // local copy's, like a tick's.
        if self.defers_to_another(id)
            && (reentrancy::runs_inside_tick_of(id) || self.journal(id).is_open())
        {
            return Ok(());
        }
        self.try_clear_unopened_batch(id);
        // A verb that only reads keeps this host's copy, which holds the
        // batch's writes, and pushes nothing: what is owed is the next
        // writing command's to push (it settles it before its own write).
        if crate::session::store_context::read_only_process() && self.journal(id).is_open() {
            if own_tick {
                self.mark_pulled(id);
            }
            return Ok(());
        }
        if self.journal(id).is_open() {
            let flushed = self.flush_pending(id);
            if let Err(e) = &flushed {
                if is_hard_sync_error(e) {
                    return flushed;
                }
            }
            // The tick works from this host's copy either way: a flush that
            // failed leaves the batch to its own flush on the way out.
            if own_tick {
                self.mark_pulled(id);
            }
            if let Err(e) = flushed {
                eprintln!(
                    "warning: cloud sync: kept this host's unpushed writes and skipped the \
                     pull: {:#}",
                    e
                );
            }
            return Ok(());
        }
        if own_tick {
            self.mark_pulled(id);
        }
        // A session with no home ([`CloudBackend::home_prefix`]) is read as
        // this host holds it: this directory's copy, if there is one, isn't
        // the session's, and pulling it would overwrite the local log with
        // another session's, or an older one (koto#457). The commands that
        // name a session refuse before they get here; this covers koto's own
        // reads of other sessions, such as an anchor or a hierarchy member.
        let Ok(home) = self.home_prefix(id) else {
            return Ok(());
        };
        // The state file is fetched only when the bucket's copy moved since
        // this host last pulled or pushed it, or the local file is no longer
        // what it pulled or pushed (`crate::session::sync_stamp`). Inside a
        // tick that already checked `id`, the bucket isn't asked at all. A
        // stamp is only ever for the home's key, so one a sync under
        // another prefix wrote never skips the fetch.
        let stamp = self.stamp(id);
        if self.tick_fresh(id, stamp.as_ref(), true) {
            return Ok(());
        }
        // A home that isn't this directory's own is read strictly: a bucket
        // that can't answer is an error rather than the local copy, and so
        // is a copy that isn't there.
        let strict = !home.own_workspace;
        let remote_etag = match self.probe(id) {
            Ok(probe) => match probe.state_etag {
                Some(etag) => etag,
                None if strict => {
                    return Err(anyhow::Error::new(
                        self.copy_mismatch(id, &home, None, true),
                    ))
                }
                None => return Ok(()), // Not in the bucket: use local.
            },
            Err(e) if strict => {
                return Err(e.context(format!(
                    "cloud sync: the bucket's copy of session '{}' under prefix {} couldn't be \
                     checked, so the local copy may be stale",
                    id, home.prefix
                )))
            }
            Err(e) => {
                eprintln!("warning: cloud sync pull failed: {}", e);
                return Ok(());
            }
        };
        let state_path = self.local.session_dir(id).join(state_file_name(id));
        if let Some(stamp) = stamp {
            if !remote_etag.is_empty()
                && stamp.state_etag.as_deref() == Some(remote_etag.as_str())
                // The bucket still holds what this host synced, and the
                // local file is those bytes or appends to them (a push that
                // hasn't gone up yet): nothing to fetch (koto#477).
                && std::fs::read(&state_path)
                    .is_ok_and(|local| stamp.matches(&local) || stamp.extended_by(&local))
            {
                self.mark_verified(id, stamp);
                return Ok(());
            }
        }
        // The listing showed a state file this host doesn't hold, so the
        // local copy may be behind it. A fetch that fails here (a 404 from
        // a copy removed since the listing, say) is an error rather than a
        // fall-back to that copy: a read must not return what may be an
        // older log without saying so (koto#457). An unreachable bucket
        // never gets this far; the listing's failure above keeps the local
        // copy with a warning.
        let key = self.state_key(id);
        let response = self.bucket.get_object(&key).map_err(|e| {
            anyhow::anyhow!(
                "cloud sync: the bucket holds a newer state for session '{}' but fetching \
                 it failed, so the local copy may be stale: {}; run the command again",
                id,
                without_url_userinfo(&e.to_string())
            )
        })?;
        if response.status_code() != 200 {
            anyhow::bail!(
                "cloud sync: the bucket holds a newer state for session '{}' but fetching it \
                 answered {}, so the local copy may be stale; run the command again",
                id,
                response.status_code()
            );
        }
        // The ETag of the bytes fetched, not the one the listing showed: a
        // push from another process on this host between the two leaves the
        // listing's ETag naming bytes the bucket no longer holds, and a
        // stamp on it would make this host's next push fail its condition.
        let remote_etag = response_etag(&response)
            .filter(|e| !e.is_empty())
            .unwrap_or(remote_etag);
        // A home found any other way than as this directory's own holds the
        // session's copy only when it carries the local header's
        // `session_id` ([`copy_is_own`]).
        if strict {
            let local_id = first_line(&state_path)
                .and_then(|line| header_session_id(line.as_bytes()))
                .filter(|s| !s.is_empty());
            let remote_id = header_session_id(response.bytes()).filter(|s| !s.is_empty());
            if !copy_is_own(local_id.as_deref(), remote_id.as_deref(), home.via) {
                return Err(anyhow::Error::new(
                    self.copy_mismatch(id, &home, remote_id, false),
                ));
            }
        }
        // From reading the local log to replacing it, under the log's append
        // lock: an append landing after the comparison read the log would
        // otherwise be dropped by the replacement (koto#239). The copy goes
        // in by temp file and rename, so no reader finds the log truncated.
        // Only whole lines count on either side: a part of an event the
        // bucket's copy ends in never comes here.
        let remote = whole_lines(response.bytes().to_vec()).data;
        let replace = || {
            refuse_cross_import_pull(id, &state_path, &remote)?;
            let mut pulled = remote.clone();
            let mut replaced = None;
            // The fetched copy replaces the local log only when it holds
            // every local event (koto#477). Another directory's copy, or
            // one pushed before this host's last append went up, may lack
            // some: the local log is kept then, stamped with the copy it
            // extends so the next push goes up conditional on it, and a
            // copy that holds events the local log lacks as well refuses
            // rather than drop either side.
            if let Ok(local) = std::fs::read(&state_path) {
                let whole = whole_lines(local.clone()).data;
                let order = state_log::compare(&whole, &remote);
                let keep_local = match order {
                    state_log::LogOrder::Same
                    | state_log::LogOrder::RemoteExtends
                    | state_log::LogOrder::Unrelated => false,
                    // The same events under another header line: the
                    // bucket's header is newer only when the local file
                    // is still what this host last synced under this key.
                    state_log::LogOrder::HeaderOnly => {
                        !self.stamp(id).is_some_and(|s| s.matches(&whole))
                    }
                    state_log::LogOrder::LocalExtends => true,
                    state_log::LogOrder::Diverged => {
                        return Err(state_log::conflict(
                            id,
                            &key,
                            "the pull was refused",
                            &whole,
                            &remote,
                        ))
                    }
                };
                if keep_local {
                    self.record_synced(id, Some(&remote_etag), &remote, false);
                    return Ok(());
                }
                // Over the same events, an unfinished line here stays: the
                // next write cuts it and records the cut.
                if matches!(
                    order,
                    state_log::LogOrder::Same | state_log::LogOrder::HeaderOnly
                ) {
                    pulled.extend_from_slice(&local[whole.len()..]);
                }
                replaced = Some((local, whole));
            }
            crate::engine::persistence::replace_log_bytes(&state_path, &pulled).with_context(
                || {
                    format!(
                        "cloud sync: failed to write the pulled state of session '{}' to {}",
                        id,
                        state_path.display()
                    )
                },
            )?;
            if let Some((local, whole)) = replaced {
                say_lost_part(id, &local, &whole, &remote);
            }
            // A log here that ends in the same part still holds it.
            if pulled != response.bytes().as_ref() {
                say_left_out(id, response.bytes(), &remote);
            }
            self.record_synced(id, Some(&remote_etag), &remote, false);
            Ok(())
        };
        // A host that never held the session has no directory for it yet,
        // and the lock and the pulled log both live there (koto#647).
        if let Some(dir) = state_path.parent() {
            std::fs::create_dir_all(dir).with_context(|| {
                format!(
                    "cloud sync: failed to create the directory for the pulled state of \
                     session '{}' at {}",
                    id,
                    dir.display()
                )
            })?;
        }
        match held {
            Some(held) => {
                crate::engine::persistence::with_held_log_lock(held, &state_path, replace)
            }
            None => crate::engine::persistence::with_log_replace_lock(
                &state_path,
                crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
                replace,
            ),
        }
    }

    /// What a delete of `id`'s bucket copy needs from its local copy, read
    /// before the local copy goes: the session prefix of its home, and the
    /// `session_id` its header records. When the log held another id as this
    /// process first read it, that one counts: a pull since then brought in
    /// the bucket's session, which isn't the one being removed.
    fn delete_target(&self, id: &str) -> DeleteTarget {
        let path = self.local.session_dir(id).join(state_file_name(id));
        DeleteTarget {
            prefix: self.session_prefix(id),
            session_id: first_line(&path)
                .and_then(|line| header_session_id(line.as_bytes()))
                .filter(|s| !s.is_empty())
                .map(|here| crate::session::id_check::noted_id(&path).unwrap_or(here)),
        }
    }

    /// Before any object of `id` under `target`'s prefix is deleted: the
    /// copy there must be the session's own, and no part of a replace that
    /// hasn't finished. The state object's header is read (one ranged GET).
    /// A pending successor, a source sealed for one, a `session_id` other
    /// than the local header's, or objects to delete with no state object
    /// among them, is [`CopyNotOwn`] and nothing is deleted. A prefix
    /// holding nothing to delete passes, as does a local header recording no
    /// `session_id` (a session from before koto recorded it) when no replace
    /// is under way.
    fn check_copy_to_delete(
        &self,
        id: &str,
        target: &DeleteTarget,
        listed: &[&str],
        deletable: &[&str],
    ) -> anyhow::Result<()> {
        let records = format!("{}{}", target.prefix, REPLACE_RECORD_AREA);
        let has_records = listed.iter().any(|k| k.starts_with(&records));
        if deletable.is_empty() && !has_records {
            return Ok(());
        }
        let not_own = |found: Option<String>, replacing: bool| {
            anyhow::Error::new(CopyNotOwn {
                session: id.to_string(),
                prefix: target.prefix.clone(),
                found,
                replacing,
            })
        };
        let local_id = target.session_id.as_deref();
        let state = format!("{}{}", target.prefix, state_file_name(id));
        if !listed.contains(&state.as_str()) {
            return match local_id {
                Some(_) => Err(not_own(None, false)),
                None => Ok(()),
            };
        }
        let Some(line) = self.header_line_at(&state)? else {
            return Err(not_own(None, false));
        };
        let found = header_session_id(&line).filter(|s| !s.is_empty());
        if is_pending_header(&line)
            || (has_records && self.sealed_for_a_pending_successor(&state)?)
        {
            return Err(not_own(found, true));
        }
        match (local_id, found) {
            (None, _) => Ok(()),
            (Some(local), Some(found)) if found == local => Ok(()),
            (_, found) => Err(not_own(found, false)),
        }
    }

    /// The header line of the state object at `key`, from one ranged GET;
    /// `None` when it isn't there.
    fn header_line_at(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let response = match self
            .bucket
            .get_object_range(key, 0, Some(DELETE_HEADER_BYTES))
        {
            Ok(response) => response,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => anyhow::bail!(
                "reading the header of {} failed: {}",
                key,
                without_url_userinfo(&e.to_string())
            ),
        };
        match response.status_code() {
            200 | 206 => {
                let bytes = response.bytes();
                let line = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
                Ok(Some(line.to_vec()))
            }
            404 => Ok(None),
            status => anyhow::bail!("reading the header of {} answered {}", key, status),
        }
    }

    /// Whether the log at `key` was sealed by a replace whose successor is
    /// still pending at the place the seal names.
    fn sealed_for_a_pending_successor(&self, key: &str) -> anyhow::Result<bool> {
        let Some(log) = self.get_object_if_present(key)? else {
            return Ok(false);
        };
        let fence =
            crate::engine::persistence::superseded_by_in_log(&String::from_utf8_lossy(&log));
        let Some(place) = fence.filter(|f| f.is_replace_seal()).and_then(|f| f.place) else {
            return Ok(false);
        };
        let successor = format!(
            "{}/{}/{}",
            place.prefix,
            session_part(&place.name),
            state_file_name(&place.name)
        );
        Ok(self
            .header_line_at(&successor)?
            .is_some_and(|line| is_pending_header(&line)))
    }

    /// Whether this host's copy of `id` may be removed, before any request:
    /// the local guard passes (a workspace whose copy was imported on this
    /// host refuses with that guard's own error), and nothing required is
    /// owed. A required class still owed means the bucket doesn't hold the
    /// whole record, so this copy is the only whole one and deleting either
    /// side would lose writes: [`RemovalUnconfirmed`] with reason `owed`
    /// and the owed list. After a flush that confirmed every required
    /// class, an empty owed record is the proof the bucket holds this
    /// host's version; no request is made to check it again.
    pub fn check_removable(&self, id: &str) -> anyhow::Result<()> {
        self.local_guard(id)?;
        let owed = owed::owed(&self.local.session_dir(id));
        if owed::any_required(&owed) {
            return Err(anyhow::Error::new(RemovalUnconfirmed {
                session: id.to_string(),
                reason: RemovalReason::Owed,
                owed,
                remaining: Vec::new(),
            }));
        }
        Ok(())
    }

    /// Delete every object under the session's prefix except its migration
    /// marker, its successors' back-references and, for a replaced session,
    /// its tombstone, and fail unless the
    /// bucket confirmed each delete. Every delete is tried; a failure, or a
    /// listing that couldn't be made, is [`RemovalUnconfirmed`] naming the
    /// keys still there. Removals delete the bucket's copy first and this
    /// host's only after this succeeds ([`SessionBackend::cleanup`],
    /// `koto session prune`), so a failure leaves the local copy for a
    /// later removal to retry. A copy that isn't the session's own refuses
    /// with [`CopyNotOwn`] before anything is deleted, which prune reports
    /// as skipped. A session holding a relation takes its own
    /// back-reference out first, best-effort, while its local copy still
    /// says which one it is.
    ///
    /// The marker stays because it is what makes every other host refuse
    /// the session once it has been imported elsewhere: a cleanup or a
    /// terminal tick on the old host must not be able to lift it. The
    /// back-references stay because they are their holders', and outlive
    /// the session they name, so a session that later takes its name reads
    /// as a `mismatch` on every host; each goes when its holder does.
    ///
    /// The prefix deleted under is the one this backend computes for the
    /// session's home; the local header only says which session the copy
    /// there must be ([`CloudBackend::check_copy_to_delete`]).
    ///
    /// This is prune's delete: the attempts a replace left beside the
    /// session go by the deletion rule's own two cases
    /// ([`AttemptRule::Rule`]), and one that may still seal keeps the
    /// session ([`CopyNotOwn`] with `replacing`).
    pub fn delete_remote_session_checked(&self, id: &str) -> anyhow::Result<()> {
        self.delete_remote_session(id, AttemptRule::Rule)
    }

    /// [`CloudBackend::delete_remote_session_checked`], with the attempts a
    /// replace left beside the session removed under `rule`, before any of
    /// the session's own objects. The records are read only when the
    /// listing the delete makes anyway shows one, so a session never
    /// replaced makes the same requests as before.
    fn delete_remote_session(&self, id: &str, rule: AttemptRule) -> anyhow::Result<()> {
        check_session_name(id)?;
        let unconfirmed = |reason: RemovalReason, remaining: Vec<String>| {
            anyhow::Error::new(RemovalUnconfirmed {
                session: id.to_string(),
                reason,
                owed: Vec::new(),
                remaining,
            })
        };
        // No listing, read or delete for a session this process sends no
        // request for: under `--offline` the bucket's delete can't be
        // confirmed, and a session of another store isn't in this
        // process's bucket at all.
        if offline(id) {
            return Err(unconfirmed(RemovalReason::Offline, Vec::new()));
        }
        let target = self.delete_target(id);
        let prefix = &target.prefix;
        let results = match self.bucket.list(prefix.clone(), None) {
            Ok(results) => results,
            Err(e) => {
                eprintln!(
                    "koto: listing {} failed: {}",
                    prefix,
                    without_url_userinfo(&e.to_string())
                );
                return Err(unconfirmed(RemovalReason::ListingFailed, Vec::new()));
            }
        };
        let listed: Vec<&str> = results
            .iter()
            .flat_map(|page| page.contents.iter())
            .map(|obj| obj.key.as_str())
            .collect();
        let state = format!("{prefix}{}", state_file_name(id));
        let deletable = deletable_keys(prefix, &state, &results);
        if let Err(e) = self.check_copy_to_delete(id, &target, &listed, &deletable) {
            if e.downcast_ref::<CopyNotOwn>().is_some() {
                return Err(e);
            }
            // The copy's header couldn't be read: no delete was tried, so
            // none is reported failed.
            eprintln!("koto: {e:#}");
            return Err(unconfirmed(RemovalReason::CopyUnreadable, Vec::new()));
        }
        let records = format!("{prefix}{REPLACE_RECORD_AREA}");
        if listed.iter().any(|k| k.starts_with(&records)) {
            let log = match self.get_object_if_present(&state) {
                Ok(log) => log.unwrap_or_default(),
                Err(e) => {
                    eprintln!("koto: {e:#}");
                    return Err(unconfirmed(RemovalReason::CopyUnreadable, Vec::new()));
                }
            };
            let home = prefix
                .strip_suffix(&format!("/{id}/"))
                .unwrap_or(prefix.as_str());
            let swept =
                crate::session::replace::cloud::sweep_attempts(self, home, id, &listed, &log, rule);
            for (key, why) in &swept.left {
                eprintln!("koto: the replace attempt record {key} was left: {why}");
            }
            if swept.holds_source {
                return Err(anyhow::Error::new(CopyNotOwn {
                    session: id.to_string(),
                    prefix: prefix.clone(),
                    found: None,
                    replacing: true,
                }));
            }
        }
        self.drop_own_backref(id);
        let mut remaining = self.delete_local_header_pointers(id);
        for key in deletable {
            if left_in_the_bucket(id, key) {
                continue;
            }
            if let Err(e) = self.delete_object(key) {
                eprintln!(
                    "koto: deleting {} failed: {}",
                    key,
                    without_url_userinfo(&e.to_string())
                );
                remaining.push(key.to_string());
            }
        }
        if remaining.is_empty() {
            Ok(())
        } else {
            Err(unconfirmed(RemovalReason::DeleteFailed, remaining))
        }
    }

    /// The local store this backend keeps its copies in.
    pub(crate) fn local(&self) -> &LocalBackend {
        &self.local
    }

    /// End every bucket request of this backend at `until`
    /// ([`GatedBucket::end_requests_at`]).
    pub(crate) fn end_requests_at(&self, until: std::time::Instant) {
        self.bucket.end_requests_at(until);
    }

    /// On a push of `id`: a pin or release record this host's copy still
    /// indexes (it was set under the local backend) goes up as its own
    /// object and leaves the index ([`crate::session::pin::carry_indexed`]),
    /// so from then on it is a bare file the sync doesn't track (R20a). A
    /// copy with neither file costs two `stat` calls and no request; a
    /// failed upload warns, keeps the entry and the session stays kept from
    /// the local pin until a later push carries it. A record the bucket
    /// holds whose entry couldn't be dropped, because the manifest stayed
    /// busy, warns that only the entry is kept.
    fn carry_pin_records(&self, id: &str) {
        let ctx = self.local.session_dir(id).join("ctx");
        if !ctx.join(crate::session::pin::PIN_KEY).exists()
            && !ctx.join(crate::session::pin::RELEASE_KEY).exists()
        {
            return;
        }
        // Pin records are the session's optional `pointers` class
        // ([`crate::session::owed`]).
        let dir = self.local.session_dir(id);
        let carried = crate::session::pin::carry_indexed(self, id);
        if carried.is_ok() {
            if let Err(e) = owed::clear(&dir, OwedClass::Pointers) {
                eprintln!("warning: cloud sync: recording what the bucket confirmed failed: {e:#}");
            }
        } else {
            owed::mark_failed(&dir, OwedClass::Pointers);
        }
        if let Err(e) = carried {
            match crate::session::pin::carry_busy_warning(id, &e) {
                Some(warning) => eprintln!("{warning}"),
                None => eprintln!("warning: cloud sync: the pin of '{id}' wasn't uploaded: {e:#}"),
            }
        }
    }

    /// The object key of reserved record `key` (the pin or the release
    /// record) of session `id`.
    fn reserved_object_key(&self, id: &str, key: &str) -> anyhow::Result<String> {
        anyhow::ensure!(
            key == crate::session::pin::PIN_KEY || key == crate::session::pin::RELEASE_KEY,
            "'{key}' isn't a pin record"
        );
        Ok(format!("{}ctx/{}", self.session_prefix(id), key))
    }

    /// PUT exactly one object, `<prefix>/<id>/ctx/<key>` for the pin or the
    /// release record, and fail unless the bucket confirms it. Nothing else
    /// is pushed: no manifest, log, state or version object, so a host
    /// holding a stale copy of `id`, or none, replaces nothing another host
    /// wrote (DESIGN-session-pin.md, Decision 3).
    pub(crate) fn put_reserved_object(
        &self,
        id: &str,
        key: &str,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        let object = self.reserved_object_key(id, key)?;
        self.bucket.put_object(&object, bytes).map_err(|e| {
            anyhow::anyhow!(
                "PUT {object} failed: {}",
                without_url_userinfo(&e.to_string())
            )
        })?;
        Ok(())
    }

    /// The bucket's decision objects of session `id`: every object under
    /// `ctx/koto/decisions/`, `ctx/koto/aimed/` and `ctx/koto/packs/`, as
    /// its context key and its bytes (or why they couldn't be read), from
    /// fresh listings outside the probe cache. Reads only: nothing is
    /// written here or on this host (DESIGN-decision-record.md, Decision 1).
    /// Decision objects sit outside the manifest, so this is how a host
    /// with no local copy, and a `--workspace` read, find them.
    pub(crate) fn decision_objects(
        &self,
        id: &str,
    ) -> anyhow::Result<Vec<crate::decisions::store::RemoteObject>> {
        self.objects_under(id, crate::decisions::AREAS.map(str::to_string), false)
    }

    /// [`Self::decision_objects`], an error when a listing isn't complete.
    pub(crate) fn decision_objects_whole(
        &self,
        id: &str,
    ) -> anyhow::Result<Vec<crate::decisions::store::RemoteObject>> {
        self.objects_under(id, crate::decisions::AREAS.map(str::to_string), true)
    }

    /// The bucket's objects of session `id` in one decision `area` (one of
    /// [`crate::decisions::AREAS`]), in one listing, read, capped and
    /// refused exactly as [`Self::decision_objects`] reads that area. A
    /// read that prints decisions lists the `koto/aimed` area of a session
    /// it doesn't print, which holds every reversal and other record that
    /// session aims at any target, and the other two areas only if it
    /// needs that session in full later (koto#837).
    pub(crate) fn area_objects(
        &self,
        id: &str,
        area: &str,
    ) -> anyhow::Result<Vec<crate::decisions::store::RemoteObject>> {
        self.objects_under(id, [area.to_string()], false)
    }

    fn objects_under(
        &self,
        id: &str,
        areas: impl IntoIterator<Item = String>,
        whole: bool,
    ) -> anyhow::Result<Vec<crate::decisions::store::RemoteObject>> {
        use crate::decisions::body::MAX_BODY_BYTES;
        use crate::decisions::{fan_out, OBJECT_WORKERS};
        let ctx = format!("{}ctx/", self.session_prefix(id));
        let areas: Vec<String> = areas.into_iter().collect();
        // The areas are listed at once, and then their objects fetched at
        // once (koto#954); the first area to fail, in the areas' order,
        // fails the read.
        let listings = fan_out(&areas, OBJECT_WORKERS, |area| {
            self.bucket
                .list(format!("{ctx}{area}/"), None)
                .map_err(|e| anyhow::anyhow!("{}", without_url_userinfo(&e.to_string())))
        });
        let mut wanted = Vec::new();
        for (area, pages) in areas.iter().zip(listings) {
            let pages = pages?;
            if whole {
                let under = format!("{ctx}{area}/");
                fleet::check_whole(&self.bucket, &under, &pages).map_err(anyhow::Error::msg)?;
            }
            let mut count = 0usize;
            for obj in pages.iter().flat_map(|p| p.contents.iter()) {
                let Some(key) = obj.key.strip_prefix(&ctx) else {
                    continue;
                };
                count += 1;
                if count > crate::decisions::MAX_AREA_ENTRIES {
                    anyhow::bail!("the bucket's {area}/ holds too many objects");
                }
                wanted.push((key.to_string(), obj.key.clone(), obj.size));
            }
        }
        let fetched = fan_out(&wanted, OBJECT_WORKERS, |(_, object, size)| {
            if *size > MAX_BODY_BYTES as u64 {
                return Err(format!("is larger than {MAX_BODY_BYTES} bytes"));
            }
            match self.bucket.get_object(object) {
                Ok(r) if r.status_code() == 200 => Ok(r.bytes().to_vec()),
                Ok(r) => Err(format!("the bucket answered {}", r.status_code())),
                Err(e) => Err(without_url_userinfo(&e.to_string())),
            }
        });
        Ok(wanted
            .into_iter()
            .zip(fetched)
            .map(|((key, _, _), bytes)| (key, bytes))
            .collect())
    }

    /// PUT decision `key` of session `id` as its own object, create-only:
    /// `If-None-Match: *`, never the unconditional fallback the state
    /// file's put has. A 412 whose stored bytes equal `bytes` is a replay
    /// and succeeds; a 412 with other bytes is `decision_exists`; a bucket
    /// that doesn't honour the condition (a 501, or a failed one-time
    /// probe) can't hold decisions.
    pub(crate) fn put_decision_object(
        &self,
        id: &str,
        key: &str,
        bytes: &[u8],
    ) -> Result<(), crate::decisions::DecisionError> {
        use crate::decisions::{codes, DecisionError};
        let failed = |e: String| DecisionError::new("decision_write_failed", e);
        self.refuse_if_read_only(&format!("recording a decision in '{id}'"))
            .map_err(|e| failed(e.to_string()))?;
        self.probe_conditional_puts()?;
        // The pointer goes first, so no aimed record is ever in the
        // bucket without one; a pointer whose record never lands is
        // harmless, since a reader lists the holder's area itself.
        if let Some(pointer) = aimed_pointer(&self.session_prefix(id), key) {
            // It says nothing without its record, so it isn't the write.
            let _older = push_older_writes();
            self.put_pointer(&pointer).map_err(failed)?;
        }
        let object = format!("{}ctx/{}", self.session_prefix(id), key);
        match self.put_state_if(&object, bytes, None) {
            Ok(r) if (200..300).contains(&r.status_code()) => Ok(()),
            Ok(r) => Err(failed(format!("PUT {object} answered {}", r.status_code()))),
            Err(e) if is_precondition_failed(&e) => match self.bucket.get_object(&object) {
                Ok(r) if r.status_code() == 200 && r.bytes() == bytes => Ok(()),
                _ => Err(DecisionError::new(
                    codes::DECISION_EXISTS,
                    format!("decision key '{key}' already exists in the bucket's copy of '{id}'"),
                )),
            },
            Err(S3Error::HttpFailWithBody(501, _)) => Err(DecisionError::new(
                codes::BUCKET_UNSUPPORTED,
                "the bucket doesn't support conditional writes, so it can't hold write-once \
                 decisions",
            )),
            Err(e) => Err(failed(format!(
                "PUT {object} failed: {}",
                without_url_userinfo(&e.to_string())
            ))),
        }
    }

    /// PUT an index object with an empty body, create-only; one already
    /// there is the same object and counts as written. `Ok(true)` when
    /// this put made it.
    fn put_pointer(&self, key: &str) -> Result<bool, String> {
        match self.put_state_if(key, b"", None) {
            Ok(r) if (200..300).contains(&r.status_code()) => Ok(true),
            Ok(r) => Err(format!("PUT {key} answered {}", r.status_code())),
            Err(e) if is_precondition_failed(&e) => Ok(false),
            Err(e) => Err(format!(
                "PUT {key} failed: {}",
                without_url_userinfo(&e.to_string())
            )),
        }
    }

    /// Whether a backfill finished the bucket's index of aimed records
    /// ([`AIMED_INDEX_COMPLETE`]), so a target with no pointer has no
    /// aimed record anywhere. `Err` when that can't be told.
    ///
    /// The marker is looked for with a listing of its key rather than a
    /// GET: rust-s3 retries a failed request a second later, and a GET of
    /// an absent object fails, so on a bucket with no marker every read
    /// that asked waited a second for a second 404 (koto#954). A listing
    /// answers 200 either way.
    pub(crate) fn aimed_index_complete(&self) -> anyhow::Result<bool> {
        let pages = self
            .bucket
            .list(AIMED_INDEX_COMPLETE.to_string(), None)
            .map_err(|e| anyhow::anyhow!("{}", without_url_userinfo(&e.to_string())))?;
        Ok(pages
            .iter()
            .flat_map(|p| p.contents.iter())
            .any(|o| o.key == AIMED_INDEX_COMPLETE))
    }

    /// The sessions the index names as holding a record aimed at
    /// `target`, as `(workspace prefix, session name)`, each once, from
    /// one listing. A pointer whose record never landed is listed too;
    /// a reader lists the holder's area and finds nothing there.
    pub(crate) fn aimed_holders(
        &self,
        target: &str,
    ) -> anyhow::Result<std::collections::BTreeSet<(String, String)>> {
        self.holders_of(target, false)
    }

    /// [`Self::aimed_holders`], an error when the listing isn't complete.
    pub(crate) fn aimed_holders_whole(
        &self,
        target: &str,
    ) -> anyhow::Result<std::collections::BTreeSet<(String, String)>> {
        self.holders_of(target, true)
    }

    fn holders_of(
        &self,
        target: &str,
        whole: bool,
    ) -> anyhow::Result<std::collections::BTreeSet<(String, String)>> {
        let root = format!("{AIMED_INDEX_ROOT}{target}/");
        let pages = self
            .bucket
            .list(root.clone(), None)
            .map_err(|e| anyhow::anyhow!("{}", without_url_userinfo(&e.to_string())))?;
        if whole {
            fleet::check_whole(&self.bucket, &root, &pages).map_err(anyhow::Error::msg)?;
        }
        let mut out = std::collections::BTreeSet::new();
        let mut count = 0usize;
        for obj in pages.iter().flat_map(|p| p.contents.iter()) {
            count += 1;
            if count > crate::decisions::MAX_AREA_ENTRIES {
                anyhow::bail!("the index of records aimed at {target} holds too many pointers");
            }
            let Some(rest) = obj.key.strip_prefix(&root) else {
                continue;
            };
            let mut parts = rest.split('/');
            if let (Some(prefix), Some(holder), Some(_), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                if is_workspace_prefix(prefix) && !holder.is_empty() {
                    out.insert((prefix.to_string(), holder.to_string()));
                }
            }
        }
        Ok(out)
    }

    /// Whether this host's session `name` is the one the bucket keeps at
    /// `prefix`, so an index pointer naming `(prefix, name)` is its. A
    /// session of the same name in another workspace is a different
    /// session, whose area the sweep never lists either.
    pub(crate) fn holds_at(&self, prefix: &str, name: &str) -> bool {
        self.session_prefix(name) == format!("{prefix}/{}/", session_part(name))
    }

    /// Write the index pointer of every aimed record in the bucket, every
    /// workspace's, then [`AIMED_INDEX_COMPLETE`], so readers trust the
    /// index from then on. Create-only throughout, so a second run, or two
    /// at once, writes nothing new. Any failure stops before the marker.
    ///
    /// It is safe while other sessions write: every koto since the index
    /// began (0.45.0) puts a record's pointer before the record, so a
    /// record this run's listing misses already has its pointer. A koto
    /// older than that, still writing aimed records to the bucket after the
    /// marker lands, would leave records the index never names.
    ///
    /// Each workspace's sessions are listed, then every session's aimed
    /// area and the pointers to write [`BACKFILL_WORKERS`] at a time, so a
    /// bucket of thousands of sessions takes seconds rather than one
    /// request after another (koto#954).
    pub(crate) fn backfill_aimed_index(&self) -> anyhow::Result<AimedBackfill> {
        use crate::decisions::fan_out;
        self.refuse_if_read_only("backfilling the index of aimed decisions")?;
        let list = |prefix: String, delimiter: Option<String>| {
            self.bucket.list(prefix.clone(), delimiter).map_err(|e| {
                anyhow::anyhow!(
                    "listing {prefix} failed: {}",
                    without_url_userinfo(&e.to_string())
                )
            })
        };
        let below = |prefix: &str| -> anyhow::Result<Vec<String>> {
            Ok(list(prefix.to_string(), Some("/".to_string()))?
                .iter()
                .flat_map(|p| p.common_prefixes.iter().flatten())
                .filter_map(|cp| cp.prefix.strip_prefix(prefix)?.strip_suffix('/'))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect())
        };
        let mut done = AimedBackfill::default();
        let workspaces: Vec<String> = below("")?
            .into_iter()
            .filter(|p| is_workspace_prefix(p))
            .collect();
        done.workspaces = workspaces.len();
        let mut sessions: Vec<(String, String)> = Vec::new();
        let named = fan_out(&workspaces, BACKFILL_WORKERS, |w| below(&format!("{w}/")));
        for (workspace, names) in workspaces.iter().zip(named) {
            sessions.extend(names?.into_iter().map(|s| (workspace.clone(), s)));
        }
        let areas = fan_out(&sessions, BACKFILL_WORKERS, |(workspace, session)| {
            let aimed = format!("{workspace}/{}/ctx/koto/aimed/", session_part(session));
            Ok::<_, anyhow::Error>(
                list(aimed.clone(), None)?
                    .iter()
                    .flat_map(|p| p.contents.iter())
                    .filter_map(|obj| {
                        let (target, record) = obj.key.strip_prefix(&aimed)?.split_once('/')?;
                        (!target.is_empty() && !record.is_empty() && !record.contains('/')).then(
                            || format!("{AIMED_INDEX_ROOT}{target}/{workspace}/{session}/{record}"),
                        )
                    })
                    .collect::<Vec<String>>(),
            )
        });
        let mut pointers = Vec::new();
        for area in areas {
            pointers.extend(area?);
        }
        done.records = pointers.len();
        for put in fan_out(&pointers, BACKFILL_WORKERS, |p| self.put_pointer(p)) {
            if put.map_err(anyhow::Error::msg)? {
                done.written += 1;
            }
        }
        self.put_pointer(AIMED_INDEX_COMPLETE)
            .map_err(anyhow::Error::msg)?;
        Ok(done)
    }

    /// Check once per bucket and prefix that the bucket refuses a second
    /// create-only put of one object (Security Considerations): put a probe
    /// object twice with `If-None-Match: *`, and require the second to fail
    /// with 412. A passing probe is remembered in a marker file beside this
    /// host's sessions; a failing one refuses every decision put.
    fn probe_conditional_puts(&self) -> Result<(), crate::decisions::DecisionError> {
        use crate::decisions::{codes, DecisionError};
        let tag =
            crate::cache::sha256_hex(format!("{}\n{}", self.bucket.name(), self.prefix).as_bytes());
        let marker = self
            .local
            .base_dir()
            .join(format!(".decision-bucket-probe-{}", &tag[..16]));
        if marker.is_file() {
            return Ok(());
        }
        // A probe object is no write of the command that needed the answer.
        let _older = push_older_writes();
        let unsupported = || {
            DecisionError::new(
                codes::BUCKET_UNSUPPORTED,
                "the bucket doesn't refuse a second create-only put of one object, so it can't \
                 hold write-once decisions",
            )
        };
        let nonce = crate::cache::sha256_hex(
            format!("{}{:?}", std::process::id(), std::time::SystemTime::now()).as_bytes(),
        );
        let object = format!("{}/{PROBE_FOLDER}/decisions-{}", self.prefix, &nonce[..16]);
        let first = self.put_state_if(&object, b"probe", None);
        if !first
            .as_ref()
            .is_ok_and(|r| (200..300).contains(&r.status_code()))
        {
            return Err(match first {
                Err(S3Error::HttpFailWithBody(501, _)) => unsupported(),
                Err(e) => DecisionError::new(
                    "decision_write_failed",
                    format!(
                        "probing the bucket for create-only puts failed: {}",
                        without_url_userinfo(&e.to_string())
                    ),
                ),
                Ok(r) => DecisionError::new(
                    "decision_write_failed",
                    format!("probing the bucket answered {}", r.status_code()),
                ),
            });
        }
        let second = self.put_state_if(&object, b"probe", None);
        let _ = self.bucket.delete_object(&object);
        match second {
            Err(e) if is_precondition_failed(&e) => {
                let _ = std::fs::write(&marker, b"ok\n");
                Ok(())
            }
            _ => Err(unsupported()),
        }
    }

    /// DELETE exactly one object, the pin or the release record of `id`,
    /// and fail unless the bucket confirms it. A missing object is a
    /// success, as S3 answers it.
    pub(crate) fn delete_reserved_object(&self, id: &str, key: &str) -> anyhow::Result<()> {
        let object = self.reserved_object_key(id, key)?;
        self.bucket.delete_object(&object).map_err(|e| {
            anyhow::anyhow!(
                "DELETE {object} failed: {}",
                without_url_userinfo(&e.to_string())
            )
        })?;
        Ok(())
    }

    /// The header of the bucket's state file for `id`, for a command that
    /// acts on a session this host holds no copy of. `Ok(None)` when the
    /// bucket holds no state file.
    pub(crate) fn remote_header(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::engine::types::StateFileHeader>> {
        let Some(bytes) = self.fetch_remote_state_bytes(id)? else {
            return Ok(None);
        };
        let line = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
        let header = serde_json::from_slice(line)
            .map_err(|e| anyhow::anyhow!("the bucket's header line doesn't parse: {e}"))?;
        Ok(Some(header))
    }

    /// The sessions of this workspace whose prefix holds a pin object, from
    /// one paginated listing of `<prefix>/`: each name whose
    /// `<prefix>/<name>/ctx/koto/links/pin` (or an object under it) is
    /// listed and is a valid session id. Sorted. For `koto session list
    /// --pinned`, which also lists the pins of sessions this host holds no
    /// copy of (R17).
    pub(crate) fn bucket_pinned_sessions(
        &self,
    ) -> Result<Vec<String>, crate::session::pin::BucketError> {
        let prefix = format!("{}/", self.prefix);
        let pages = self
            .bucket
            .list(prefix.clone(), None)
            .map_err(|e| listing_error(&e))?;
        let pin = format!("/ctx/{}", crate::session::pin::PIN_KEY);
        let mut names: Vec<String> = pages
            .iter()
            .flat_map(|page| page.contents.iter())
            .filter_map(|obj| {
                let rest = obj.key.strip_prefix(&prefix)?;
                let (name, tail) = rest.split_once('/')?;
                let tail = format!("/{tail}");
                (tail == pin || tail.starts_with(&format!("{pin}/"))).then(|| name.to_string())
            })
            .collect();
        names = only_session_names(names);
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// [`SessionBackend::bucket_pin`] for the cloud backend: one fresh
    /// listing of `<prefix>/<id>/ctx/koto/`, outside the probe cache (which
    /// keeps failures), then a read of the pin object when one is listed, or
    /// of the release record when no pin is and `local_pin_id` asks whether
    /// it names this host's pin. A listing that fails is `unreachable`, one
    /// whose body doesn't parse is `unparseable`; a listing that succeeds
    /// with no pin object is not a failure. A pin object over the size limit
    /// is `too_large` without being read, and objects under the pin's key
    /// (`koto/links/pin/...`) are `not_a_file`, as on a local store.
    fn bucket_pin_of(
        &self,
        id: &str,
        local_pin_id: Option<&str>,
    ) -> crate::session::pin::BucketPin {
        use crate::session::pin::{
            pin_of_bytes, release_of_bytes, BucketError, BucketPin, PinFact, PinProblem,
            MAX_PIN_BYTES, PIN_KEY, RELEASE_KEY,
        };
        let session = self.session_prefix(id);
        let pages = match self.bucket.list(format!("{session}ctx/koto/"), None) {
            Ok(pages) => pages,
            Err(e) => return BucketPin::Unchecked(listing_error(&e)),
        };
        // The same listing answers the continues relation's check of the
        // removal that follows ([`crate::session::continues_bucket`]), so
        // that check lists nothing again.
        self.stash_ctx_listing(
            id,
            pages
                .iter()
                .flat_map(|page| page.contents.iter())
                .map(|o| crate::session::continues_bucket::ListedObject {
                    key: o.key.clone(),
                    size: o.size,
                    etag: o.e_tag.clone(),
                })
                .collect(),
        );
        let pin_key = format!("{session}ctx/{PIN_KEY}");
        let release_key = format!("{session}ctx/{RELEASE_KEY}");
        let under_pin = format!("{pin_key}/");
        let objects = || pages.iter().flat_map(|page| page.contents.iter());
        if objects().any(|o| o.key.starts_with(&under_pin)) {
            return BucketPin::Pin(PinFact::Unreadable(PinProblem::NotAFile));
        }
        if let Some(pin) = objects().find(|o| o.key == pin_key) {
            if pin.size > MAX_PIN_BYTES as u64 {
                return BucketPin::Pin(PinFact::Unreadable(PinProblem::TooLarge));
            }
            return match self.fetch_object(&pin_key) {
                Ok(Some(bytes)) => BucketPin::Pin(pin_of_bytes(&bytes)),
                // Listed, then gone before the read: an unpin on another
                // host. Read as listed without content, which keeps.
                Ok(None) => BucketPin::Pin(PinFact::Unreadable(PinProblem::MissingContent)),
                Err(_) => BucketPin::Unchecked(BucketError::Unreachable),
            };
        }
        let Some(local_id) = local_pin_id else {
            return BucketPin::NoPin { released: false };
        };
        if !objects().any(|o| o.key == release_key) {
            return BucketPin::NoPin { released: false };
        }
        match self.fetch_object(&release_key) {
            Ok(bytes) => BucketPin::NoPin {
                released: bytes
                    .as_deref()
                    .and_then(release_of_bytes)
                    .is_some_and(|r| r.pin.id.as_deref() == Some(local_id)),
            },
            Err(_) => BucketPin::Unchecked(BucketError::Unreachable),
        }
    }

    /// Whether the bucket's copy of session `id` may hold anything its local
    /// copy doesn't. One listing of the session's prefix answers two
    /// questions. A remote state log longer than the local one has events
    /// this host never saw (another host advanced or rewound the session).
    /// And the two `version.json` files, compared with
    /// [`crate::session::version::check_sync`], show a context write this
    /// host never saw. A remote copy with neither is no newer than the local
    /// one. Anything that can't be read, or a remote version the local copy
    /// has nothing to compare with, can't be shown to be no newer, so it
    /// isn't `Safe`.
    pub fn remote_copy_check(&self, id: &str) -> RemoteCopy {
        use crate::session::version::{check_sync, SessionVersion, SyncCheck};

        let prefix = self.session_prefix(id);
        // The continues relation's check of the same removal may have just
        // listed the prefix whole; that listing serves here too.
        let listing: Vec<(String, u64)> = match self.take_prefix_listing(id) {
            Some(listing) => listing,
            None => match self.bucket.list(prefix.clone(), None) {
                Ok(pages) => pages
                    .into_iter()
                    .flat_map(|page| page.contents.into_iter())
                    .map(|obj| (obj.key, obj.size))
                    .collect(),
                Err(e) => {
                    return RemoteCopy::Unlisted(
                        listing_error(&e),
                        format!(
                            "listing {} failed: {}",
                            prefix,
                            without_url_userinfo(&e.to_string())
                        ),
                    )
                }
            },
        };
        let size_of = |key: &str| {
            listing
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, size)| *size)
        };

        if let Some(remote_len) = size_of(&self.state_key(id)) {
            let local_path = self.local.session_dir(id).join(state_file_name(id));
            let local_len = match std::fs::metadata(&local_path) {
                Ok(meta) => meta.len(),
                Err(e) => {
                    return RemoteCopy::Unreadable(format!("the local log can't be read: {e}"))
                }
            };
            if remote_len > local_len {
                return RemoteCopy::NotSafe(format!(
                    "the remote log is ahead ({remote_len} bytes against {local_len} here)"
                ));
            }
        }

        let version_key = self.version_key(id);
        if size_of(&version_key).is_none() {
            return RemoteCopy::Safe;
        }
        let remote = match self.fetch_object(&version_key) {
            // Removed between the listing and the GET.
            Ok(None) => return RemoteCopy::Safe,
            Ok(Some(bytes)) => match serde_json::from_slice::<SessionVersion>(&bytes) {
                Ok(v) => v,
                Err(e) => {
                    return RemoteCopy::Unreadable(format!(
                        "the remote version.json doesn't parse: {e}"
                    ))
                }
            },
            Err(e) => {
                return RemoteCopy::Unreadable(without_url_userinfo(&format!("{e:#}")));
            }
        };
        let local = match SessionVersion::load(&self.local_version_path(id)) {
            Ok(Some(v)) => v,
            Ok(None) => {
                return RemoteCopy::NotSafe(
                    "the remote copy has a version and the local copy has none".to_string(),
                )
            }
            Err(e) => {
                return RemoteCopy::Unreadable(format!(
                    "the local version.json can't be read: {e:#}"
                ))
            }
        };
        match check_sync(&local, Some(&remote)) {
            SyncCheck::Safe => RemoteCopy::Safe,
            SyncCheck::RemoteNewer => RemoteCopy::NotSafe(format!(
                "the remote copy is ahead (version {} against local {})",
                remote.version, local.version
            )),
            SyncCheck::Conflict {
                local_version,
                remote_version,
                ..
            } => RemoteCopy::NotSafe(format!(
                "the remote copy diverged (version {remote_version} against local {local_version})"
            )),
        }
    }

    /// The names of the sessions under workspace prefix `source_prefix` that
    /// carry a migration marker. One paginated listing of `<prefix>/`
    /// collects exactly the keys `<prefix>/<name>/migrated.json` whose
    /// `<name>` is a valid session id; a context key named `migrated.json`
    /// sits deeper and is not one. Sorted.
    pub(crate) fn migration_marker_names(
        &self,
        source_prefix: &str,
    ) -> anyhow::Result<Vec<String>> {
        let listing_prefix = format!("{}/", source_prefix);
        let suffix = format!("/{}", MIGRATED_MARKER);
        let results = self
            .bucket
            .list(listing_prefix.clone(), None)
            .map_err(|e| {
                anyhow::anyhow!(
                    "listing {} failed: {}",
                    listing_prefix,
                    without_url_userinfo(&e.to_string())
                )
            })?;
        let mut names = std::collections::BTreeSet::new();
        for page in &results {
            for obj in &page.contents {
                let Some(name) = obj
                    .key
                    .strip_prefix(&listing_prefix)
                    .and_then(|rest| rest.strip_suffix(&suffix))
                else {
                    continue;
                };
                if crate::session::validate::validate_session_id(name).is_ok() {
                    names.insert(name.to_string());
                }
            }
        }
        Ok(names.into_iter().collect())
    }

    /// GET the migration marker of session `name` under `source_prefix`:
    /// `Ok(None)` when it is gone.
    pub(crate) fn read_migration_marker(
        &self,
        source_prefix: &str,
        name: &str,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        crate::session::validate::validate_session_id(name)?;
        self.fetch_object(&format!(
            "{}/{}/{}",
            source_prefix,
            session_part(name),
            MIGRATED_MARKER
        ))
        .map_err(|e| anyhow::anyhow!("{}", without_url_userinfo(&format!("{e:#}"))))
    }

    /// What the bucket holds of the migrated source copy `<source_prefix>/<name>/`:
    /// how many objects a removal would delete, the marker included, and the
    /// event lines of its log. The log is read to the end under the import's
    /// own rule (no unparseable line, a final one included, and no seq gap).
    /// A copy with no state file left has no events to lose: only a removal
    /// that stopped part way leaves it so, because the import never deletes
    /// the source's log and a removal deletes the marker last, and a retry
    /// must be able to finish. `Err` says why the copy can't be read.
    pub(crate) fn migrated_source_copy(
        &self,
        source_prefix: &str,
        name: &str,
    ) -> Result<SourceCopy, String> {
        crate::session::validate::validate_session_id(name).map_err(|e| format!("{e:#}"))?;
        let session = format!("{}/{}/", source_prefix, session_part(name));
        let listing = self.bucket.list(session.clone(), None).map_err(|e| {
            format!(
                "listing {} failed: {}",
                session,
                without_url_userinfo(&e.to_string())
            )
        })?;
        let keys: Vec<&str> = listing
            .iter()
            .flat_map(|page| page.contents.iter())
            .map(|obj| obj.key.as_str())
            .filter(|key| key.starts_with(&session))
            .collect();
        let state_key = format!("{}{}", session, state_file_name(name));
        let (events, session_id) = if keys.contains(&state_key.as_str()) {
            match self.fetch_object(&state_key) {
                Ok(Some(bytes)) => {
                    let log = parse_source_log(&bytes)
                        .map_err(|e| format!("the source's log doesn't read to the end: {e}"))?;
                    let id = Some(log.header.session_id).filter(|id| !id.is_empty());
                    (log.event_lines, id)
                }
                // Removed between the listing and the GET.
                Ok(None) => (Vec::new(), None),
                Err(e) => return Err(without_url_userinfo(&format!("{e:#}"))),
            }
        } else {
            (Vec::new(), None)
        };
        Ok(SourceCopy {
            objects: keys
                .iter()
                .filter(|key| !crate::session::continues_bucket::in_backref_area(&session, key))
                .count(),
            events,
            session_id,
        })
    }

    /// What the bucket holds for a marker's target: one listing of
    /// `<target_prefix>/<target_session>/` (the trailing slash keeps `foo`
    /// from matching `foo-2`), and a GET of the state file when there is one.
    /// Its header's `session_id` tells the session apart from a later one
    /// under the name, and its whole log must then read with no error and
    /// begin with every event line of `source`, the migrated source copy,
    /// unchanged (the import carries them verbatim, and the target only
    /// appends after them) before the target counts as present. A truncated
    /// or corrupt copy, one behind the source, or one that differs from it
    /// at any seq is `Unverified`, and so is any target when the source's
    /// log can't be read (`Err`, saying why).
    pub(crate) fn marker_target_status(
        &self,
        target_prefix: &str,
        target_session: &str,
        target_session_id: &str,
        source: Result<&SourceCopy, &str>,
    ) -> TargetStatus {
        if !is_workspace_prefix(target_prefix)
            || crate::session::validate::validate_session_id(target_session).is_err()
        {
            return TargetStatus::Unknown(
                "the marker's target isn't a workspace prefix and a session name".to_string(),
            );
        }
        let session = format!("{}/{}/", target_prefix, session_part(target_session));
        let listing = match self.bucket.list(session.clone(), None) {
            Ok(listing) => listing,
            Err(e) => {
                return TargetStatus::Unknown(format!(
                    "listing {} failed: {}",
                    session,
                    without_url_userinfo(&e.to_string())
                ))
            }
        };
        let keys: Vec<&str> = listing
            .iter()
            .flat_map(|page| page.contents.iter())
            .map(|obj| obj.key.as_str())
            .collect();
        if keys.iter().any(|k| is_migration_marker(&session, k)) {
            return TargetStatus::Migrated;
        }
        let state_key = format!("{}{}", session, state_file_name(target_session));
        if !keys.contains(&state_key.as_str()) {
            return TargetStatus::Absent;
        }
        let bytes = match self.fetch_object(&state_key) {
            Ok(Some(bytes)) => bytes,
            // Removed between the listing and the GET.
            Ok(None) => return TargetStatus::Absent,
            Err(e) => {
                return TargetStatus::Unknown(without_url_userinfo(&format!("{e:#}")));
            }
        };
        match header_session_id(&bytes) {
            Some(id) if id == target_session_id => {}
            Some(id) => return TargetStatus::Replaced(id),
            None => {
                return TargetStatus::Unknown(
                    "the target's state file header doesn't parse or has no session_id".to_string(),
                )
            }
        }
        let source = match source {
            Ok(source) => source,
            Err(why) => {
                return TargetStatus::Unverified(format!("the source copy can't be read: {why}"))
            }
        };
        let target = match parse_source_log(&bytes) {
            Ok(log) => log,
            Err(e) => {
                return TargetStatus::Unverified(format!(
                    "the target's log doesn't read to the end: {e}"
                ))
            }
        };
        // Both logs start at seq 1 with no gap, so index i holds seq i + 1.
        if target.event_lines.len() < source.events.len() {
            return TargetStatus::Unverified(format!(
                "the target's log ends at seq {} and the source's runs to seq {}",
                target.event_lines.len(),
                source.events.len()
            ));
        }
        match target
            .event_lines
            .iter()
            .zip(&source.events)
            .position(|(target, source)| target != source)
        {
            Some(i) => TargetStatus::Unverified(format!(
                "the target's event at seq {} differs from the source's",
                i + 1
            )),
            None => TargetStatus::Present,
        }
    }

    /// Delete every object under `<source_prefix>/<name>/`, the migration
    /// marker last. The first delete that fails stops the removal and is
    /// returned, so the marker is still there and the old copy still
    /// refuses; running it again finishes the job.
    pub(crate) fn delete_migrated_source(
        &self,
        source_prefix: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        crate::session::validate::validate_session_id(name)?;
        let session = format!("{}/{}/", source_prefix, session_part(name));
        let marker = format!("{}{}", session, MIGRATED_MARKER);
        let results = self.bucket.list(session.clone(), None).map_err(|e| {
            anyhow::anyhow!(
                "listing {} failed: {}",
                session,
                without_url_userinfo(&e.to_string())
            )
        })?;
        let delete = |key: &str| {
            self.delete_object(key).map(|_| ()).map_err(|e| {
                anyhow::anyhow!(
                    "deleting {} failed: {}",
                    key,
                    without_url_userinfo(&e.to_string())
                )
            })
        };
        for page in &results {
            for obj in &page.contents {
                // The listing's prefix already holds every key under
                // `session`; the check keeps a key some endpoint returned
                // anyway from ever reaching a delete. The back-references
                // the source's successors keep beside it are theirs, and
                // stay.
                if obj.key == marker
                    || !obj.key.starts_with(&session)
                    || crate::session::continues_bucket::in_backref_area(&session, &obj.key)
                    || left_in_the_bucket(name, &obj.key)
                {
                    continue;
                }
                delete(&obj.key)?;
            }
        }
        delete(&marker)
    }

    /// List session IDs present in S3 under this backend's prefix. A listing
    /// that fails warns and reads as none.
    fn s3_list_sessions(&self) -> Vec<String> {
        self.try_list_sessions().unwrap_or_else(|e| {
            eprintln!("warning: cloud sync: failed to list sessions: {}", e);
            Vec::new()
        })
    }

    /// The session IDs under this backend's prefix, one per
    /// `<prefix>/<session-id>/` the bucket lists. `Err` when the listing
    /// failed, which a caller that must tell an empty workspace from an
    /// unreadable bucket keeps apart from an empty `Ok`.
    ///
    /// Only names koto gives a session are returned, since callers turn them
    /// into folders and object names ([`only_session_names`]).
    pub(crate) fn try_list_sessions(&self) -> anyhow::Result<Vec<String>> {
        let prefix = format!("{}/", self.prefix);
        let results = self
            .bucket
            .list(prefix.clone(), Some("/".to_string()))
            .map_err(|e| {
                anyhow::anyhow!(
                    "listing {} failed: {}",
                    prefix,
                    without_url_userinfo(&e.to_string())
                )
            })?;
        let mut ids = Vec::new();
        for list in &results {
            if let Some(ref prefixes) = list.common_prefixes {
                for cp in prefixes {
                    // Common prefix looks like "<prefix>/<session-id>/"
                    if let Some(name) = cp
                        .prefix
                        .strip_prefix(&prefix)
                        .and_then(|s| s.strip_suffix('/'))
                    {
                        ids.push(name.to_string());
                    }
                }
            }
        }
        Ok(only_session_names(ids))
    }

    /// Check if a session exists in S3 by looking for its state file.
    ///
    /// Any failure, no answer in time included, reads as absent. That is
    /// only safe for a caller that doesn't create anything on "absent"; a
    /// command that does asks [`CloudBackend::s3_head_state`] through
    /// [`SessionBackend::exists_checked`] instead (koto#667).
    fn s3_session_exists(&self, id: &str) -> bool {
        self.s3_head_state(id).unwrap_or(false)
    }

    /// HEAD `id`'s state object: `Ok(true)` when the bucket answers that it
    /// holds it, `Ok(false)` when it answers 404, and [`LookupFailed`] for
    /// anything else (no answer in time, a refused connection, a 5xx or a
    /// 403), which leaves the question open. The HEAD is one bounded ask
    /// ([`probe_ask`]) that ends within [`PROBE_DEADLINE`] (koto#605).
    ///
    /// `koto --offline init` asks nothing: the name is taken as free.
    fn s3_head_state(&self, id: &str) -> Result<bool, LookupFailed> {
        // No session can be held under a name koto doesn't give one.
        if check_session_name(id).is_err() {
            return Ok(false);
        }
        if offline(id) {
            return Ok(false);
        }
        let key = self.state_key(id);
        let bucket = self.probe_bucket();
        let run = LookupRun::new(self.probes.limits);
        match probe_ask(run, move || bucket.head_object(key).map(|_| ())) {
            Ok(()) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => {
                let reason = match &e {
                    S3Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                        LookupFailedReason::TimedOut
                    }
                    // The bucket answered, so it isn't unreachable, and no
                    // listing ran.
                    S3Error::HttpFailWithBody(..) => LookupFailedReason::CheckFailed,
                    _ => LookupFailedReason::Unreachable,
                };
                // The cause goes to stderr only: the refusal's message is
                // fixed text, with nothing the endpoint said in it.
                eprintln!(
                    "koto: checking whether the bucket holds session '{id}' failed: {}",
                    without_url_userinfo(&e.to_string())
                );
                Err(LookupFailed {
                    session: id.to_string(),
                    message: format!(
                        "koto couldn't tell whether the bucket holds session '{id}', so \
                         nothing was created; run the command again once the bucket answers"
                    ),
                    reason,
                    index: LookupIndex::Unknown,
                })
            }
        }
    }

    /// Refuse a request for `key` in a process that sends none for it:
    /// `koto --offline` sends none at all, and `--allow-store-mismatch` on
    /// a session of another store none under that session's prefix
    /// ([`crate::session::store_context::offline_for`]). The paths a write
    /// takes return before they get here, and this keeps one that doesn't
    /// from sending anything.
    fn refuse_if_offline(&self, key: &str) -> anyhow::Result<()> {
        use crate::session::store_context;
        if store_context::offline() {
            anyhow::bail!("no request is sent to the bucket under --offline");
        }
        if let Some(session) = store_context::offline_sessions().into_iter().find(|s| {
            key.starts_with(&self.session_prefix(s)) || key.starts_with(&self.own_session_prefix(s))
        }) {
            anyhow::bail!(
                "no request is sent for session '{session}': its store isn't this process's"
            );
        }
        Ok(())
    }

    /// DELETE `key`. Every delete this backend makes itself goes through
    /// here, as its own PUTs go through [`CloudBackend::put_object`], so a
    /// read-only backend refuses them in one place. The key pushes and
    /// deletes in `sync` take the bucket directly; they are reached only
    /// through a context add or remove, which refuse first.
    fn delete_object(&self, key: &str) -> anyhow::Result<()> {
        self.refuse_if_read_only(&format!("S3 DELETE of {}", key))?;
        self.refuse_if_offline(key)?;
        self.bucket
            .delete_object(key)
            .map(|_| ())
            .map_err(anyhow::Error::from)
    }

    /// Wrapper around `bucket.put_object` that returns a Result.
    fn put_object(&self, key: &str, data: &[u8]) -> anyhow::Result<()> {
        self.refuse_if_read_only(&format!("S3 PUT of {}", key))?;
        self.refuse_if_offline(key)?;
        self.bucket
            .put_object(key, data)
            .with_context(|| format!("S3 PUT failed for key: {}", key))?;
        Ok(())
    }

    /// S3 key for a session's version.json file.
    fn version_key(&self, id: &str) -> String {
        format!("{}/{}/version.json", self.home(id), session_part(id))
    }

    /// Path to the local version.json for a session.
    fn local_version_path(&self, id: &str) -> PathBuf {
        self.local.session_dir(id).join("version.json")
    }

    /// Read the local SessionVersion, creating it if it doesn't exist.
    fn load_or_create_local_version(
        &self,
        id: &str,
    ) -> anyhow::Result<crate::session::version::SessionVersion> {
        use crate::session::version::{get_or_create_machine_id, SessionVersion};

        let path = self.local_version_path(id);
        if let Some(v) = SessionVersion::load(&path)? {
            return Ok(v);
        }
        let machine_id = get_or_create_machine_id()?;
        let v = SessionVersion::new(machine_id);
        v.save(&path)?;
        Ok(v)
    }

    /// The bucket's version record of `id`: `Ok(None)` when the bucket has
    /// none (a first push), `Err` when the bucket couldn't be asked, which
    /// leaves it unknown, never absent.
    fn fetch_remote_version(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::session::version::SessionVersion>> {
        self.read_remote_version(id)
    }

    /// The remote SessionVersion: `Ok(None)` when the bucket has none,
    /// `Err` when the bucket couldn't be asked or holds one that doesn't
    /// parse ([`VersionUnparseable`]). Either leaves the record unknown,
    /// never absent: a push that read a record it can't parse as none would
    /// write over whatever version the bucket is at.
    ///
    /// Listed before it is fetched, so a session that has never pushed one
    /// costs a listing rather than a 404 and rust-s3's one-second retry.
    fn read_remote_version(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::session::version::SessionVersion>> {
        let key = self.version_key(id);
        let Some(bytes) = self.get_object_if_present(&key)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| anyhow::Error::new(VersionUnparseable { key }))
    }

    /// Take `id`'s version lock ([`crate::session::version::VersionLock`]),
    /// the last lock of any path.
    fn lock_version(&self, id: &str) -> anyhow::Result<crate::session::version::VersionLock> {
        crate::session::version::VersionLock::acquire(&self.local.session_dir(id))
    }

    /// Upload the local version.json to S3 as it is: the version record is
    /// owed until the bucket confirms it ([`crate::session::owed`]). For a
    /// record already marked synced here; [`CloudBackend::confirm_version`]
    /// marks one synced.
    fn push_version(&self, id: &str) -> anyhow::Result<()> {
        let dir = self.local.session_dir(id);
        let seen = owed::pending(&dir, OwedClass::VersionRecord);
        let path = self.local_version_path(id);
        let result = std::fs::read(&path)
            .with_context(|| format!("reading version file: {}", path.display()))
            .and_then(|data| self.put_object(&self.version_key(id), &data));
        match &result {
            Ok(()) => owed::confirm(&dir, OwedClass::VersionRecord, seen),
            Err(_) => owed::mark_failed(&dir, OwedClass::VersionRecord),
        }
        result
    }

    /// Mark `id`'s local version record synced, once the bucket confirmed
    /// the objects it describes: PUT the record with its base at its
    /// version first, then save that here. A failed PUT leaves the local
    /// record as it was, unsynced, and the record owed. No local record
    /// sends nothing.
    fn confirm_version(&self, id: &str) -> anyhow::Result<()> {
        use crate::session::version::SessionVersion;

        let _lock = self.lock_version(id)?;
        let dir = self.local.session_dir(id);
        let path = self.local_version_path(id);
        let Some(mut version) = SessionVersion::load(&path)? else {
            return Ok(());
        };
        let seen = owed::pending(&dir, OwedClass::VersionRecord);
        version.last_sync_base = version.version;
        let data = serde_json::to_vec_pretty(&version)?;
        if let Err(e) = self.put_object(&self.version_key(id), &data) {
            owed::mark_failed(&dir, OwedClass::VersionRecord);
            return Err(e);
        }
        version.save(&path)?;
        owed::confirm(&dir, OwedClass::VersionRecord, seen);
        Ok(())
    }

    /// Check versions before a write and count it: under the version lock,
    /// read this host's record and the bucket's, refuse a conflict, and
    /// increment the local version. The caller marks the record synced with
    /// [`CloudBackend::finalize_version_after_push`] once the bucket
    /// confirmed what the write pushed.
    ///
    /// The bucket's record is unknown, not absent, when it can't be read:
    /// the write is counted and kept here, and every push of `id` in this
    /// command is given up ([`CloudBackend::withhold_pushes`]), so the
    /// command sends no write and fails as push-owed. A bucket ahead of this
    /// host's base is a conflict whether or not this host moved since: a
    /// push would write over what it lacks. A host with no local record
    /// takes the bucket's as its base.
    ///
    /// `marks` notes what it changed here, for a write that fails to take
    /// back ([`CloudBackend::take_back_marks`]).
    fn count_version(&self, id: &str, marks: &mut WriteMarks) -> anyhow::Result<()> {
        use crate::session::version::{
            check_sync, conflict_message, get_or_create_machine_id, SessionVersion, SyncCheck,
        };

        let _lock = self.lock_version(id)?;
        let path = self.local_version_path(id);
        let existing = SessionVersion::load(&path)?;
        let given_up = crate::session::store_context::push_given_up(id);
        let remote = if given_up {
            None
        } else {
            match self.fetch_remote_version(id) {
                Ok(remote) => remote,
                Err(e) => {
                    self.withhold_pushes(id, &e, "the bucket's version record couldn't be read");
                    None
                }
            }
        };
        let recorded_before = existing.is_some();
        let mut local = match existing {
            Some(local) => local,
            None => {
                let mut local = SessionVersion::new(get_or_create_machine_id()?);
                if let Some(remote) = &remote {
                    local.version = remote.version;
                    local.last_sync_base = remote.version;
                }
                local
            }
        };
        // The bucket holds this host's own record at this version: a PUT
        // went through and the local save after it didn't.
        if let Some(remote) = &remote {
            if remote.version == local.version && remote.machine_id == local.machine_id {
                local.last_sync_base = local.version;
            }
        }
        match check_sync(&local, remote.as_ref()) {
            SyncCheck::Safe => {}
            SyncCheck::RemoteNewer | SyncCheck::Conflict { .. } => {
                let remote = remote.as_ref().expect("a remote record to be ahead of");
                crate::session::store_context::note_push_failure(
                    id,
                    &PushFailure::Conflict {
                        owed: owed::owed(&self.local.session_dir(id)),
                    },
                );
                anyhow::bail!(
                    "{}",
                    conflict_message(
                        local.version,
                        remote.version,
                        &local.machine_id,
                        &remote.machine_id
                    )
                );
            }
        }
        if crate::session::store_context::push_given_up(id) {
            // Nothing of this write is sent: the record that counts it is
            // owed with it, for the settle that pushes the write.
            marks.version_record =
                owed::mark_new(&self.local.session_dir(id), OwedClass::VersionRecord)?;
        }
        let uncounted = recorded_before.then(|| local.clone());
        local.version += 1;
        local.save(&path)?;
        marks.version = Some((uncounted, local));
        Ok(())
    }

    /// Undo what a context write of `key` recorded ahead of itself, once it
    /// failed with its content not in place: this host then owes the bucket
    /// what it owed before the write, and counts no write it didn't make.
    /// The caller still holds the version lock the marks were made under.
    /// Only the write's own marks go: one another writer set since stays,
    /// and so does a version another one counted.
    ///
    /// A mark that can't be taken back is a warning. It costs a later push
    /// of the copy held here, which is whole.
    fn take_back_marks(&self, session: &str, key: &str, marks: &WriteMarks) {
        use crate::session::version::SessionVersion;

        let dir = self.local.session_dir(session);
        let warn = |what: &str, e: anyhow::Error| {
            eprintln!(
                "warning: cloud sync: taking back {what} after a write that wasn't made \
                 failed: {e:#}"
            );
        };
        if let Some((hash, before)) = &marks.key {
            if let Err(e) = sync_stamp::take_back_owed(&dir, key, hash, before.as_deref()) {
                warn(&format!("the owed mark of '{key}'"), e);
            }
        }
        owed::confirm(&dir, OwedClass::ContextManifest, marks.manifest);
        if let Some((uncounted, counted)) = &marks.version {
            let path = self.local_version_path(session);
            let taken_back = SessionVersion::load(&path).and_then(|now| {
                if now.as_ref() != Some(counted) {
                    return Ok(());
                }
                match uncounted {
                    Some(version) => version.save(&path),
                    // This host had no record before the write: without one,
                    // the next write starts from the bucket's again.
                    None => std::fs::remove_file(&path)
                        .with_context(|| format!("removing {}", path.display())),
                }
            });
            if let Err(e) = taken_back {
                warn("the version it counted", e);
                return;
            }
        }
        owed::confirm(&dir, OwedClass::VersionRecord, marks.version_record);
    }

    /// Treat what `id`'s bucket holds as unknown for the rest of this
    /// command: note the failure, typed from `e`, and give up every push of
    /// `id`, so the writes that follow are kept here and owed and no write
    /// request is sent.
    fn withhold_pushes(&self, id: &str, e: &anyhow::Error, what: &str) {
        eprintln!(
            "warning: cloud sync: {what}, so this write is kept on this host and nothing is \
             sent: {}",
            without_url_userinfo(&format!("{e:#}"))
        );
        let failure = PushFailure::Owed {
            reason: PushReason::in_chain(e).unwrap_or(PushReason::Unreachable),
            owed: owed::owed(&self.local.session_dir(id)),
        };
        crate::session::store_context::note_push_failure(id, &failure);
        crate::session::store_context::give_up_pushes(id);
    }

    /// Mark `id`'s version record synced after the bucket confirmed the
    /// objects it describes ([`CloudBackend::confirm_version`]). Only for a
    /// push that was confirmed: after a failed one the record stays
    /// unsynced, for the next push to count. A failed PUT leaves the record
    /// owed and returns the typed failure, noted for the command.
    pub fn finalize_version_after_push(&self, id: &str) -> Result<(), PushFailure> {
        if let Err(e) = self.confirm_version(id) {
            eprintln!("warning: failed to push version to S3: {:#}", e);
            let failure = PushFailure::Owed {
                // A version file that couldn't be read sent nothing, and
                // the bucket lacks the record all the same.
                reason: PushReason::in_chain(&e).unwrap_or(PushReason::Unreachable),
                owed: owed::owed(&self.local.session_dir(id)),
            };
            crate::session::store_context::note_push_failure(id, &failure);
            return Err(failure);
        }
        Ok(())
    }

    /// The version check before a write: a conflict, a bucket ahead of this
    /// host, or a version lock held past its wait refuses the write before
    /// it lands. A bucket whose record can't be read keeps the write here
    /// with nothing sent ([`CloudBackend::count_version`]).
    /// Anything else that stops the check (the local record unreadable,
    /// say) is a warning and the write goes on.
    fn version_guard(&self, id: &str) -> anyhow::Result<()> {
        self.version_guard_noting(id, &mut WriteMarks::default())
    }

    /// [`CloudBackend::version_guard`], noting in `marks` what it changed.
    fn version_guard_noting(&self, id: &str, marks: &mut WriteMarks) -> anyhow::Result<()> {
        if let Err(e) = self.count_version(id, marks) {
            if is_hard_sync_error(&e)
                || e.downcast_ref::<crate::session::version::VersionLocked>()
                    .is_some()
            {
                return Err(e);
            }
            eprintln!("warning: cloud sync: version check failed: {}", e);
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Deferred writes (koto#376): see `crate::session::batch`.
    // -----------------------------------------------------------------

    /// The pending-writes journal in `id`'s local directory.
    fn journal(&self, id: &str) -> Journal {
        Journal::new(&self.local.session_dir(id))
    }

    /// Whether this process's writes to `id` wait in its batch: it is the
    /// `koto next` tick on `id`, which pushes them once before it returns
    /// (koto#548), or another process pushes them for it
    /// ([`CloudBackend::defers_to_another`]).
    fn defers(&self, id: &str) -> bool {
        self.ticks(id) || self.defers_to_another(id)
    }

    /// Whether another process pushes this process's writes to `id`: the
    /// tick that runs it ([`reentrancy::runs_inside_tick_of`]), or `koto
    /// session flush` closing the write window it runs in
    /// ([`batch::in_window_of`]), or the holder of a
    /// [`CloudBackend::defer_writes_to`] guard.
    pub(crate) fn defers_to_another(&self, id: &str) -> bool {
        !self.probes.read_only
            && (reentrancy::runs_inside_tick_of(id)
                || batch::in_window_of(id)
                || self.defers_by_guard(id))
    }

    /// Whether this process is the `koto next` tick on `id` itself, not a
    /// command it runs.
    fn ticks(&self, id: &str) -> bool {
        reentrancy::is_tick_process() && self.is_own_tick(id)
    }

    /// Whether this process is `id`'s own tick or a command it runs: the
    /// tick marker names `id`.
    fn is_own_tick(&self, id: &str) -> bool {
        self.enclosing_tick().as_deref() == Some(id)
    }

    /// Whether this process already pulled `id`.
    fn has_pulled(&self, id: &str) -> bool {
        self.pulled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    /// Append `payload` to `id`'s log locally, then push the state file;
    /// from the tick on `id` or a command it runs, or inside a write window
    /// on it, the append joins the batch instead and the tick, or `koto
    /// session flush`, pushes it. The caller has run `local_guard`.
    ///
    /// The log's append lock is taken first, waiting as a plain append
    /// waits, and the batch lock after it, the order `koto context add`
    /// takes them in ([`CloudBackend::add_context_locked`]). An append that
    /// held the batch lock while it waited for the append lock could wait
    /// forever on a `context add` that holds the append lock and waits for
    /// the batch lock.
    fn append_logged(
        &self,
        id: &str,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.refuse_if_read_only(&format!("appending to the log of '{}'", id))?;
        let held = crate::engine::persistence::hold_log_lock_blocking(&self.local.state_path(id));
        self.append_logged_held(id, payload, timestamp, held)
    }

    /// [`CloudBackend::append_logged`] under `held`, the local log's append
    /// lock, which the caller took: the line goes in under it, and it is
    /// released before the push, so no network round trip of the push runs
    /// under it. The caller has run `local_guard`.
    ///
    /// The after-commit steps run with no lock held. They append a nested
    /// `context_added`, which takes the append lock: run under the batch
    /// lock, that is the batch lock then the append lock, the reverse of
    /// every append's order, and two writers of one deferred session could
    /// each wait on the other forever.
    fn append_logged_held(
        &self,
        id: &str,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
        held: crate::engine::persistence::HeldLogLock,
    ) -> anyhow::Result<()> {
        let begun = self.begin_logged(id)?;
        let journal = self.commit_logged_held(id, payload, timestamp, held, begun.batch)?;
        self.push_logged(id, journal)
    }

    /// What comes before an append to `id`'s log, under its append lock: the
    /// batch the append goes into is opened, when it goes into one, and the
    /// log is marked owed. An error means the log is as it was.
    fn begin_logged(&self, id: &str) -> anyhow::Result<BegunAppend> {
        self.refuse_if_read_only(&format!("appending to the log of '{}'", id))?;
        // Opening the batch runs the version check, which refuses a
        // conflict before anything of this write lands or is marked owed.
        let batch = if self.defers(id) {
            self.open_batch(id)?
        } else {
            None
        };
        let made = self.mark_log_owed(id)?;
        Ok(BegunAppend { batch, made })
    }

    /// [`CloudBackend::append_logged_held`] from [`CloudBackend::begin_logged`],
    /// which opened `batch`, up to its push: the event is in the log and its
    /// after-commit steps ran. Returns the batch it went into, for
    /// [`CloudBackend::push_logged`]. An error means the event's line didn't
    /// go in whole, or wasn't synced.
    fn commit_logged_held(
        &self,
        id: &str,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
        held: crate::engine::persistence::HeldLogLock,
        batch: Option<(Journal, BatchLock)>,
    ) -> anyhow::Result<Option<Journal>> {
        // Releases `held` once the line is in, before the after-commit
        // steps and the push.
        let commit = self.commit_noted_event(id, held, payload, timestamp)?;
        let journal = batch.map(|(journal, lock)| {
            // The after-commit steps take the append lock, which goes before
            // the batch lock.
            drop(lock);
            journal
        });
        self.local.after_commit(id, payload, &commit);
        Ok(journal)
    }

    /// Push what [`CloudBackend::commit_logged_held`] wrote, unless
    /// `journal`, the batch it went into, is still open for a later push.
    fn push_logged(&self, id: &str, journal: Option<Journal>) -> anyhow::Result<()> {
        match journal {
            Some(journal) => self.push_unless_batched(id, &journal),
            None => discard_owed(self.push_state_after_write(id)),
        }
    }

    /// [`LocalBackend::commit_event_held`] for an event whose log
    /// [`CloudBackend::mark_log_owed`] just marked. An append refused before
    /// its line went in, by a fence, another session under the name or
    /// another store, wrote nothing, and neither did one that failed with the
    /// log as it was or says that nothing of the event is there: its note is
    /// taken back, so the command answers with the error. A repair of the
    /// log's end is no write of the event. Any other log that changed may
    /// hold the line or part of it, and keeps the note. The log stays marked,
    /// which costs a push; only [`CloudBackend::add_context_steps`] takes back
    /// the mark it made.
    fn commit_noted_event(
        &self,
        id: &str,
        held: crate::engine::persistence::HeldLogLock,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<crate::engine::persistence::CommitInfo> {
        let log = self.local.state_path(id);
        // Nobody else appends while `held` is.
        let before = file_stamp(&log);
        self.local
            .commit_event_held(id, held, payload, timestamp)
            .inspect_err(|e| {
                let nothing_there = e
                    .downcast_ref::<AppendFailed>()
                    .is_some_and(|f| matches!(f.left, LogLeft::Appendable | LogLeft::Unappendable));
                if refused_before_append(e) || nothing_there || unchanged_since(&log, before) {
                    take_back_own_write(&self.local.session_dir(id));
                }
            })
    }

    /// Record `id`'s state log owed before a write of it
    /// ([`crate::session::owed`]), so a process stopped between the write
    /// and its push leaves it listed. A mark that can't be written refuses
    /// the write, as a context key's does.
    ///
    /// Returns the mark when the log wasn't owed before, as
    /// [`owed::mark_new`] does.
    fn mark_log_owed(&self, id: &str) -> anyhow::Result<Option<u64>> {
        let dir = self.local.session_dir(id);
        let made = owed::mark_new(&dir, OwedClass::StateLog).with_context(|| {
            format!(
                "recording the log of '{}' as owed to the bucket before writing it",
                id
            )
        })?;
        note_own_write(&dir);
        Ok(made)
    }

    /// After a deferred append's after-commit steps, which run with the
    /// batch lock released: a flush that ran in that gap pushed the batch
    /// without whatever those steps appended, so a batch found closed is
    /// followed by a push at once, as an append outside a batch is. Its
    /// lock is taken with no append lock held and released before the push.
    fn push_unless_batched(&self, id: &str, journal: &Journal) -> anyhow::Result<()> {
        let still_open = match journal.lock()? {
            Some(_lock) => journal.is_open(),
            None => false,
        };
        if still_open {
            return Ok(());
        }
        discard_owed(self.push_state_after_write(id))
    }

    /// [`SessionBackend::add_context_locked`] with the wait for the session's
    /// manifest lock and then the local log's append lock bounded by `wait`
    /// in all.
    ///
    /// The manifest lock comes first, as it does for every context write,
    /// and is held to the end; the store write inside runs under it rather
    /// than taking it again. A manifest lock still held elsewhere once
    /// `wait` has passed is
    /// [`StateLogBusy`](crate::engine::persistence::StateLogBusy), with
    /// nothing stored. A session with no local directory takes no manifest
    /// lock, whose file would create it, and fails at the pull or the
    /// header read, having created nothing.
    ///
    /// The append lock is taken once, before the pull, and passed to the
    /// pull's replacement of the local log and to the append, so neither
    /// takes it again; it is released before the push. Everything between
    /// runs under it, the pull's requests and the store's upload included: a
    /// header rewrite or another process's pull waits for it, for at most
    /// its own bounded wait, and comes back busy if the bucket is slow.
    ///
    /// The batch lock, where a step takes it (the pull's flush of an open
    /// batch, the store write or the append inside a tick or write window),
    /// is taken after the append lock, the order [`CloudBackend::append_logged`]
    /// takes them in. A header rewrite inside a batch takes them in the same
    /// order (see `rewrite_header`), so no path holds the batch lock while
    /// it waits for the append lock.
    pub(crate) fn add_context_locked_within(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &crate::engine::types::EventPayload,
        timestamp: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<()> {
        // Before the locks and the pull, as `read_header` checks it, so a
        // migrated session's local directory gains nothing.
        self.check_not_migrated(id)?;
        if !self.local.session_dir(id).is_dir() {
            return self.add_context_steps(id, store_write, event, timestamp, wait);
        }
        let started = std::time::Instant::now();
        let locked = self.local.with_manifest_lock_within(id, wait, || {
            let remaining = wait.saturating_sub(started.elapsed());
            self.add_context_steps(id, store_write, event, timestamp, remaining)
        })?;
        locked.ok_or_else(|| {
            let waited = started.elapsed();
            crate::engine::persistence::StateLogBusy::new(self.local.state_path(id), waited).into()
        })
    }

    /// The steps of [`CloudBackend::add_context_locked_within`] under the
    /// local log's append lock, waited for at most `wait`: the pull, the
    /// header check, the store write and the append. An append that fails is
    /// a [`ContextEventFailed`], since the content is stored by then.
    fn add_context_steps(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &crate::engine::types::EventPayload,
        timestamp: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<()> {
        let held = crate::engine::persistence::hold_log_lock(&self.local.state_path(id), wait)?;
        self.sync_pull_state_held(id, Some(&held))?;
        self.local.read_header(id)?;
        store_write()?;
        self.local_guard(id)?;
        // A `context_added` is never spooled; the check is the one
        // `append_event` makes, kept so this path spools whatever it does.
        if crate::session::read_spool::spooled(event) && !self.is_own_tick(id) {
            drop(held);
            return crate::session::read_spool::append(
                &self.local.session_dir(id),
                timestamp,
                event,
            );
        }
        let log = self.local.state_path(id);
        // Nobody else appends while `held` is.
        let before = file_stamp(&log);
        let begun = self.begin_logged(id).map_err(|e| {
            if refused_before_append(&e) || is_hard_sync_error(&e) {
                return e;
            }
            ContextEventFailed::not_begun(id, event, e)
        })?;
        let journal = self
            .commit_logged_held(id, event, timestamp, held, begun.batch)
            .map_err(|e| {
                let e = ContextEventFailed::wrap(id, event, e);
                // The log's push is owed for what this add put there, which
                // can be a repair of the log's end without the event: a cut,
                // a split or a newline.
                let owes_nothing = e
                    .downcast_ref::<ContextEventFailed>()
                    .is_some_and(|f| match f.left {
                        Some(LogLeft::Whole | LogLeft::Unfinished) => false,
                        Some(LogLeft::Appendable) => taken_back_since(&log, before),
                        Some(LogLeft::Unappendable) | None => unchanged_since(&log, before),
                    });
                if owes_nothing {
                    owed::confirm(&self.local.session_dir(id), OwedClass::StateLog, begun.made);
                }
                e
            })?;
        self.push_logged(id, journal)
    }

    /// Push `id`'s state file after a write of its log, as
    /// [`CloudBackend::sync_push_state`] does, except that a push refused as
    /// a `session conflict` is an error (koto#477): the write is in this
    /// host's log, and the bucket's copy holds events it lacks, so the
    /// caller must not report the write as synced.
    ///
    /// A push the bucket's answer failed returns its typed failure
    /// ([`PushFailure::of`]): a conflict as [`PushFailure::Conflict`], an
    /// unreachable bucket or refused credentials as [`PushFailure::Owed`].
    /// Callers pass the result through [`discard_owed`], which prints the
    /// owed one as the warning it has always been.
    fn push_state_after_write(&self, id: &str) -> anyhow::Result<()> {
        if crate::session::store_context::push_given_up(id) {
            // Kept here and owed, with no request: this command reports it.
            owed::mark_failed(&self.local.session_dir(id), OwedClass::StateLog);
            return Ok(());
        }
        match self.strict_push_state(id) {
            Err(e) if e.to_string().starts_with("session conflict:") => Err(e),
            Err(e) if crate::engine::persistence::session_superseded(&e).is_some() => Err(e),
            // The session imported elsewhere: the write is in this host's
            // log only and can never be pushed from here, so it must not
            // read as synced either.
            Err(e) if e.downcast_ref::<SessionMigrated>().is_some() => Err(e),
            Err(e) if PushFailure::of(&e).is_some() => {
                // Each later write of this command would push the log again.
                crate::session::store_context::give_up_pushes(id);
                Err(e)
            }
            Err(e) if is_hard_sync_error(&e) => {
                eprintln!("error: cloud sync: {:#}", e);
                Ok(())
            }
            Err(e) => {
                eprintln!("warning: cloud sync failed for state upload: {:#}", e);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// Record that this process pulled `id`; false when it already had.
    fn mark_pulled(&self, id: &str) -> bool {
        self.pulled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string())
    }

    /// S3 key of `id`'s batch-open marker.
    fn batch_marker_key(&self, id: &str) -> String {
        format!("{}{}", self.session_prefix(id), BATCH_MARKER)
    }

    /// Hold `id`'s batch open for one deferred write: the lock, with the
    /// journal created.
    ///
    /// The first write of a batch makes the checks the batch's later writes
    /// skip: the version check, whose conflict refuses the write as it
    /// always has, and the batch-open marker's PUT. `Ok(None)` means the
    /// write isn't deferred after all and pushes at once: the session has
    /// no local directory, or the marker couldn't be written, and a batch
    /// an import can't see must not be opened.
    ///
    /// The opening file, holding the marker's bytes, goes to disk before the
    /// marker goes to the bucket, and gives way to the journal only after,
    /// so a process killed between the two leaves this host something to
    /// find ([`CloudBackend::clear_unopened_batch`]). A marker PUT that
    /// fails leaves the opening file too: the PUT may have landed with its
    /// reply lost, and the next command deletes it if it did. That delete
    /// tells this writer's marker from another's by its bytes, so the marker
    /// carries the writer's pid and a nanosecond nonce beside its
    /// one-second `opened_at`: two writers would have to share a pid and a
    /// nanosecond to collide.
    fn open_batch(&self, id: &str) -> anyhow::Result<Option<(Journal, BatchLock)>> {
        let journal = self.journal(id);
        let Some(lock) = journal.lock()? else {
            return Ok(None);
        };
        if journal.is_open() {
            return Ok(Some((journal, lock)));
        }
        // A push already failed in this command: no batch is opened, and
        // the write is kept here and owed (`push_state_after_write`).
        if crate::session::store_context::push_given_up(id) {
            return Ok(None);
        }
        // A migration answer a read met as unknown is asked again for the
        // write; still unknown, the write is kept here with nothing sent.
        self.confirm_borrowed_migration_check(id)?;
        self.version_guard(id)?;
        // The bucket's version or migration marker couldn't be read: the
        // write is kept here, with no batch and no request.
        if crate::session::store_context::push_given_up(id) {
            return Ok(None);
        }
        let marker = serde_json::json!({
            "session": id,
            "opened_at": crate::engine::types::now_iso8601(),
            "pid": std::process::id(),
            "nonce": marker_nonce(),
        })
        .to_string();
        journal.begin(&lock, marker.as_bytes())?;
        // The marker says a write may follow; the write notes itself.
        let marked = {
            let _older = push_older_writes();
            self.put_object(&self.batch_marker_key(id), marker.as_bytes())
        };
        if let Err(e) = marked {
            // Noted like any failed push, so the command reports it and
            // tries no further push of `id`.
            let e = self.push_failed(id, e);
            crate::session::store_context::give_up_pushes(id);
            eprintln!(
                "warning: cloud sync: couldn't mark a batch open, so this write is pushed at once: \
                 {:#}",
                e
            );
            return Ok(None);
        }
        journal.open(&lock)?;
        Ok(Some((journal, lock)))
    }

    /// Clear what a process that stopped while it opened `id`'s batch left
    /// (killed, or given up after its marker PUT failed): an opening file
    /// with no journal, and the batch-open marker it may have put in the
    /// bucket, which would make every import refuse with nothing on this
    /// host to flush it (koto#381). A no-op without an opening file, which
    /// costs a `stat`; with one, a listing, a GET and a DELETE at most.
    ///
    /// Only under the batch lock, which the opening process held from the
    /// opening file to the journal and lost when it stopped: a live process
    /// still opening the batch makes this wait, and then finds a journal and
    /// leaves the batch to the flush. The caller must not hold the lock
    /// itself. The marker is deleted only when it has the bytes the opening
    /// file holds; any other marker at the key was written since, by
    /// another process or host, and is left to it. The marker goes first,
    /// so a failed request keeps the opening file for the next command to
    /// retry.
    fn clear_unopened_batch(&self, id: &str) -> anyhow::Result<()> {
        let journal = self.journal(id);
        if !journal.is_opening() {
            return Ok(());
        }
        let Some(lock) = journal.lock()? else {
            return Ok(());
        };
        if !journal.is_opening() {
            return Ok(());
        }
        let Some(ours) = journal.opening_marker()? else {
            return Ok(());
        };
        let key = self.batch_marker_key(id);
        let in_bucket = self
            .get_object_if_present(&key)
            .with_context(|| format!("reading the batch-open marker of '{}'", id))?;
        if in_bucket.as_deref() == Some(ours.as_slice()) {
            let _older = push_older_writes();
            self.delete_object(&key)
                .with_context(|| format!("deleting the batch-open marker of '{}'", id))?;
        }
        journal.abandon(&lock)
    }

    /// [`CloudBackend::clear_unopened_batch`] for a caller with its own work
    /// to do whatever happens: a failure is a warning.
    fn try_clear_unopened_batch(&self, id: &str) {
        // A verb that only reads sends no write request: the next writing
        // command clears it.
        if crate::session::store_context::read_only_process() {
            return;
        }
        if let Err(e) = self.clear_unopened_batch(id) {
            eprintln!("warning: cloud sync: {:#}", e);
        }
    }

    /// Push everything an open batch of `id` owes the bucket, then close it.
    /// A no-op in a process whose writes to `id` another process pushes (a
    /// command a tick on `id` runs, or one inside a write window on it),
    /// since the tick or `koto session flush` pushes its batch. The tick on
    /// `id` itself runs this once, on its way out, for its own writes and
    /// its commands' together (koto#548). With no batch open there is
    /// nothing to push, and the only work is clearing a batch begun and
    /// never opened, if one is there.
    ///
    /// The bucket is asked first, uncached, whether `id` was imported
    /// elsewhere while the batch was open (a marker refuses) and whether
    /// another host's version moved past this one's base (a conflict
    /// refuses). Either leaves the batch open and the bucket untouched.
    ///
    /// The writes then go in an order a stop between any two leaves the
    /// bucket readable: each written key's content, the manifest naming
    /// them, the state file whose events name them, `version.json`, then
    /// the objects of removed keys (orphans until then, which nothing
    /// reads) and last the batch-open marker. A flush that stops part way
    /// leaves the batch open, and the next one pushes it all again.
    pub fn flush_pending(&self, id: &str) -> anyhow::Result<()> {
        if self.defers_to_another(id) {
            return Ok(());
        }
        self.flush_batch(id)
    }

    /// Close a write window on `id` (`koto session flush`): push the open
    /// batch as [`CloudBackend::flush_pending`] does, from a process that
    /// may still carry the window's variable. Whether this call found a
    /// batch open to push; `false` doesn't mean nothing went up, since a
    /// pull earlier in the same command (`check_located`, for a session
    /// homed elsewhere) or another process may have pushed it first. On
    /// `Ok` the bucket holds every write the batch held either way.
    pub fn flush_window(&self, id: &str) -> anyhow::Result<bool> {
        self.refuse_if_read_only(&format!("flushing '{}'", id))?;
        let was_open = self.journal(id).is_open();
        self.flush_batch(id)?;
        Ok(was_open)
    }

    /// Cut the unfinished last line off `id`'s log (`koto session flush`, and
    /// `koto next` before it looks at the log), and mark the log owed for the
    /// push that follows. `None` when it has none, which sends no request.
    ///
    /// The bucket's copy comes first: when it holds more events, among them
    /// perhaps the very one this host has part of, the pull takes that copy
    /// and leaves nothing to cut. When that copy can't be looked at, nothing
    /// is cut ([`TailNotCompared`]): it may hold an event with the seq the
    /// mark would get, which is a conflict a person has to settle, and
    /// neither caller has an event yet that needs the cut now. An append does,
    /// and cuts without an answer: `koto next` goes on after the refusal and
    /// leaves the line to its first event.
    pub(crate) fn cut_unfinished_line(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<crate::engine::persistence::TailCut>> {
        use crate::engine::persistence;

        let path = self.local.state_path(id);
        if !persistence::has_unfinished_line(&path)? {
            return Ok(None);
        }
        self.refuse_if_read_only(&format!("cutting the log of '{}'", id))?;
        self.check_not_migrated_to_write(id)?;
        // The pull leaves the bucket alone for a session this process writes
        // with no request, and for a command a tick on it runs.
        if offline(id) || reentrancy::runs_inside_tick_of(id) {
            return Err(anyhow::Error::new(TailNotCompared::new(id)));
        }
        // It also goes on with this host's copy after a listing that failed.
        // It asks for no other listing than this one, whose failure stops the
        // cut.
        self.probe_for(id, false)
            .map_err(|e| e.context(TailNotCompared::new(id)))?;
        self.pull_state(id, None)?;
        let held = persistence::hold_log_lock(&path, persistence::LOG_REPLACE_LOCK_WAIT)?;
        // Its writer may have finished the line by now, or the pull brought
        // it whole.
        if !persistence::has_unfinished_line(&path)? {
            return Ok(None);
        }
        // Another process opened a batch since the flush closed the last
        // one, and with a batch open the pull fetches nothing. A batch the
        // pull pushed itself is closed by now: that push went up only over
        // the copy this host last synced, which holds nothing more.
        if self.journal(id).is_open() {
            return Err(anyhow::Error::new(TailNotCompared::new(id)));
        }
        let dir = self.local.session_dir(id);
        // Before the cut, so a process stopped after it leaves the log listed.
        let made = owed::mark_new(&dir, OwedClass::StateLog)
            .map_err(|e| persistence::TailCutFailed::before(&path, &e))?;
        // A cut that fails leaves the log as it was, and nothing new to push.
        persistence::cut_unfinished_line(&held, &path)
            .inspect_err(|_| owed::confirm(&dir, OwedClass::StateLog, made))
    }

    /// Push what an earlier command left owed of `id`
    /// ([`crate::session::owed::owed`]) before this one writes
    /// (DESIGN-koto-cloud-write-integrity, Decision 3), in the order a push
    /// sends them: an open batch whole, then owed context keys, the
    /// manifest, the state log, the template and the version record.
    ///
    /// Nothing owed reads local files only and sends no request, so a
    /// command with nothing owed costs what it did before. The first class
    /// that still fails stops the settle: each class is tried once, so an
    /// outage costs at most one failed request per class. A record that
    /// can't be read stands for every required class, and since it can't
    /// say which context keys are owed, every key this host holds goes up.
    /// Optional classes are left to [`CloudBackend::settle_optional`].
    ///
    /// The error carries the typed failure ([`PushFailure::of`]) when the
    /// bucket's answer gave one, with what is still owed; a refusal (the
    /// session imported elsewhere, rebound or superseded) is returned as it
    /// is.
    pub fn settle_owed(&self, id: &str) -> anyhow::Result<()> {
        let dir = self.local.session_dir(id);
        if !dir.is_dir() || !owed::any_required(&owed::owed(&dir)) {
            return Ok(());
        }
        self.refuse_if_read_only(&format!("settling what '{}' owes the bucket", id))?;
        let _older = push_older_writes();
        if self.journal(id).is_open() {
            self.flush_batch(id)?;
        }
        let still = |class: OwedClass| owed::owed(&dir).iter().any(|o| o.object == class);
        let withheld = self.withheld_keys(id);
        let home = self.home(id);
        // A record that can't be read is first written back as what it
        // stands for, so each push below can confirm its class; with the
        // context keys' record unreadable, every key this host holds is
        // listed, since which ones are owed is unknown.
        let mut held: Vec<(String, String)> = Vec::new();
        for k in self.local.read_manifest(id).unwrap_or_default().keys.keys() {
            if is_host_local_key(k) || is_pin_record_key(k) {
                continue;
            }
            let path = object_names::listed_path(id, &dir.join("ctx"), k)?;
            if let Ok(data) = std::fs::read(path) {
                held.push((k.clone(), sync_stamp::sha256_hex(&data)));
            }
        }
        owed::rewrite_damaged(&dir, &held)?;
        if still(OwedClass::Context) {
            let missed = sync::push_owed_typed(&self.local, &self.bucket, &home, id, &withheld);
            if let Some((key, why, reason)) = missed.into_iter().next() {
                let failure = PushFailure::Owed {
                    reason: reason.unwrap_or(PushReason::Unreachable),
                    owed: owed::owed(&dir),
                };
                crate::session::store_context::note_push_failure(id, &failure);
                return Err(anyhow::Error::new(FailedPush {
                    failure,
                    cause: anyhow::anyhow!(
                        "cloud sync: context key '{}' of session '{}' is still owed to the \
                         bucket: {}",
                        key,
                        id,
                        why
                    ),
                }));
            }
        }
        if still(OwedClass::ContextManifest) {
            self.refuse_if_read_only(&format!("settling the manifest of '{}'", id))?;
            let manifest_key = format!("{}/{}/ctx/manifest.json", home, session_part(id));
            let settled =
                sync::settle_manifest(&self.bucket, &dir, &home, &manifest_key, &withheld, true);
            self.manifest_cache.invalidate();
            self.forget_probe(id);
            settled.map_err(|e| self.push_failed(id, e))?;
        }
        if still(OwedClass::StateLog) {
            self.strict_push_state(id)?;
        }
        if still(OwedClass::Template) {
            let template_path = self.local.read_events(id).ok().and_then(|(_, events)| {
                events.into_iter().find_map(|e| match e.payload {
                    crate::engine::types::EventPayload::WorkflowInitialized {
                        template_path,
                        ..
                    } if !template_path.is_empty() => Some(template_path),
                    _ => None,
                })
            });
            match template_path {
                Some(path) => self
                    .push_template(id, &path)
                    .map_err(|failure| self.typed_failure(failure, "the template upload failed"))?,
                // A log that names no template has none to send.
                None => owed::clear(&dir, OwedClass::Template)?,
            }
        }
        if still(OwedClass::VersionRecord) {
            // The version record is listed beside every other required
            // class; only one the record names on its own needs a PUT here.
            // The classes before it are confirmed by now, so the record
            // that describes them is marked synced as it goes up.
            if owed::pending(&dir, OwedClass::VersionRecord).is_some() {
                self.confirm_version(id)
                    .map_err(|e| self.push_failed(id, e))?;
            }
        }
        let left = owed::owed_here(&dir);
        if owed::any_required(&left) {
            let failure = PushFailure::Owed {
                reason: PushReason::Unreachable,
                owed: left,
            };
            crate::session::store_context::note_push_failure(id, &failure);
            return Err(anyhow::Error::new(FailedPush {
                failure,
                cause: anyhow::Error::new(StillOwed),
            }));
        }
        Ok(())
    }

    /// Push the optional classes `id` owes ([`OwedClass::Summary`],
    /// [`OwedClass::NameIndex`], [`OwedClass::Pointers`]), once each. A
    /// failure leaves the class owed and is never the command's error: the
    /// session is in the bucket without them.
    pub fn settle_optional(&self, id: &str) {
        let dir = self.local.session_dir(id);
        if self.probes.read_only || !dir.is_dir() {
            return;
        }
        let owed = owed::owed(&dir);
        let has = |class: OwedClass| owed.iter().any(|o| o.object == class);
        if has(OwedClass::Summary) {
            self.put_owed_summary(id);
        }
        if has(OwedClass::NameIndex) {
            if let Err(e) = self.write_entry(id, &self.home(id)) {
                eprintln!("warning: cloud sync: {:#}", e);
            }
        }
        if has(OwedClass::Pointers) {
            self.carry_pin_records(id);
        }
    }

    /// `failure` as the error a push returns, its cause a fixed `what`.
    fn typed_failure(&self, failure: PushFailure, what: &str) -> anyhow::Error {
        anyhow::Error::new(FailedPush {
            failure,
            cause: anyhow::anyhow!("cloud sync: {what}"),
        })
    }

    /// [`CloudBackend::flush_pending`] without the exemption for a process
    /// that defers: what `ensure_pushed` and `koto session flush` run, from
    /// whatever process calls them.
    ///
    /// The batch's state log is recorded owed while the batch is open
    /// ([`crate::session::owed`]); a push the bucket confirms clears it. A
    /// failure the bucket's answer gives, or a version or log conflict,
    /// carries its typed failure ([`PushFailure::of`]) and reads exactly as
    /// before; a refusal (a migration marker, a rebind) is returned as it
    /// is.
    ///
    /// Each write a batch holds was noted when it was made, so the requests
    /// that push it aren't noted again.
    fn flush_batch(&self, id: &str) -> anyhow::Result<()> {
        let _older = push_older_writes();
        self.flush_batch_untyped(id)
            .map_err(|e| self.push_failed(id, e))
    }

    /// [`CloudBackend::flush_batch`] before its error is typed.
    fn flush_batch_untyped(&self, id: &str) -> anyhow::Result<()> {
        use crate::session::version::{check_sync, conflict_message, SyncCheck};

        let journal = self.journal(id);
        if !journal.is_open() {
            // Nothing is owed: a marker this can't delete yet is a warning,
            // and the opening file stays for the next command. A summary a
            // failed PUT left owed goes up on its own.
            self.try_clear_unopened_batch(id);
            self.put_owed_summary(id);
            return Ok(());
        }
        let Some(lock) = journal.lock()? else {
            return Ok(());
        };
        // Another process flushed it while this one waited for the lock.
        let Some(pending) = journal.pending()? else {
            self.put_owed_summary(id);
            return Ok(());
        };
        self.local_guard(id)?;
        crash_before_push();
        let session_dir = self.local.session_dir(id);
        // Read before the log's bytes, so a write marked after them stays
        // owed.
        let log_seen = owed::pending(&session_dir, OwedClass::StateLog);
        if let Some(migrated) = self.read_migration_marker_of(id)? {
            return Err(anyhow::Error::new(migrated));
        }

        // Held from the version check to the version PUT, so no other
        // command on this host moves the record in between. Taken last,
        // after the batch lock.
        let _version_lock = self.lock_version(id)?;
        let version_path = self.local_version_path(id);
        let mut local = self.load_or_create_local_version(id)?;
        // An open batch holds writes the bucket lacks, so this side moved
        // past its base whether or not the batch's first write got its
        // increment to disk (reading or saving the local version can fail
        // there, and that is only a warning). Counted before the check, a
        // remote that also moved reads as the conflict it is rather than as
        // a newer copy, which this push would write over (koto#381). Saved
        // once the check passes.
        let unsaved_increment = local.version == local.last_sync_base;
        if unsaved_increment {
            local.version += 1;
        }
        let remote = self.read_remote_version(id)?;
        if let SyncCheck::Conflict {
            local_version,
            remote_version,
            local_machine,
            remote_machine,
        } = check_sync(&local, remote.as_ref())
        {
            anyhow::bail!(
                "{}",
                conflict_message(
                    local_version,
                    remote_version,
                    &local_machine,
                    &remote_machine
                )
            );
        }
        if unsaved_increment {
            local.save(&version_path)?;
        }

        // One that can't be read says nothing about which keys are here, so
        // it stops the flush with the batch still open.
        let manifest = self.local.read_manifest(id)?;
        // A continues relation whose pointer isn't confirmed stays out, as
        // the pin records do.
        let withheld = self.withheld_keys(id);
        // The recorded keys the batch did write: one it only began to add,
        // and that this host doesn't have, is left as the bucket has it.
        let wrote: Vec<&String> = pending
            .keys
            .iter()
            .filter(|key| pending.wrote(key, manifest.keys.contains_key(key.as_str())))
            .collect();
        let (present, gone): (Vec<&String>, Vec<&String>) = wrote
            .iter()
            .filter(|key| !is_host_local_key(key) && !withheld.contains(key))
            .partition(|key| manifest.keys.contains_key(key.as_str()));
        let ctx_dir = session_dir.join("ctx");
        let ctx_key = |key: &str| format!("{}/{}/ctx/{}", self.home(id), session_part(id), key);
        // A window key a plain write left owed before is owed no more once
        // its object went up here.
        in_parallel(&present, |key| {
            let path = object_names::listed_path(id, &ctx_dir, key)?;
            let data =
                std::fs::read(&path).with_context(|| format!("reading context key '{}'", key))?;
            self.put_object(&ctx_key(key), &data)?;
            sync_stamp::clear_owed(&session_dir, key, &sync_stamp::sha256_hex(&data))
        })?;
        if !wrote.is_empty() {
            // The objects of keys owed from earlier pushes go first, and the
            // manifest leaves out any still owed (koto#646); those are
            // warnings, since this window's own keys all went up.
            sync::push_owed_warning(&self.local, &self.bucket, &self.home(id), id, &withheld);
            // Each key is recorded synced only once the bucket's manifest,
            // read back, lists it (koto#838).
            self.refuse_if_read_only(&format!("S3 PUT of {}", ctx_key("manifest.json")))?;
            sync::settle_manifest(
                &self.bucket,
                &session_dir,
                &self.home(id),
                &ctx_key("manifest.json"),
                &withheld,
                true,
            )?;
        } else {
            self.settle_owed_manifest(id);
        }
        self.carry_pin_records(id);
        let state_path = self.local.session_dir(id).join(state_file_name(id));
        if state_path.exists() {
            let stamped = self.stamp(id).and_then(|s| s.state_etag);
            let log = self.log_to_push(id)?;
            self.put_state_stamped(id, &log.data, stamped)
                .inspect_err(|_| owed::mark_failed(&session_dir, OwedClass::StateLog))?;
            if log.left_out {
                owed::keep_log(&session_dir, log_seen);
            } else {
                owed::confirm(&session_dir, OwedClass::StateLog, log_seen);
            }
        }
        // Marked synced here only once the bucket took the record.
        self.confirm_version(id)?;
        let _ = in_parallel(&gone, |key| {
            if let Err(e) = self.delete_object(&ctx_key(key)) {
                eprintln!(
                    "warning: cloud sync: failed to delete context key '{}': {}",
                    key, e
                );
            }
            Ok(())
        });
        // Whichever settle ran recorded the manifest it read back, ETag
        // included, or forgot it on failure; only the probe's listing is
        // out of date.
        self.manifest_cache.invalidate();
        self.forget_probe(id);
        // The batch stays open until its marker is gone: with the journal
        // closed, nothing would come back to delete a marker left behind,
        // and every import would refuse the session for good. The next
        // flush pushes the batch again, which changes nothing, and retries.
        self.delete_object(&self.batch_marker_key(id))
            .with_context(|| format!("deleting the batch-open marker of '{}'", id))?;
        journal.close(&lock)
    }

    /// Record a removal of `key` that isn't deferred in a batch that
    /// couldn't be flushed before it, when the batch has a line for `key`,
    /// also one of an add that was killed before it stored anything. Without
    /// the removal's line the key would count as an add that was never made:
    /// a read here would fetch it again, and the flush would leave its
    /// object in the bucket. A key the batch has no line for isn't its
    /// flush's business, and gets none.
    fn note_removal_in_open_batch(&self, id: &str, key: &str) -> anyhow::Result<()> {
        let journal = self.journal(id);
        if !journal.is_open() {
            return Ok(());
        }
        let Some(lock) = journal.lock()? else {
            return Ok(());
        };
        // Another process may have flushed it while this one waited.
        if journal.pending()?.is_some_and(|p| p.keys.contains(key)) {
            journal.record(
                &lock,
                &batch::Op::Remove {
                    key: key.to_string(),
                },
            )?;
        }
        Ok(())
    }

    /// Before a write that pushes at once: flush a batch another process
    /// left open, since the manifest this write pushes names the batch's
    /// keys too. A migration marker or a version conflict refuses the
    /// write; any other failure is a warning, as the push itself would be.
    fn settle_batch(&self, id: &str) -> anyhow::Result<()> {
        match self.flush_pending(id) {
            Err(e) if is_hard_sync_error(&e) => Err(e),
            Err(e) => {
                eprintln!("warning: cloud sync: {:#}", e);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// Drop `id`'s open batch without pushing it, once `koto session
    /// resolve` has replaced one side with the other wholesale. The marker
    /// goes first: a failed delete leaves the batch open, so the next flush
    /// deletes it. With no batch open, clears a batch begun and never
    /// opened, if one is there.
    fn discard_batch(&self, id: &str) -> anyhow::Result<()> {
        let journal = self.journal(id);
        if !journal.is_open() {
            self.try_clear_unopened_batch(id);
            return Ok(());
        }
        let Some(lock) = journal.lock()? else {
            return Ok(());
        };
        self.delete_object(&self.batch_marker_key(id))
            .with_context(|| format!("deleting the batch-open marker of '{}'", id))?;
        journal.close(&lock)
    }

    /// The keys whose local copy answers a read of `session` because an
    /// open batch wrote them, so a read never pulls the bucket's stale copy
    /// over one. In a process that doesn't defer to `session` (neither a
    /// command of the tick that owns the batch nor one inside a write window
    /// on it), the batch is flushed first and nothing is left to keep local;
    /// a flush that fails keeps the batch's keys local all the same.
    fn pending_keys(&self, session: &str) -> Option<Pending> {
        let journal = self.journal(session);
        if !journal.is_open() {
            return None;
        }
        // A verb that only reads keeps the batch's keys local rather than
        // pushing them: it sends no write request.
        if !self.defers(session) && !crate::session::store_context::read_only_process() {
            match self.flush_pending(session) {
                Ok(()) => return None,
                Err(e) => eprintln!("warning: cloud sync: {:#}", e),
            }
        }
        match journal.pending() {
            Ok(pending) => pending,
            Err(e) => {
                eprintln!("warning: cloud sync: {:#}", e);
                None
            }
        }
    }

    /// Whether an open batch wrote `key` of `session`, so that the local copy
    /// answers a read of it ([`CloudBackend::pending_keys`]). A key whose add
    /// stopped before it was made is read from the bucket like any other.
    fn batch_wrote(&self, session: &str, key: &str) -> bool {
        self.pending_keys(session)
            .is_some_and(|pending| pending.wrote(key, self.local.meta(session, key).is_some()))
    }

    /// Resolve a version conflict by keeping local or remote state.
    ///
    /// Every key goes to `id`'s home, so the commands run after it from the
    /// same directory read the copy it settled. Its caller checks the
    /// session's location without pulling it
    /// ([`CloudBackend::check_located_to_replace`]): a pull would flush an
    /// open batch first, and meet the very conflict this settles.
    pub fn resolve_conflict(&self, id: &str, keep: &str) -> anyhow::Result<()> {
        use crate::session::version::{get_or_create_machine_id, resolved_version, SessionVersion};

        // Not the bucket's marker: `--keep local` is how a source pushes its
        // last writes before an import, and must work while one is marked.
        // Only the local guard, which a same-host import's other side trips.
        self.local_guard(id)?;

        // What this host owed before the resolve: either side winning whole
        // settles it, so each class is confirmed below unless a write marked
        // it again since.
        let dir = self.local.session_dir(id);
        let settled = [
            OwedClass::StateLog,
            OwedClass::ContextManifest,
            OwedClass::VersionRecord,
        ];
        let seen: Vec<_> = settled
            .iter()
            .map(|class| (*class, owed::pending(&dir, *class)))
            .collect();

        let local_path = self.local_version_path(id);
        // Read, not created: a resolve that stops before either side won
        // (a fetch that failed, say) leaves this host's files as they were.
        // The version chosen below is saved once a side has.
        let local = match SessionVersion::load(&local_path)? {
            Some(local) => local,
            None => SessionVersion::new(get_or_create_machine_id()?),
        };
        // A bucket record that can't be read stops the resolve: a version
        // chosen without it could land below the bucket's. One the bucket
        // holds but that doesn't parse says no version at all, and choosing
        // a side is how it gets replaced, so the resolve goes on from this
        // host's version, saying so.
        let remote = match self.fetch_remote_version(id) {
            Ok(remote) => remote,
            Err(e) if e.downcast_ref::<VersionUnparseable>().is_some() => {
                eprintln!("warning: cloud sync: {e}; resolving from this host's version");
                None
            }
            Err(e) => {
                return Err(e.context(format!("reading the bucket's version record of '{}'", id)))
            }
        }
        .unwrap_or_else(|| SessionVersion::new("unknown".to_string()));

        let machine_id = get_or_create_machine_id()?;
        let new_version = resolved_version(&local, &remote, &machine_id);

        let mut log_left_out = false;
        match keep {
            "local" => {
                // Force-upload entire local session to S3.
                new_version.save(&local_path)?;
                log_left_out = self.force_push_session(id)?;
            }
            "remote" => {
                // Download entire remote session to local.
                self.force_pull_session(id)?;
                new_version.save(&local_path)?;
                // Upload the new version.json to S3 so both sides agree.
                self.push_version(id)?;
            }
            _ => unreachable!(), // Validated by caller.
        }

        // Either side won whole, which settles whatever an open batch owed:
        // its writes went up with the rest of the local copy, or the remote
        // replaced them. Only now, so a resolution that fails part way
        // leaves the batch, and its marker, for the next flush.
        self.discard_batch(id)?;
        for (class, mark) in seen {
            if class == OwedClass::StateLog && log_left_out {
                owed::keep_log(&dir, mark);
            } else {
                owed::confirm(&dir, class, mark);
            }
        }
        Ok(())
    }

    /// Make the bucket hold `id` exactly as this host's local copy has it:
    /// how `koto init --attach-live` adopts a session the local store
    /// started, once the host runs on the cloud backend over the same
    /// sessions directory. A `koto next` there pushes only the state file,
    /// so the whole copy goes up the way `--keep local` sends it. A session
    /// another host imported is refused. The whole-session push fails on a
    /// failed or refused state upload, and this checks once more that the
    /// bucket ends up with the local state file's whole lines byte for byte.
    pub fn adopt_local_copy(&self, id: &str) -> anyhow::Result<()> {
        self.check_not_migrated_to_write(id)?;
        self.resolve_conflict(id, "local")?;
        let local = self
            .read_local_state_bytes(id)
            .map(|log| whole_lines(log).data)
            .ok_or_else(|| anyhow::anyhow!("session '{id}' has no local state file"))?;
        match self.fetch_remote_state_bytes(id)? {
            Some(remote) if remote == local => Ok(()),
            _ => anyhow::bail!(
                "after the upload, the bucket doesn't hold the state of session '{id}'"
            ),
        }
    }

    /// Read the local state file bytes for a session, if present.
    fn read_local_state_bytes(&self, id: &str) -> Option<Vec<u8>> {
        let path = self.local.session_dir(id).join(state_file_name(id));
        std::fs::read(&path).ok()
    }

    /// Fetch the remote state file bytes for a session.
    ///
    /// Distinguishes three outcomes so callers can avoid treating a
    /// transient S3 failure as "remote absent" (which would let the
    /// strict-prefix classifier silently overwrite remote state under
    /// `auto`):
    ///
    /// * `Ok(Some(bytes))` — remote object exists and was fetched.
    /// * `Ok(None)` — remote object is confirmed absent (HTTP 404).
    /// * `Err(..)` — transient / unknown failure. Callers MUST NOT treat
    ///   this as "absent"; under `auto` they should surface an
    ///   [`ChildResolution::Errored`] rather than run the AcceptedLocal
    ///   branch and risk overwriting a remote object we simply couldn't
    ///   reach.
    ///
    /// A non-404 non-200 status is treated as transient — we only trust
    /// 404 as a positive "absent" signal because some S3-compatible
    /// endpoints return 403 or 5xx for objects that actually exist when
    /// auth is misconfigured or the backend is briefly unhealthy.
    fn fetch_remote_state_bytes(&self, id: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let key = self.state_key(id);
        match self.bucket.get_object(&key) {
            Ok(response) => {
                let status = response.status_code();
                if status == 200 {
                    Ok(Some(response.bytes().to_vec()))
                } else if status == 404 {
                    Ok(None)
                } else {
                    Err(anyhow::anyhow!(
                        "remote state fetch returned unexpected status {} for key {}",
                        status,
                        key
                    ))
                }
            }
            Err(e) => Err(anyhow::anyhow!(
                "remote state fetch failed for key {}: {}",
                key,
                e
            )),
        }
    }

    /// Classify a reconciliation decision from already-fetched bytes.
    ///
    /// Split out of [`reconcile_child`] so tests can cover every branch
    /// of the strict-prefix rule without needing a reachable S3
    /// endpoint. The I/O-touching public method reads local and remote
    /// bytes, then hands them to this pure classifier. Returns the
    /// intended action (`Identical`, `AcceptedRemote`, `AcceptedLocal`,
    /// `Skipped`, `Conflict`) or a placeholder `Errored { .. }` for
    /// unknown policy strings. Callers still execute the action — this
    /// function never touches disk or S3.
    pub fn classify_reconciliation(
        local: Option<&[u8]>,
        remote: Option<&[u8]>,
        policy: &str,
    ) -> ChildResolution {
        use crate::session::version::{strict_prefix_classify, StrictPrefixOutcome};

        match policy {
            "skip" => ChildResolution::Skipped,
            "accept-remote" => match remote {
                Some(_) => ChildResolution::AcceptedRemote,
                None => ChildResolution::Errored {
                    message: "remote state not found or unreachable".to_string(),
                },
            },
            "accept-local" => match local {
                Some(_) => ChildResolution::AcceptedLocal,
                None => ChildResolution::Errored {
                    message: "local state not found".to_string(),
                },
            },
            "auto" => match strict_prefix_classify(local, remote) {
                StrictPrefixOutcome::Identical => ChildResolution::Identical,
                StrictPrefixOutcome::AcceptLocal => ChildResolution::AcceptedLocal,
                StrictPrefixOutcome::AcceptRemote => ChildResolution::AcceptedRemote,
                StrictPrefixOutcome::Conflict => ChildResolution::Conflict,
                StrictPrefixOutcome::OneSideMissing => match (local.is_some(), remote.is_some()) {
                    (true, false) => ChildResolution::AcceptedLocal,
                    (false, true) => ChildResolution::AcceptedRemote,
                    _ => ChildResolution::Identical,
                },
            },
            other => ChildResolution::Errored {
                message: format!("unknown children policy: '{}'", other),
            },
        }
    }

    /// Reconcile a single child's state file using the strict-prefix
    /// rule and the provided policy, returning the action taken.
    ///
    /// Intended for use by `session resolve --children=<policy>`. The
    /// parent's lock/version reconciliation happens in
    /// `resolve_conflict`; this helper handles the per-child leg so
    /// callers can iterate over the parent's direct children.
    ///
    /// `policy` maps directly to the `--children` flag:
    /// * `"auto"` — apply the strict-prefix classification and act on
    ///   the result. `Conflict` surfaces as `ChildResolution::Conflict`
    ///   without touching either side.
    /// * `"accept-remote"` — pull remote over local unconditionally.
    /// * `"accept-local"` — push local over remote.
    /// * `"skip"` — return `ChildResolution::Skipped` without touching
    ///   either side.
    ///
    /// Only the whole lines of both logs count. A part of an event that the
    /// bucket's copy ends in never comes here, and `auto` pushes over a copy
    /// that lacks nothing else. One that the log here ends in stays for the
    /// next write to cut, unless the bucket's copy replaces the log.
    pub fn reconcile_child(&self, id: &str, policy: &str) -> ChildResolution {
        let local = self.read_local_state_bytes(id);

        // `skip` is a pure decision with no I/O: short-circuit so a
        // transient S3 fetch error cannot convert an explicit skip into
        // an Errored outcome.
        if policy == "skip" {
            return ChildResolution::Skipped;
        }

        // Probe remote. `Ok(None)` is a confirmed 404 (safe to treat as
        // absent); `Err(..)` is transient/unknown and MUST short-circuit
        // to Errored so `auto` never fires AcceptedLocal over a remote
        // object we couldn't reach.
        let remote = match self.fetch_remote_state_bytes(id) {
            Ok(bytes) => bytes,
            Err(e) => {
                return ChildResolution::Errored {
                    message: format!("remote state unreachable: {}", e),
                };
            }
        };
        let whole = local.clone().map(|log| whole_lines(log).data);
        let remote = remote.map(whole_lines);
        let mut decision = Self::classify_reconciliation(
            whole.as_deref(),
            remote.as_ref().map(|copy| copy.data.as_slice()),
            policy,
        );
        if decision == ChildResolution::Identical && remote.as_ref().is_some_and(|r| r.left_out) {
            decision = ChildResolution::AcceptedLocal;
        }

        // Execute the classified action. `classify_reconciliation`
        // returned the *intent*; this block performs the matching I/O.
        // Any per-child I/O failure converts to `Errored` so sibling
        // reconciliations still process.
        match decision {
            ChildResolution::Identical
            | ChildResolution::Skipped
            | ChildResolution::Conflict
            | ChildResolution::Errored { .. } => decision,
            ChildResolution::AcceptedRemote => match remote {
                Some(copy) => match self.write_local_state_bytes(id, &copy.data) {
                    Ok(()) => {
                        if let (Some(local), Some(whole)) = (&local, &whole) {
                            say_lost_part(id, local, whole, &copy.data);
                        }
                        ChildResolution::AcceptedRemote
                    }
                    Err(e) => ChildResolution::Errored {
                        message: format!("failed to write local state: {}", e),
                    },
                },
                None => ChildResolution::Errored {
                    message: "accept-remote classified but remote bytes were unavailable"
                        .to_string(),
                },
            },
            ChildResolution::AcceptedLocal => match self.push_local_state_bytes(id) {
                Ok(_) => ChildResolution::AcceptedLocal,
                Err(e) => ChildResolution::Errored {
                    message: format!("failed to push local state: {}", e),
                },
            },
        }
    }

    /// Replace the local state file with the given bytes, whole or not at
    /// all and under its append lock, creating the session directory if
    /// needed. A line appended since the caller read the log is lost: it
    /// isn't read again here.
    fn write_local_state_bytes(&self, id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        use crate::engine::persistence::{
            replace_log_bytes, with_log_replace_lock, LOG_REPLACE_LOCK_WAIT,
        };
        let dir = self.local.session_dir(id);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(state_file_name(id));
        with_log_replace_lock(&path, LOG_REPLACE_LOCK_WAIT, || {
            replace_log_bytes(&path, bytes)
        })
    }

    /// PUT the local state file to S3. Unlike `sync_push_state` this
    /// surfaces a `Result` so the caller can distinguish success from
    /// silent failure — `session resolve --children` needs the typed
    /// outcome to report `accepted-local` vs `errored` per child.
    ///
    /// Returns whether the log ends in an unfinished line, which stays here.
    fn push_local_state_bytes(&self, id: &str) -> anyhow::Result<bool> {
        let log = self.log_to_push(id)?;
        self.put_state_over(id, &log.data)?;
        Ok(log.left_out)
    }

    /// Return true if cloud sync is available for callers that want to
    /// gate a feature (e.g., `sync_status` / `machine_id` response
    /// fields) on the backend being `Cloud`.
    #[inline]
    pub fn is_cloud(&self) -> bool {
        true
    }

    /// Best-effort probe: does this session's state file exist on S3?
    ///
    /// Used by `session resolve` to decide whether the post-resolve
    /// parent state is `"fresh"` (local and remote both present after
    /// reconciliation) or `"local_only"` (we wrote locally but S3 was
    /// unreachable during the final push). Returns `false` on any
    /// network or non-success response.
    pub fn remote_state_exists(&self, id: &str) -> bool {
        self.s3_session_exists(id)
    }

    /// Force-upload the local session to S3: every context key the bucket
    /// doesn't already hold as this host has it, then the manifest, the
    /// state file and `version.json` (`koto session resolve --keep local`).
    /// A state upload that fails, or that [`CloudBackend::put_state_over`]
    /// refuses, fails the push with `version.json` not sent.
    ///
    /// Returns what [`CloudBackend::push_local_state_bytes`] does.
    fn force_push_session(&self, id: &str) -> anyhow::Result<bool> {
        let session_dir = self.local.session_dir(id);
        if !session_dir.exists() {
            anyhow::bail!(
                "session directory does not exist: {}",
                session_dir.display()
            );
        }

        // One pass (koto#428): the session's prefix is listed once and its
        // manifest read once, and a context key goes up unless the bucket
        // both holds its object and names it in the manifest with this
        // host's hash: this is a repair, so an object the manifest names but
        // the bucket lost goes up too. (An object whose bytes changed while
        // the manifest kept this host's hash is not compared and not sent.)
        // The keys go in parallel; then the
        // manifest, the state file and `version.json`, in the order the
        // batch flush uses. Host-local keys stay on this host, and files in
        // `ctx/` the manifest doesn't name (its lock) are not context. A key
        // the manifest names with no content file here refuses the push
        // rather than send a manifest naming it. A key whose upload the
        // bucket doesn't confirm is recorded owed, so the manifest leaves
        // it out, and the push fails naming it once the state file and
        // `version.json` went up (koto#646). When the listing or the
        // manifest can't be read, every key goes up.
        // A fresh probe and manifest, not this process's cached ones: the
        // comparison below decides what is skipped.
        self.manifest_cache.invalidate();
        self.forget_probe(id);
        self.prime_manifest(id);
        let remote = self.manifest_cache.get(id).unwrap_or_default();
        let prefix = self.session_prefix(id);
        let listed: HashSet<String> = self
            .bucket
            .list(prefix.clone(), None)
            .map(|pages| {
                pages
                    .iter()
                    .flat_map(|page| page.contents.iter())
                    .map(|obj| obj.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        let ctx_dir = session_dir.join("ctx");
        let manifest = self.local.read_manifest(id)?;
        let withheld = self.withheld_keys(id);
        let mut uploads: Vec<(String, Vec<u8>)> = Vec::new();
        for (key, meta) in &manifest.keys {
            // Every key, one that isn't sent too: the list goes up whole.
            let path = object_names::listed_path(id, &ctx_dir, key)?;
            let held = listed.contains(&format!("{}ctx/{}", prefix, key))
                && remote.keys.get(key).is_some_and(|r| r.hash == meta.hash);
            // A pin record this copy indexes goes up as its own object,
            // below, and leaves the index. A continues relation whose
            // pointer isn't confirmed stays here until it is.
            if is_host_local_key(key) || is_pin_record_key(key) || withheld.contains(key) {
                continue;
            }
            // The bucket holds this very copy: owed no more.
            if held {
                sync_stamp::clear_owed(&session_dir, key, &meta.hash)?;
                continue;
            }
            let data =
                std::fs::read(path).with_context(|| format!("reading context key '{}'", key))?;
            uploads.push((key.clone(), data));
        }
        // The uploads take the bucket directly, past `put_object`'s check.
        if !uploads.is_empty() {
            self.refuse_if_read_only(&format!("S3 PUT of the context of {}", id))?;
        }
        let failed: Mutex<Vec<(String, String)>> = Mutex::default();
        let _ = in_parallel(&uploads, |(name, data)| {
            let s3_key = format!("{}/{}/ctx/{}", self.home(id), session_part(id), name);
            let hash = sync_stamp::sha256_hex(data);
            let sent = match sync::put_confirmed(&self.bucket, &s3_key, data) {
                Ok(()) => sync_stamp::clear_owed(&session_dir, name, &hash),
                Err(e) => {
                    let why = without_url_userinfo(&e.to_string());
                    Err(
                        match sync_stamp::mark_owed_for_push(&session_dir, name, &hash) {
                            Ok(_) => anyhow::anyhow!("{why}"),
                            Err(m) => {
                                anyhow::anyhow!(
                                    "{why}; recording the key as owed failed too: {m:#}"
                                )
                            }
                        },
                    )
                }
            };
            if let Err(e) = sent {
                failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((name.clone(), format!("{:#}", e)));
            }
            Ok(())
        });
        let failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
        self.carry_pin_records(id);
        if let Some(data) = sync::bucket_manifest_of(&session_dir, &withheld)? {
            let s3_key = format!("{}/{}/ctx/manifest.json", self.home(id), session_part(id));
            if let Err(e) = self.put_object(&s3_key, &data) {
                eprintln!(
                    "warning: cloud sync: failed to upload ctx/manifest.json: {}",
                    e
                );
            }
        }
        self.manifest_cache.invalidate();
        self.forget_remote_manifest(id);

        // The state file directly, not through `sync_push_state`, which
        // would flush an open batch and refuse on the very conflict this
        // upload resolves; the context files above cover the batch's keys.
        // A state upload that fails or is refused (a copy a rebind moved
        // since the resolve's header check, `put_state_over`) fails the
        // resolve before `version.json` goes up, so the bucket isn't left
        // with this host's version over a copy that isn't this host's. The
        // context keys and the manifest are already up by then.
        let left_out = self.push_local_state_bytes(id)?;

        self.push_version(id)?;

        if !failed.is_empty() {
            let keys: Vec<String> = failed
                .iter()
                .map(|(key, why)| format!("'{}' ({})", key, why))
                .collect();
            let (noun, them) = if failed.len() == 1 {
                ("key", "it")
            } else {
                ("keys", "them")
            };
            anyhow::bail!(
                "cloud sync: the upload of context {noun} {} of session '{id}' to the bucket \
                 failed; the bucket's manifest leaves {them} out until a later push uploads \
                 {them}, so run the command again once the bucket answers",
                keys.join(", "),
            );
        }
        Ok(left_out)
    }

    /// Download the entire remote session from S3 to local.
    ///
    /// Every object is fetched before anything is written here: a fetch
    /// that fails, a listing that can't be made, or an answer other than
    /// the object (or, for the state object, its absence) is collected,
    /// and when any did the pull returns [`ObjectsNotMoved`] naming them
    /// with this host's copy untouched. Skipping one silently would leave
    /// a copy that reads as the bucket's while missing part of it, and the
    /// resolve that follows would record it settled. A context write made
    /// here during the fetch refuses the pull too, with nothing written.
    ///
    /// Of the bucket's log, only the whole lines come.
    fn force_pull_session(&self, id: &str) -> anyhow::Result<()> {
        let session_dir = self.local.session_dir(id);
        let manifest_before = self.local.manifest_bytes(id)?;
        let mut failed: Vec<String> = Vec::new();

        let state_key = self.state_key(id);
        let state: Option<Vec<u8>> = match self.bucket.get_object(&state_key) {
            Ok(response) if response.status_code() == 200 => {
                Some(whole_lines(response.bytes().to_vec()).data)
            }
            Ok(response) if response.status_code() == 404 => None,
            Err(e) if is_not_found(&e) => None,
            Ok(_) | Err(_) => {
                failed.push(state_key.clone());
                None
            }
        };

        // Every context object, by listing the ctx/ prefix. Host-local keys
        // aren't the bucket's to replace: this host keeps its own, and keeps
        // them in the manifest it takes from the bucket.
        let ctx_prefix = format!("{}/{}/ctx/", self.home(id), session_part(id));
        let mut objects: Vec<(String, Vec<u8>)> = Vec::new();
        match self.bucket.list(ctx_prefix.clone(), None) {
            Ok(results) => {
                for obj in results.iter().flat_map(|list| list.contents.iter()) {
                    let Some(file_name) = obj.key.strip_prefix(&ctx_prefix) else {
                        continue;
                    };
                    if file_name.is_empty() || is_host_local_key(file_name) {
                        continue;
                    }
                    // Before it is asked for: the store sends no request for
                    // a key with such a part, which would read here as a
                    // bucket that didn't answer.
                    object_names::context_path(id, &session_dir.join("ctx"), file_name)?;
                    match self.bucket.get_object(&obj.key) {
                        Ok(response) if response.status_code() == 200 => {
                            objects.push((file_name.to_string(), response.bytes().to_vec()));
                        }
                        _ => failed.push(file_name.to_string()),
                    }
                }
            }
            Err(_) => failed.push(ctx_prefix.clone()),
        }
        if !failed.is_empty() {
            return Err(anyhow::Error::new(ObjectsNotMoved {
                session: id.to_string(),
                objects: failed,
            }));
        }
        // Every name is checked before the first write, so a refused pull
        // leaves this host's copy as it was.
        let ctx_dir = session_dir.join("ctx");
        let mut placed: Vec<(PathBuf, String, Vec<u8>)> = Vec::with_capacity(objects.len());
        let rows = lineage_rows_of_pull(id, &objects);
        for (key, data) in objects {
            let path = object_names::context_path(id, &ctx_dir, &key)?;
            if key == "manifest.json" {
                object_names::check_list(id, &data)?;
            }
            placed.push((path, key, data));
        }

        // The manifest lock and then the log's append lock, the order every
        // context write takes them in. No request is made under either.
        self.local.with_manifest_lock(id, || {
            // A context write that landed while the bucket was read isn't in
            // what was fetched, and would be lost under it.
            anyhow::ensure!(
                self.local.manifest_bytes(id)? == manifest_before,
                "the context of session '{id}' changed on this host while the bucket's copy was \
                 fetched; nothing was written. Running the command again replaces that change \
                 too: save its value first if you need it"
            );
            if let Some(bytes) = state {
                let state_path = session_dir.join(state_file_name(id));
                // Under the log's append lock, replaced by temp file and
                // rename, as `sync_pull_state` replaces it (koto#239).
                crate::engine::persistence::with_log_replace_lock(
                    &state_path,
                    crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
                    || {
                        refuse_cross_import_pull(id, &state_path, &bytes)?;
                        crate::engine::persistence::replace_log_bytes(&state_path, &bytes)
                    },
                )?;
            }

            let kept: Vec<(String, crate::session::context::KeyMeta)> = self
                .local
                .read_manifest(id)
                .map(|m| {
                    m.keys
                        .into_iter()
                        .filter(|(key, _)| is_host_local_key(key))
                        .collect()
                })
                .unwrap_or_default();
            // The path index learns of each lineage key the pull brings
            // before it is written, under the shared index lock held across
            // the loop.
            let _index = crate::session::path_index::record_lineage(self.local.base_dir(), &rows);
            // Each key is replaced whole, and the manifest that lists them
            // goes last: a pull that stops part way leaves no key cut short
            // and none listed that isn't here, and the resolve, which isn't
            // recorded settled, can be run again.
            let mut manifest = None;
            for (local_path, file_name, data) in placed {
                if file_name == "manifest.json" {
                    manifest = Some(data);
                    continue;
                }
                if let Some(parent) = local_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                // Decisions and the supersede marker are write-once: a pull
                // never overwrites one.
                if crate::decisions::is_write_once_key(&file_name) {
                    pull_decision_copy(&session_dir, &local_path, &data)?;
                    continue;
                }
                self.local
                    .stage_content(id, &file_name, &data)
                    .and_then(StagedFile::publish)
                    .with_context(|| format!("writing {}", local_path.display()))?;
            }
            match manifest {
                Some(data) => self
                    .local
                    .replace_manifest_bytes(id, &with_host_local_keys(data, &kept)),
                None => Ok(()),
            }
        })
    }
}

/// Say on stderr that the log of `id` here, `local` with the whole lines
/// `whole`, ended in a part of an event that the bucket's copy `remote` doesn't
/// have, or that is too short to tell, when that copy replaces it. Nothing of
/// its content is printed.
fn say_lost_part(id: &str, local: &[u8], whole: &[u8], remote: &[u8]) {
    if let Some((bytes, after)) = state_log::lost_part(local, whole, remote) {
        eprintln!(
            "warning: the log of session '{id}' on this host ended in an unfinished line, \
             {bytes} bytes after event {after}, which the bucket's copy may not have; that copy \
             holds more events and replaced the log"
        );
    }
}

/// Say on stderr that `copy`, the bucket's log of `id`, ended in a part of an
/// event after its whole lines `whole`, the ones this host took. Only a pull
/// says it: the first one after a resolve fetches the copy again.
fn say_left_out(id: &str, copy: &[u8], whole: &[u8]) {
    if let Some((bytes, after)) = state_log::lost_part(copy, whole, whole) {
        eprintln!(
            "warning: the bucket's copy of the log of session '{id}' ended in an unfinished line, \
             {bytes} bytes after event {after}, which was left out here; check whether the last \
             command on the host that wrote it did its work"
        );
    }
}

/// The path index rows for the lineage keys a pull of session `id` brings:
/// the continues relation (`koto/links/continues/<pred>`) and the imported-from
/// record. A body that can't be read still gets its continues row, naming the
/// predecessor without an id.
fn lineage_rows_of_pull(
    id: &str,
    objects: &[(String, Vec<u8>)],
) -> Vec<crate::session::path_index::LineageRow> {
    use crate::session::path_index::LineageRow;
    let prefix = crate::session::links::continues_prefix();
    let mut rows = Vec::new();
    for (key, bytes) in objects {
        let body = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        let text = |field: &str| {
            body.as_ref()
                .and_then(|b| b.get(field))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        if let Some(pred) = key.strip_prefix(prefix.as_str()) {
            rows.push(LineageRow::Continues {
                holder: id.to_string(),
                peer: pred.to_string(),
                peer_id: text("session_id").filter(|s| !s.is_empty()),
            });
        } else if key == crate::session::import_links::IMPORTED_FROM_KEY {
            rows.push(LineageRow::Import {
                copy: id.to_string(),
                from: text("from_session").unwrap_or_default(),
                from_id: text("from_session_id").unwrap_or_default(),
            });
        }
    }
    rows
}

/// Bring a decision object down to `local_path` create-only: a file, or
/// anything else, already at that path is kept as it is, since a pull
/// never overwrites a decision key (DESIGN-decision-record.md, Decision 1).
/// The bytes go to a temporary file in `session_dir` first and are
/// published with a create-only rename, so no reader sees a partial body.
fn pull_decision_copy(session_dir: &Path, local_path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use crate::engine::atomic_fs::{atomic_create_rename_strict, AtomicCreateError};
    use std::io::Write;
    if std::fs::symlink_metadata(local_path).is_ok() {
        return Ok(());
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-decision-pull-")
        .tempfile_in(session_dir)
        .with_context(|| format!("failed to stage a decision in {}", session_dir.display()))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    let (_, staged) = tmp.keep().map_err(|e| e.error)?;
    let published = atomic_create_rename_strict(&staged, local_path);
    let _ = std::fs::remove_file(&staged);
    match published {
        Ok(()) | Err(AtomicCreateError::Collision) => Ok(()),
        Err(AtomicCreateError::Io(e)) => Err(anyhow::Error::new(e).context(format!(
            "failed to write the pulled decision {}",
            local_path.display()
        ))),
    }
}

/// The pin records a staged import holds under `ctx_dir`, as keys relative
/// to it: `koto/links/pin` when it is a file, every file under it when it
/// is a directory (an unreadable pin), and `koto/pin-release`. Sorted.
fn staged_pin_records(ctx_dir: &Path) -> Vec<String> {
    use crate::session::pin::{PIN_KEY, RELEASE_KEY};
    fn files_under(dir: &Path, key: &str, out: &mut Vec<String>) {
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            return;
        };
        if meta.file_type().is_file() {
            out.push(key.to_string());
        } else if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    files_under(&entry.path(), &format!("{key}/{name}"), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    files_under(&ctx_dir.join(PIN_KEY), PIN_KEY, &mut out);
    files_under(&ctx_dir.join(RELEASE_KEY), RELEASE_KEY, &mut out);
    out.sort();
    out
}

/// The decision objects staged under `ctx_dir`, as context keys: every
/// regular file below the decision areas and `koto/packets/`, sorted.
fn staged_decision_records(ctx_dir: &Path) -> Vec<String> {
    fn files_under(dir: &Path, key: &str, out: &mut Vec<String>) {
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            return;
        };
        if meta.file_type().is_file() {
            out.push(key.to_string());
        } else if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    files_under(&entry.path(), &format!("{key}/{name}"), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    for area in crate::decisions::AREAS
        .iter()
        .chain(std::iter::once(&crate::decisions::PACKETS_AREA))
    {
        files_under(&ctx_dir.join(area), area, &mut out);
    }
    out.sort();
    out
}

/// The names in `listed`, folder names from a bucket listing, that koto
/// gives a session. The others are left out, so one of them doesn't keep the
/// sessions beside it from being listed, and named in one warning per
/// process, all but koto's own [`PROBE_FOLDER`].
fn only_session_names(listed: Vec<String>) -> Vec<String> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let (names, others): (Vec<String>, Vec<String>) = listed
        .into_iter()
        .partition(|name| check_session_name(name).is_ok());
    if let Some(text) = left_out(&others) {
        WARNED.call_once(|| eprintln!("warning: cloud sync: {text}"));
    }
    names
}

/// Whether a removal of `session` leaves the listed object `key` where it
/// is, with a warning, because no request can name it: the client would take
/// its `.` or `..` part out of the address and delete another object. The
/// session's own objects and its copy here still go.
fn left_in_the_bucket(session: &str, key: &str) -> bool {
    if crate::session::gated::can_name_object(key) {
        return false;
    }
    eprintln!(
        "warning: cloud sync: the object {} in the bucket under session '{session}' was left \
         there: koto gives no object that name; check who can write to the store",
        crate::session::validate::shown_name(key)
    );
    true
}

/// What [`only_session_names`] says of the names it left out: the first few,
/// and how many more there are. koto's own [`PROBE_FOLDER`] is no sign of
/// another writer, so it isn't among them.
fn left_out(others: &[String]) -> Option<String> {
    const NAMED: usize = 5;
    let mut shown: Vec<String> = others
        .iter()
        .filter(|name| *name != PROBE_FOLDER)
        .map(|name| shown_name(name))
        .collect();
    if shown.is_empty() {
        return None;
    }
    shown.sort();
    shown.dedup();
    let more = shown.len().saturating_sub(NAMED);
    shown.truncate(NAMED);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    Some(format!(
        "the bucket lists {}{more} beside this workspace's sessions, which koto doesn't give a \
         session as a name, so they were left out; check who can write to the store",
        shown.join(", ")
    ))
}

/// A manifest pulled from the bucket, as this host keeps it: whatever
/// host-local keys it lists dropped, and this host's own (`kept`) put back.
/// Bytes that don't parse as a manifest are kept as they are.
fn with_host_local_keys(
    pulled: Vec<u8>,
    kept: &[(String, crate::session::context::KeyMeta)],
) -> Vec<u8> {
    let Ok(mut manifest) = serde_json::from_slice::<crate::session::context::Manifest>(&pulled)
    else {
        return pulled;
    };
    let host_local = manifest.drop_host_local();
    if !manifest.drop_pin_records() && !host_local && kept.is_empty() {
        return pulled;
    }
    manifest.keys.extend(kept.iter().cloned());
    serde_json::to_vec_pretty(&manifest).expect("Manifest serialize is infallible")
}

/// Build a placeholder `SessionInfo` for a session that exists only in S3
/// and has no local copy to read full metadata from.
///
/// `template_source_status` is unconditionally `None` here: there is no
/// header in scope to check, so this can never be inferred from -- or
/// overridden by -- any other session's recorded status for the same id.
fn placeholder_session_info(id: String) -> SessionInfo {
    SessionInfo {
        id,
        created_at: String::new(),
        template_hash: String::new(),
        parent_workflow: None,
        template_source_status: None,
        template_source_dir: None,
        execution_dir: None,
        session_id: None,
        kind: None,
    }
}

impl SessionBackend for CloudBackend {
    fn home_wake(&self) -> crate::engine::home_wake::HomeWake {
        self.local.home_wake()
    }

    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        let path = self.local.create(id)?;
        Ok(path)
    }

    fn session_dir(&self, id: &str) -> PathBuf {
        self.local.session_dir(id)
    }

    fn store_identity(&self) -> Option<crate::engine::types::SessionStoreIdentity> {
        let base = self.local.base_dir();
        Some(crate::engine::types::SessionStoreIdentity {
            kind: "cloud".to_string(),
            base: std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf()),
            bucket: Some(self.bucket.name()),
            prefix: Some(self.prefix.clone()),
        })
    }

    fn exists(&self, id: &str) -> bool {
        if self.local.exists(id) {
            return true;
        }
        // Fall back to S3 check.
        self.s3_session_exists(id)
    }

    fn exists_checked(&self, id: &str) -> anyhow::Result<bool> {
        if self.local.exists(id) {
            return Ok(true);
        }
        self.s3_head_state(id).map_err(anyhow::Error::new)
    }

    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        // First, since the bucket's objects go before the local copy.
        check_session_name(id)?;
        self.refuse_if_read_only(&format!("removing '{}'", id))?;
        // A workspace whose copy was imported on this host must not delete
        // the imported session that now holds the name.
        self.local_guard(id)?;
        if offline(id) {
            // `--offline`, or `--allow-store-mismatch` on a writing verb:
            // the bucket's delete can't be sent, so it can't be confirmed,
            // and the bucket would keep a copy no host could then finish or
            // remove by name. This host's copy stays for a removal from the
            // session's own store; one that owes the bucket a required
            // object says so, since that is what a later removal waits on.
            if crate::session::store_context::offline() {
                self.check_removable(id)?;
                return Err(anyhow::Error::new(RemovalUnconfirmed {
                    session: id.to_string(),
                    reason: RemovalReason::Offline,
                    owed: Vec::new(),
                    remaining: Vec::new(),
                }));
            }
            // A session of another store that `koto session prune
            // --allow-store-mismatch` removes: this host's copy only, with
            // no request to a bucket that isn't the session's.
            return self.local.remove_dir(id);
        }
        // Nothing required owed, then the bucket's delete, then the local
        // copy (DESIGN-koto-cloud-write-integrity, Decision 6). The local
        // copy goes last because it is what a retry starts from: removed
        // first, a delete that then failed left the bucket holding a copy
        // no host could finish or remove by name, and lost whatever the
        // bucket hadn't confirmed. Each step returns its own refusal, with
        // both copies kept or only bucket objects gone.
        self.check_removable(id)?;
        // Once this session's log is gone no replace of it can seal, so
        // every unsealed attempt on it goes first.
        match self.delete_remote_session(id, AttemptRule::SourceGoing) {
            Ok(()) => {}
            // The bucket's copy under this name is another session's: there
            // is nothing of this one's there to delete, and the copy there
            // is left alone. This host's copy is the one asked to go.
            Err(e) => match e.downcast::<CopyNotOwn>() {
                Ok(not_own) if not_own.replacing => eprintln!("warning: cloud sync: {not_own}"),
                Ok(not_own) => {
                    eprintln!(
                        "warning: cloud sync: the bucket's copy under {} {}, so only this \
                         machine's copy of '{id}' is removed",
                        not_own.prefix,
                        match &not_own.found {
                            Some(found) => format!("is another session's (session_id {found})"),
                            None => "has no state object naming this session".to_string(),
                        }
                    );
                    self.drop_own_backref(id);
                }
                Err(e) => return Err(e),
            },
        }
        self.local.remove_dir(id)
    }

    fn list(&self) -> anyhow::Result<Vec<SessionInfo>> {
        let mut local_sessions = self.local.list()?;
        let local_ids: std::collections::HashSet<String> =
            local_sessions.iter().map(|s| s.id.clone()).collect();

        // Merge in any sessions that exist only in S3.
        let remote_ids = self.s3_list_sessions();
        for remote_id in remote_ids {
            if !local_ids.contains(&remote_id) {
                // We can't extract full metadata without downloading the
                // state file, so provide placeholder values.
                local_sessions.push(placeholder_session_info(remote_id));
            }
        }

        local_sessions.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(local_sessions)
    }

    /// A bucket that can't be listed is an error here, where
    /// [`list`](SessionBackend::list) warns and returns this host's own.
    fn list_checked(&self) -> anyhow::Result<CheckedListing> {
        if crate::session::store_context::offline() {
            anyhow::bail!(
                "no request is sent to the bucket under --offline, so the sessions it holds \
                 can't be listed; run the command once without --offline"
            );
        }
        let mut listing = self.local.list_checked()?;
        let here: std::collections::HashSet<String> = listing
            .sessions
            .iter()
            .map(|s| s.id.clone())
            .chain(listing.unread.iter().cloned())
            .collect();
        let only_remote = self.try_list_sessions()?;
        listing
            .unread
            .extend(only_remote.into_iter().filter(|id| !here.contains(id)));
        Ok(listing)
    }

    fn append_header(
        &self,
        id: &str,
        header: &crate::engine::types::StateFileHeader,
    ) -> anyhow::Result<()> {
        self.local_guard(id)?;
        note_own_write(&self.local.session_dir(id));
        self.local.append_header(id, header)?;
        self.sync_push_state(id);
        Ok(())
    }

    /// Append locally, then push the state file; inside a tick on `id`, the
    /// append joins the tick's batch instead and the tick pushes it.
    fn append_event(
        &self,
        id: &str,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.local_guard(id)?;
        // An anchorless read of `id` by anything but its own tick, and the
        // pull of a changed key such a read made, are kept on this host, in
        // the read spool, and never written into `id`'s log or pushed: the
        // reader must not become a writer of a session it only read. Nothing
        // that decides from the log misses the pull: clear-on-entry already
        // passes over `sync` writes (`crate::engine::clear_on_entry`).
        //
        // For reads this is the backstop for a caller that doesn't route
        // them. `koto context get` and `exists` do: they spool a read
        // themselves, most reads made in `id`'s own tick included, send the
        // few of those that belong in the log through `append_own_read`,
        // which skips this, and write a read from another agent session into
        // the reader's anchor, carrying the session it read in `session`.
        // That one is the anchor's own write and goes into its log like any
        // other; `read_spool::spooled` is false for it.
        if crate::session::read_spool::spooled(payload) && !self.is_own_tick(id) {
            return crate::session::read_spool::append(
                &self.local.session_dir(id),
                timestamp,
                payload,
            );
        }
        self.append_logged(id, payload, timestamp)
    }

    fn add_context_locked(
        &self,
        id: &str,
        store_write: &mut dyn FnMut() -> anyhow::Result<()>,
        event: &crate::engine::types::EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.add_context_locked_within(
            id,
            store_write,
            event,
            timestamp,
            crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
        )
    }

    /// The read ran in `id`'s own tick, as its reader judged: into the log
    /// and pushed, like any event, with no spool backstop.
    fn append_own_read(
        &self,
        id: &str,
        payload: &crate::engine::types::EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.local_guard(id)?;
        self.append_logged(id, payload, timestamp)
    }

    fn read_events(
        &self,
        id: &str,
    ) -> anyhow::Result<(
        crate::engine::types::StateFileHeader,
        Vec<crate::engine::types::Event>,
    )> {
        // Before the pull, so a migrated session's local file is left
        // exactly as it was.
        self.check_not_migrated(id)?;
        self.sync_pull_state(id)?;
        let read = self.local.read_events(id)?;
        Ok(read)
    }

    /// The compiled template `id` was initialized with, from its
    /// `template.json` in the bucket: an error when the bucket has none,
    /// when it can't be read, or when its bytes don't hash to `hash`, the
    /// one the session's header records.
    ///
    /// The bytes are only returned, never stored beside the log. A file
    /// there named by the hash is what `koto next` would load
    /// (`resolve_template_path_in_session`), and the template holds every
    /// command the session runs: a host runs one from the bucket only
    /// through `koto session import --trust-template` (koto#1170).
    fn stored_template(&self, id: &str, hash: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if offline(id) {
            return Ok(None);
        }
        let key = self.template_key(id);
        // Callers print the error on stdout.
        let bytes = self
            .get_object_if_present(&key)
            .map_err(|e| anyhow::anyhow!("{}", without_url_userinfo(&format!("{e:#}"))))?
            .with_context(|| format!("the bucket has no {key}"))?;
        let actual = crate::cache::sha256_hex(&bytes);
        anyhow::ensure!(
            actual == hash,
            "{key} hashes to {actual}, but the session records {hash}"
        );
        Ok(Some(bytes))
    }

    /// Read the local state file only: no pull from S3. The decider reads
    /// the log through this while it holds `decider.lock`, so the lock is
    /// never held across a network round trip.
    fn read_events_local(
        &self,
        id: &str,
    ) -> anyhow::Result<(
        crate::engine::types::StateFileHeader,
        Vec<crate::engine::types::Event>,
    )> {
        self.local_guard(id)?;
        let read = self.local.read_events(id)?;
        Ok(read)
    }

    fn read_header(&self, id: &str) -> anyhow::Result<crate::engine::types::StateFileHeader> {
        self.check_not_migrated(id)?;
        self.sync_pull_state(id)?;
        let header = self.local.read_header(id)?;
        Ok(header)
    }

    /// Rewrite the local header, then push the state file through
    /// `sync_push_state`, the same best-effort push `append_event` makes.
    ///
    /// Overridden rather than left to the trait default, which pushes
    /// through `ensure_pushed` (the strict probe built for "push parent
    /// before child mutation" ordering) and turns its error into a warning.
    /// Going through `sync_push_state` keeps a header rewrite on the same
    /// push path, and the same warning, as the event write it follows.
    ///
    /// The risk is accepted, not handled: when the push fails (offline, or
    /// the bucket refuses it) the rewrite stays local and a warning goes to
    /// stderr. The next successful push of this session carries it; until
    /// then, a pull keeps it, since the local file no longer matches what
    /// this host last synced (koto#477). Rebind and anchor adoption take that
    /// risk; a caller that can't follows up with `ensure_pushed`, as the
    /// command-environment adoption does. A push refused as a `session
    /// conflict` is an error, as for an append.
    ///
    /// The rewrite is fenced like an append, and the epoch it leaves is the
    /// one this process has read from then on, so a rebind's own process
    /// isn't fenced off by the epoch it just bumped.
    ///
    /// A deferred rewrite takes the log's append lock before the batch lock,
    /// the order every append takes them in, and rewrites under the lock it
    /// holds. Waiting for the append lock while holding the batch lock would
    /// stall behind an append that holds the append lock and waits for the
    /// batch lock, until the bounded wait gave up.
    fn rewrite_header(
        &self,
        id: &str,
        f: &dyn Fn(crate::engine::types::StateFileHeader) -> crate::engine::types::StateFileHeader,
    ) -> anyhow::Result<()> {
        self.local_guard(id)?;
        self.mark_log_owed(id)?;
        let path = self.local.state_path(id);
        let before = file_stamp(&path);
        // Refused on the way to the rewrite: the header is as it was.
        let refused = |_: &anyhow::Error| take_back_own_write(&self.local.session_dir(id));
        // A rewrite puts a whole new file in the log's place, or fails with
        // the old one there.
        let failed = |e: &anyhow::Error| {
            if crate::engine::persistence::state_log_busy(e).is_some()
                || unchanged_since(&path, before)
            {
                refused(e);
            }
        };
        if self.defers(id) {
            let held = crate::engine::persistence::hold_log_lock(
                &path,
                crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
            )
            .inspect_err(refused)?;
            if let Some((_journal, _lock)) = self.open_batch(id).inspect_err(refused)? {
                crate::engine::claim::rewrite_header_atomically_held(&held, &path, f)
                    .inspect_err(failed)?;
                drop(held);
                return Ok(());
            }
        }
        self.local.rewrite_header(id, f).inspect_err(failed)?;
        discard_owed(self.push_state_after_write(id))
    }

    fn init_state_file(
        &self,
        id: &str,
        header: crate::engine::types::StateFileHeader,
        initial_events: Vec<crate::engine::types::Event>,
    ) -> Result<(), SessionError> {
        // The push's typed failure is discarded: its warnings are printed,
        // and the init has succeeded from the caller's perspective.
        self.init_state_file_pushed(id, header, initial_events)
            .map(|_discarded| ())
    }

    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.local_guard(from)?;
        self.local_guard(to)?;
        // The old name's home, while its local copy still says; the copy
        // keeps that home under the new name, whose header records the same
        // prefix.
        let old_prefix = self.session_prefix(from);
        // Local rename is authoritative; S3 propagation is best-effort.
        self.relocate_noted(from, to)?;

        // A session continuing another one names its new self beside its
        // predecessor before its objects move, and takes the old name's
        // pointer back after.
        let renamed = match self.put_renamed_backref(to) {
            Ok(owed) => owed,
            Err(e) => {
                eprintln!(
                    "warning: cloud sync: the back-reference of '{to}' wasn't written under its \
                     new name, and its relation stays out of the bucket until a later command \
                     writes it: {e:#}"
                );
                None
            }
        };

        // Propagate to S3: copy objects from old prefix to new, then
        // delete the old objects. The local rename stands whatever happens
        // here, since this host's copy is the source of truth; an object
        // that couldn't be read or written under the new name is collected,
        // marked owed on the moved session, and returned, so the caller
        // names it rather than reporting the move done. A delete of an old
        // key that failed only warns: its copy under the new name is there,
        // and nothing is lost.
        let mut not_moved: Vec<(String, String)> = Vec::new();
        let mut backrefs_carried = 0usize;
        match self.bucket.list(old_prefix.clone(), None) {
            Ok(results) => {
                for list in &results {
                    for obj in &list.contents {
                        // Derive the new key by replacing the old session
                        // id segment with the new one.
                        let suffix = match obj.key.strip_prefix(&old_prefix) {
                            Some(s) => s,
                            None => continue,
                        };
                        // The marker stays where it is, as it does through
                        // a cleanup: moving it would lift the refusal from
                        // the name the other hosts know the session by.
                        if is_migration_marker(&old_prefix, &obj.key) {
                            continue;
                        }
                        // A back-reference moves only when its key checks
                        // out, at most 64 of them; any other stays where
                        // it is, never deleted.
                        if crate::session::continues_bucket::in_backref_area(&old_prefix, &obj.key)
                        {
                            let valid = crate::session::continues_bucket::is_backref_key(
                                &old_prefix,
                                &obj.key,
                            )
                            .is_some();
                            if !valid
                                || backrefs_carried
                                    >= crate::session::continues_bucket::MAX_POINTERS
                            {
                                eprintln!(
                                    "warning: cloud sync: {} wasn't carried to '{}'",
                                    obj.key, to
                                );
                                continue;
                            }
                            backrefs_carried += 1;
                        }
                        let new_key = format!("{}{}", self.session_prefix(to), suffix);

                        // Copy old -> new, then delete old.
                        match self.bucket.get_object(&obj.key) {
                            Ok(response) if response.status_code() == 200 => {
                                if let Err(e) = self.put_object(&new_key, response.bytes()) {
                                    eprintln!(
                                        "warning: cloud sync: relocate copy failed for {}: {}",
                                        obj.key,
                                        without_url_userinfo(&format!("{e:#}"))
                                    );
                                    not_moved.push((new_key.clone(), suffix.to_string()));
                                    continue;
                                }
                                if let Err(e) = self.delete_object(&obj.key) {
                                    eprintln!(
                                        "warning: cloud sync: relocate delete failed for {}: {}",
                                        obj.key,
                                        without_url_userinfo(&format!("{e:#}"))
                                    );
                                }
                            }
                            // Listed a moment ago and gone now: nothing to
                            // move.
                            Ok(response) if response.status_code() == 404 => {}
                            Err(e) if is_not_found(&e) => {}
                            Ok(response) => {
                                eprintln!(
                                    "warning: cloud sync: relocate get of {} answered {}",
                                    obj.key,
                                    response.status_code()
                                );
                                not_moved.push((new_key.clone(), suffix.to_string()));
                            }
                            Err(e) => {
                                eprintln!(
                                    "warning: cloud sync: relocate get failed for {}: {}",
                                    obj.key,
                                    without_url_userinfo(&e.to_string())
                                );
                                not_moved.push((new_key.clone(), suffix.to_string()));
                            }
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "warning: cloud sync: relocate list failed for prefix {}: {}",
                    old_prefix,
                    without_url_userinfo(&e.to_string())
                );
                // What the old prefix held is unknown: everything this
                // host holds of the session is owed under the new name.
                not_moved.push((old_prefix.clone(), String::new()));
            }
        }

        // Before the state push below, so the classes it doesn't send stay
        // owed after it and the next flush sends them.
        self.owe_not_moved(from, to, &not_moved);

        // Push the updated local state file to S3 under the new key.
        self.sync_push_state(to);

        if let Some(owed) = renamed {
            let old = crate::session::continues_bucket::pointer_key(
                &owed.pred_prefix,
                &owed.pred,
                &self.prefix,
                from,
            );
            if let Err(e) = self.bucket.delete_object(&old) {
                eprintln!(
                    "warning: cloud sync: the back-reference {old} wasn't taken back; with no \
                     relation behind it, walks read it as stale: {}",
                    without_url_userinfo(&e.to_string())
                );
            }
        }

        if not_moved.is_empty() {
            return Ok(());
        }
        Err(anyhow::Error::new(ObjectsNotMoved {
            session: to.to_string(),
            objects: not_moved.into_iter().map(|(key, _)| key).collect(),
        }))
    }

    fn remote_prefix_free(&self, id: &str) -> anyhow::Result<bool> {
        // The prefix ends in `/`, so `x_r1/` never matches `x_r10/...`.
        let prefix = self.session_prefix(id);
        let results = self.bucket.list(prefix.clone(), None).map_err(|e| {
            anyhow::anyhow!(
                "listing {} failed: {}",
                prefix,
                without_url_userinfo(&e.to_string())
            )
        })?;
        Ok(!results
            .iter()
            .any(|page| page.contents.iter().any(|o| o.key.starts_with(&prefix))))
    }

    fn relocate_checked(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.local_guard(from)?;
        self.local_guard(to)?;
        let old_prefix = self.session_prefix(from);
        // The copy keeps its home under the new name: the moved header
        // records the same prefix.
        let new_prefix = format!("{}/{}/", self.home(from), session_part(to));
        // List before renaming, so a failed listing changes nothing.
        let results = self.bucket.list(old_prefix.clone(), None).map_err(|e| {
            anyhow::anyhow!(
                "listing {} failed: {}",
                old_prefix,
                without_url_userinfo(&e.to_string())
            )
        })?;
        self.relocate_noted(from, to)?;
        // A session continuing another one names its new self beside its
        // predecessor before anything moves in the bucket; the old pointer
        // goes once the move is final ([`SessionBackend::repoint_after_move`]).
        self.put_renamed_backref(to)
            .with_context(|| format!("writing the back-reference of '{to}'"))?;
        // The state log's object name embeds the session name, so it is
        // not copied: the caller pushes it under the new name. The marker
        // stays where it is, as it does through a cleanup. The
        // back-references its successors keep beside it are carried
        // separately, only those that check out.
        let old_state = format!("{}{}", old_prefix, state_file_name(from));
        let mut listed: Vec<(String, u64)> = Vec::new();
        for page in &results {
            for obj in &page.contents {
                let Some(suffix) = obj.key.strip_prefix(&old_prefix) else {
                    continue;
                };
                listed.push((obj.key.clone(), obj.size));
                if obj.key == old_state
                    || is_migration_marker(&old_prefix, &obj.key)
                    || crate::session::continues_bucket::in_backref_area(&old_prefix, &obj.key)
                {
                    continue;
                }
                let bytes = self.fetch_object(&obj.key)?.ok_or_else(|| {
                    anyhow::anyhow!("{} was listed but could not be fetched", obj.key)
                })?;
                self.put_object(&format!("{new_prefix}{suffix}"), &bytes)
                    .with_context(|| format!("copying {} under {}", obj.key, new_prefix))?;
            }
        }
        self.copy_backrefs(from, to, &listed)
            .with_context(|| format!("carrying the back-references of '{from}' to '{to}'"))?;
        Ok(())
    }

    fn relocate_local_only(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.local_guard(from)?;
        self.local_guard(to)?;
        self.relocate_noted(from, to)
    }

    fn delete_remote_checked(&self, id: &str) -> anyhow::Result<()> {
        self.delete_remote_session_checked(id)
    }

    fn bucket_pin(&self, id: &str, local_pin_id: Option<&str>) -> crate::session::pin::BucketPin {
        // No request for a session this process sends none for: its local
        // pin is the one read.
        if offline(id) {
            return crate::session::pin::BucketPin::NotApplicable;
        }
        self.bucket_pin_of(id, local_pin_id)
    }

    fn bucket_removal_facts(
        &self,
        id: &str,
    ) -> Option<crate::session::continues_bucket::BucketRemovalFacts> {
        // No request for a session this process sends none for: a session
        // of another store has nothing in this process's bucket to read.
        if offline(id) {
            return None;
        }
        Some(self.removal_facts(id, true))
    }

    fn as_cloud(&self) -> Option<&CloudBackend> {
        Some(self)
    }

    fn home_of(&self, id: &str) -> Result<Home, Unlocated> {
        self.home_prefix(id)
    }

    fn repoint_after_move(&self, old: &str, new: &str) -> Vec<String> {
        self.finish_backref_move(old, new)
    }

    fn is_migrated_source(&self, id: &str) -> bool {
        // Only the bucket's marker says yes. The local guard refuses, with
        // the same error type, when the local copy at this name is the moved
        // copy of a same-host import, which is the copy that holds the pin;
        // it refuses with a plain error while such an import is pending. Any
        // refusal of it says no. The write-side check then answers from this
        // process's own listing; a failed listing warns and lets it pass,
        // which says no too, so the pin keeps.
        if self.local_guard(id).is_err() {
            return false;
        }
        self.check_not_migrated_to_write(id)
            .is_err_and(|e| e.downcast_ref::<SessionMigrated>().is_some())
    }

    fn lock_state_file(&self, id: &str) -> Result<SessionLock, SessionError> {
        // `flock` is strictly a local, per-host primitive. Cloud
        // instances running on different hosts cannot observe each
        // other's locks; the design's cross-host coordination story
        // relies on "push parent before child mutation" ordering
        // (Decision 12 Q6) rather than on this lock. Here we simply
        // delegate to the local backend so intra-host contention is
        // still serialized cleanly -- e.g., two `koto next` invocations
        // on the same developer machine, or a scheduler tick racing a
        // manual CLI call.
        self.local.lock_state_file(id)
    }

    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError> {
        // Strict variant of the cloud sync: fail fast on any S3 error
        // so callers enforcing "push parent before child mutation" can
        // abort before any child write commits. The plain append_event
        // path still uses the warning-only sync_push_state; only the
        // retry-failed dispatcher (and similar ordering-sensitive call
        // sites) route through this probe.
        self.strict_push_state(id)
            .map_err(|e| SessionError::Other(e.context("strict parent state push failed")))
    }
}

impl CloudBackend {
    /// [`SessionBackend::init_state_file`], returning what the push left
    /// owed: the outer error is the local init's, the inner one the push's
    /// typed failure ([`PushFailure`]), the first of the state's and the
    /// template's, listing everything owed once both were tried.
    ///
    /// Delegates the atomic bundle to [`LocalBackend`], then does a single
    /// S3 PUT that replaces the three pushes the old header+event sequence
    /// required, then the template's.
    ///
    /// NOTE for callers relying on "push parent before child mutation"
    /// ordering: the push runs AFTER the local atomic rename has committed.
    /// A network / S3 failure at that point leaves the local state file
    /// intact (the init has succeeded from the caller's perspective) but
    /// the remote is stale until the next successful push. Downstream
    /// logic that needs remote-visibility guarantees must reconcile
    /// locally-committed state with a best-effort remote sync; this method
    /// does not block on the upload. Each failure is printed as before.
    pub fn init_state_file_pushed(
        &self,
        id: &str,
        header: crate::engine::types::StateFileHeader,
        initial_events: Vec<crate::engine::types::Event>,
    ) -> Result<Result<(), PushFailure>, SessionError> {
        let template_path =
            initial_events.iter().find_map(|e| match &e.payload {
                crate::engine::types::EventPayload::WorkflowInitialized {
                    template_path, ..
                } if !template_path.is_empty() => Some(template_path.clone()),
                _ => None,
            });
        let dir = self.local.session_dir(id);
        // Owed before the local init, so a process stopped before the push
        // leaves them listed. A session already here is a collision the
        // local init refuses, whose objects this init doesn't owe; an id
        // that isn't one is refused there too, before any directory exists.
        // The write itself is noted once the init made it: the log goes in
        // whole or not at all, and an init that lost the name to another one
        // wrote nothing of the session that is there.
        let fresh = crate::session::validate::validate_session_id(id).is_ok()
            && !self.local.state_path(id).exists();
        if fresh {
            std::fs::create_dir_all(&dir)
                .and_then(|()| {
                    owed::mark_for_push(&dir, OwedClass::StateLog).map_err(std::io::Error::other)
                })
                .and_then(|()| match &template_path {
                    Some(_) => owed::mark_for_push(&dir, OwedClass::Template)
                        .map_err(std::io::Error::other),
                    None => Ok(()),
                })
                .map_err(|e| {
                    SessionError::Other(anyhow::anyhow!(
                        "recording session '{}' as owed to the bucket before writing it: {}",
                        id,
                        e
                    ))
                })?;
        }
        if let Err(e) = self.local.init_state_file(id, header, initial_events) {
            // Nothing was written, so nothing is owed.
            if fresh && !self.local.state_path(id).exists() {
                let _ = std::fs::remove_file(dir.join(owed::OWED_RECORD_FILE));
            }
            return Err(e);
        }
        note_own_write(&dir);
        // The session starts here with a record at version 0, so a bucket
        // record ahead of it later is one this host's copy doesn't derive
        // from, a conflict, rather than one a host with no record adopts.
        if fresh && !self.local_version_path(id).exists() {
            if let Err(e) = crate::session::version::get_or_create_machine_id().and_then(|m| {
                crate::session::version::SessionVersion::new(m).save(&self.local_version_path(id))
            }) {
                eprintln!("warning: cloud sync: writing the version record of '{id}': {e:#}");
            }
        }
        let mut failed = None;
        if let Err(e) = self.strict_push_state(id) {
            print_state_push_error(&e);
            failed = PushFailure::of(&e).cloned();
        }
        if let Some(template_path) = template_path {
            if let Err(f) = self.push_template(id, &template_path) {
                failed.get_or_insert(f);
            }
        }
        Ok(match failed {
            None => Ok(()),
            Some(f) => Err(f.with_owed(owed::owed(&dir))),
        })
    }
}

impl CloudBackend {
    /// Write locally (recording `writer` when given), then push the key. A
    /// host-local key is written locally only: it has nothing to push and
    /// joins no batch. The agent writer is refused the reserved `koto/` area
    /// before anything is recorded, written or pushed.
    fn add_as(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: Option<&str>,
    ) -> anyhow::Result<()> {
        if let KeyPush::Failed(e) = self.store_key(session, key, Some((content, writer)))? {
            eprintln!("warning: {e:#}");
        }
        Ok(())
    }

    /// Push the link at `key`, and the log that names it, when
    /// [`crate::session::links::write_link_here`] left it owed: the requests
    /// and the warnings are those of a link written and pushed at once.
    pub(crate) fn push_link(&self, session: &str, key: &str) -> anyhow::Result<()> {
        let owed = sync_stamp::OwedKeys::load(&self.local.session_dir(session))?;
        if !owed.keys.contains_key(key) {
            return Ok(());
        }
        if let KeyPush::Failed(e) = self.store_key(session, key, None)? {
            eprintln!("warning: {e:#}");
        }
        discard_owed(self.push_state_after_write(session))
    }

    /// [`CloudBackend::add_as`] for `koto context add`: an upload the
    /// bucket doesn't confirm is the error, naming the key, rather than a
    /// warning (koto#646). The content stays on this host, owed, out of
    /// the bucket's manifest until a later push uploads it.
    fn add_confirmed_as(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        match self.store_key(session, key, Some((content, Some(writer))))? {
            KeyPush::Failed(e) => Err(anyhow::anyhow!(
                "cloud sync: context key '{}' of session '{}' is stored on this host, but its \
                 upload to the bucket failed and the bucket's manifest leaves it out until a \
                 later push uploads it; run the command again once the bucket answers: {:#}",
                key,
                session,
                e
            )),
            KeyPush::Pushed | KeyPush::Batched | KeyPush::Withheld => Ok(()),
        }
    }

    /// Rename this host's copy, noted as this command's write under both
    /// names: the command may answer for either.
    fn relocate_noted(&self, from: &str, to: &str) -> anyhow::Result<()> {
        note_own_write(&self.local.session_dir(from));
        note_own_write(&self.local.session_dir(to));
        self.local.relocate(from, to)
    }

    /// Mark `key` of `session` owed before a write that pushes at once
    /// ([`CloudBackend::store_key`]): at the hash of `content`, or, for a
    /// push of the copy this host holds (`None`), of that copy. A key with
    /// no copy here has nothing to push and is not marked. The mark is noted
    /// in `marks`. `key` is one the write takes, which the caller checked.
    fn mark_owed_before_write(
        &self,
        session: &str,
        key: &str,
        content: Option<&[u8]>,
        marks: &mut WriteMarks,
    ) -> anyhow::Result<()> {
        let dir = self.local.session_dir(session);
        let hash = match content {
            // The write that follows makes the session's directory when it
            // isn't there yet; the mark goes in it first.
            Some(content) => {
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
                sync_stamp::sha256_hex(content)
            }
            None => match std::fs::read(dir.join("ctx").join(key)) {
                Ok(held) => sync_stamp::sha256_hex(&held),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e).with_context(|| format!("reading context key '{}'", key)),
            },
        };
        let before = sync_stamp::mark_owed_for_push(&dir, key, &hash).with_context(|| {
            format!(
                "recording context key '{}' as owed to the bucket before writing it",
                key
            )
        })?;
        marks.key = Some((hash, before));
        Ok(())
    }

    /// Everything [`CloudBackend::store_key`] records before it writes `key`:
    /// the write counted in the version record, and the key and the manifest
    /// owed. Each is noted in `marks` as it is made.
    fn record_before_write(
        &self,
        session: &str,
        key: &str,
        content: Option<&[u8]>,
        marks: &mut WriteMarks,
    ) -> anyhow::Result<()> {
        self.version_guard_noting(session, marks)?;
        // Owed before it is written (koto#646): until the bucket confirms
        // the object, no manifest koto uploads names the key, whether this
        // process uploads it or another one pushes between this write and
        // the upload, and a process stopped during the upload leaves it
        // owed. The push clears it once the object is confirmed; a mark
        // that can't be written refuses the write.
        if is_pin_record_key(key) {
            return Ok(());
        }
        let not_stored = |e| match content {
            Some(_) => self.local.not_stored(session, key, e),
            None => e,
        };
        self.mark_owed_before_write(session, key, content, marks)
            .map_err(not_stored)?;
        // The manifest that will list the key is owed with it; a key
        // with no copy here, which the mark above skipped, has a
        // manifest that may still need to drop it.
        let dir = self.local.session_dir(session);
        if dir.is_dir() {
            marks.manifest = owed::mark_new(&dir, OwedClass::ContextManifest)
                .with_context(|| {
                    format!(
                        "recording the manifest of '{}' as owed to the bucket before writing \
                         '{}'",
                        session, key
                    )
                })
                .map_err(not_stored)?;
        }
        Ok(())
    }

    /// [`CloudBackend::add_as`], saying how the key went up. With `write`
    /// the key is written locally first; without it the copy this host
    /// holds goes up as it is, as a read's push of a kept copy does. A
    /// failed upload is [`KeyPush::Failed`], since the write stands; a
    /// refusal (a version conflict, a fence) is the error.
    fn store_key(
        &self,
        session: &str,
        key: &str,
        write: Option<(&[u8], Option<&str>)>,
    ) -> anyhow::Result<KeyPush> {
        self.refuse_if_read_only(&format!("storing '{}' in '{}'", key, session))?;
        crate::session::links::check_decision_key(key)?;
        if let Some((_, Some(writer))) = write {
            crate::session::links::check_writer_key(key, writer)?;
        }
        self.check_not_migrated_to_write(session)?;
        if write.is_some() {
            // As the local write checks them, but before a batch names the
            // key or anything is marked owed.
            crate::session::validate::validate_context_key(key)?;
            object_names::check_stored_key(session, key)?;
        }
        let content = write.map(|(content, _)| content);
        // Without `write` the requests below push a copy this host already
        // held. The write notes itself, rather than the marks before it: a
        // host-local key and a batched one are written with no mark.
        let _older = write.is_none().then(push_older_writes);
        let write = || {
            let Some((content, writer)) = write else {
                return Ok(());
            };
            let dir = self.local.session_dir(session);
            note_own_write(&dir);
            match writer {
                Some(w) => self.local.add_with_writer(session, key, content, w),
                None => self.local.add(session, key, content),
            }
            .inspect_err(|e| {
                if e.is::<crate::session::local::ContentNotStored>() || session_id_changed(e) {
                    take_back_own_write(&dir);
                }
            })
        };
        // The command pulled the session before this write, so a fence
        // another host pushed is in the local copy by now.
        self.refuse_if_superseded(session)?;
        if is_host_local_key(key) {
            write()?;
            return Ok(KeyPush::Withheld);
        }

        // Inside a tick on this session, or a write window on it: record the
        // key, then write it, and leave the push to the tick or the window's
        // `koto session flush`. Recorded first, so a write that stops
        // half way is still one the flush looks at. The manifest lock is
        // taken before the batch lock, the order every context write takes
        // them in, and the local write runs under it. A session with no
        // local directory opens no batch, so it takes no lock here either.
        if self.defers(session) && self.local.session_dir(session).is_dir() {
            let batched = self.local.with_manifest_lock(session, || {
                let Some((journal, lock)) = self.open_batch(session)? else {
                    return Ok(false);
                };
                let line = journal
                    .record(
                        &lock,
                        &batch::Op::Add {
                            key: key.to_string(),
                        },
                    )
                    .map_err(|e| self.local.not_stored(session, key, e))?;
                if let Err(e) = write() {
                    // The flush would send the older copy here, over one
                    // another host may have put there since.
                    if e.is::<crate::session::local::ContentNotStored>() {
                        journal.take_back(&lock, line);
                    }
                    return Err(e);
                }
                Ok(true)
            })?;
            if batched {
                return Ok(KeyPush::Batched);
            }
        }
        self.settle_batch(session)?;
        // The version lock is held from the check to the version PUT, so
        // another command on this host can't move the record in between.
        // The check runs before the write: a conflict refuses it with
        // nothing written, and a bucket whose record can't be read keeps
        // the write here with nothing sent.
        let _version_lock = self.lock_version(session)?;
        // Refused here as the write would refuse it, so no key that isn't
        // one is ever recorded, nor read back by a later push.
        crate::session::validate::validate_context_key(key)?;
        object_names::check_stored_key(session, key)?;
        let mut marks = WriteMarks::default();
        let written = self
            .record_before_write(session, key, content, &mut marks)
            .and_then(|()| write());
        if let Err(e) = written {
            // Nothing of the write is here, so nothing of it is owed. Any
            // other failure can have left the new content in place, which
            // the marks then stand for, or found another session's directory
            // under the name, whose records aren't this write's to change.
            if e.is::<crate::session::local::ContentNotStored>() {
                self.take_back_marks(session, key, &marks);
            }
            return Err(e);
        }

        // The bucket's version couldn't be read, or an earlier push of this
        // command failed: the key stays here, owed, and nothing is sent.
        if crate::session::store_context::push_given_up(session) {
            self.forget_remote_manifest(session);
            return Ok(KeyPush::Withheld);
        }

        let home = self.home(session);
        let withheld = sync::withheld_keys(&self.local, &home, session);
        let pushed = if is_pin_record_key(key) || withheld.iter().any(|w| w == key) {
            // A withheld key stays owed: once it may go up, the push that
            // sends it, or the next push of any key, uploads its object
            // before a manifest names it.
            KeyPush::Withheld
        } else {
            match sync::try_push_context_key(
                &self.local,
                &self.bucket,
                &home,
                session,
                key,
                &withheld,
            ) {
                Ok(()) => {
                    self.manifest_cache.invalidate();
                    KeyPush::Pushed
                }
                Err(e) => KeyPush::Failed(e),
            }
        };
        if matches!(pushed, KeyPush::Pushed) {
            // The push's settle recorded the manifest it read back, ETag
            // included (koto#838); only the probe's listing is out of date.
            self.forget_probe(session);
        } else {
            self.forget_remote_manifest(session);
        }

        // The record is marked synced only once the bucket confirmed the
        // key. After a failed upload it stays unsynced and owed with the
        // key, for the push that sends the key to confirm. A failed PUT of
        // the record itself is noted for the command, which reports it.
        if let KeyPush::Failed(_) = pushed {
            if let Err(e) =
                owed::mark_for_push(&self.local.session_dir(session), OwedClass::VersionRecord)
            {
                eprintln!("warning: cloud sync: {:#}", e);
            }
        } else {
            let _ = self.finalize_version_after_push(session);
        }

        Ok(pushed)
    }

    /// Put `key` in the session's home, which holds an older copy than the
    /// one a read kept ([`sync::Pull::LocalNewer`]), or none
    /// ([`sync::Pull::LocalOnly`], `lacking`). A session that takes its home
    /// from its anchor finds an older copy under the new directory's prefix
    /// after a rebind (koto#520). The copy this host holds goes up through
    /// the write path as it is, so the home's object and manifest name it;
    /// a version conflict is the write's error, so the read reports it
    /// rather than answering from either copy. The difference is reported on
    /// stderr once the push has run, saying whether it went up (koto#524),
    /// never resolved silently. A backend that never writes keeps the local
    /// copy and says so, and so does a read of a session its successor
    /// fenced, since the push would be a write the fence refuses and reads
    /// of a fenced session keep working.
    fn push_kept_key(&self, session: &str, key: &str, lacking: bool) -> anyhow::Result<()> {
        let kept = format!(
            "kept this host's copy of context key '{}' in session '{}': {}",
            key,
            session,
            if lacking {
                "the session's home lacks it"
            } else {
                "the bucket's copy under the session's home is older"
            }
        );
        if self.probes.read_only {
            eprintln!("warning: {kept}, and this command never writes");
            return Ok(());
        }
        if let Err(e) = self.refuse_if_superseded(session) {
            if crate::engine::persistence::session_superseded(&e).is_none() {
                return Err(e);
            }
            eprintln!("warning: {kept}, and the session is superseded, so nothing is pushed");
            return Ok(());
        }
        match self.store_key(session, key, None) {
            Ok(KeyPush::Pushed) => eprintln!("warning: {kept}; pushed this host's copy there"),
            Ok(KeyPush::Batched) => eprintln!(
                "warning: {kept}; this host's copy goes up with the session's pending writes"
            ),
            Ok(KeyPush::Withheld) => {
                eprintln!("warning: {kept}; this host's copy stays out of the bucket for now")
            }
            Ok(KeyPush::Failed(e)) => {
                eprintln!("warning: {kept}; pushing this host's copy failed: {e:#}")
            }
            Err(e) => {
                eprintln!("warning: {kept}; pushing this host's copy failed: {e:#}");
                return Err(e);
            }
        }
        Ok(())
    }

    /// Mark owed, on the copy `to` a rename of `from` left, each object
    /// the rename couldn't move (`(new key, suffix under the session
    /// prefix)`; an empty suffix stands for a listing that failed, after
    /// which everything is owed). The next push of `to` (`koto session
    /// flush`) sends each from this host's copy. The state object isn't
    /// marked here: the rename pushes it under the new name itself, and a
    /// failure there marks it.
    fn owe_not_moved(&self, from: &str, to: &str, not_moved: &[(String, String)]) {
        if not_moved.is_empty() {
            return;
        }
        let dir = self.local.session_dir(to);
        let ctx_dir = dir.join("ctx");
        let owe_key = |key: &str| -> anyhow::Result<()> {
            if is_host_local_key(key) {
                return Ok(());
            }
            match object_names::listed_path(to, &ctx_dir, key) {
                Ok(path) => {
                    if let Ok(bytes) = std::fs::read(path) {
                        sync_stamp::mark_owed(&dir, key, &sync_stamp::sha256_hex(&bytes))?;
                    }
                }
                // The rename is done; the other objects are still owed.
                Err(e) => eprintln!("warning: cloud sync: {e}"),
            }
            owed::mark(&dir, OwedClass::ContextManifest)
        };
        let old_state = state_file_name(from);
        for (_, suffix) in not_moved {
            let marked = if suffix.is_empty() {
                let keys: Vec<String> = self
                    .local
                    .read_manifest(to)
                    .map(|m| m.keys.into_keys().collect())
                    .unwrap_or_default();
                keys.iter()
                    .try_for_each(|key| owe_key(key))
                    .and_then(|()| owed::mark(&dir, OwedClass::Template))
                    .and_then(|()| owed::mark(&dir, OwedClass::ContextManifest))
                    .and_then(|()| owed::mark(&dir, OwedClass::VersionRecord))
            } else if *suffix == old_state {
                Ok(())
            } else if suffix == "ctx/manifest.json" {
                owed::mark(&dir, OwedClass::ContextManifest)
            } else if let Some(key) = suffix.strip_prefix("ctx/") {
                owe_key(key)
            } else if suffix == TEMPLATE_OBJECT {
                owed::mark(&dir, OwedClass::Template)
            } else if suffix == "version.json" {
                owed::mark(&dir, OwedClass::VersionRecord)
            } else {
                // A summary, a pointer or a pin record: optional, named in
                // the returned list only.
                Ok(())
            };
            if let Err(e) = marked {
                eprintln!(
                    "warning: cloud sync: recording what '{to}' owes the bucket failed: {e:#}"
                );
            }
        }
    }
}

/// What [`CloudBackend::begin_logged`] did before an append.
struct BegunAppend {
    /// The batch the append goes into, with its lock, when it goes into one.
    batch: Option<(Journal, BatchLock)>,
    /// The mark that says the log is owed, when this append made it.
    made: Option<u64>,
}

/// What a context write recorded on this host before it wrote, so that
/// [`CloudBackend::take_back_marks`] can undo it when the write fails. What
/// was there before the write isn't in it: that stays.
#[derive(Debug, Default)]
struct WriteMarks {
    /// The version record as it was read, `None` when there was none, and
    /// as it was saved with this write counted.
    version: Option<(
        Option<crate::session::version::SessionVersion>,
        crate::session::version::SessionVersion,
    )>,
    /// The mark on the version record, when it wasn't owed already.
    version_record: Option<u64>,
    /// The hash the key was marked owed at, and the one it was owed at
    /// before.
    key: Option<(String, Option<String>)>,
    /// The mark on the context manifest, when it wasn't owed already.
    manifest: Option<u64>,
}

/// How a context key this host holds went to the session's home
/// ([`CloudBackend::store_key`]).
enum KeyPush {
    /// The bucket took the key and the manifest.
    Pushed,
    /// The key joined the open batch, which the tick or `koto session
    /// flush` pushes.
    Batched,
    /// The key stays out of the bucket: host-local, a pin record, or a
    /// continues relation not yet confirmed.
    Withheld,
    /// The upload failed; the local copy stands.
    Failed(anyhow::Error),
}

impl CloudBackend {
    /// [`ContextStore::get`] that never writes to the bucket: a key whose
    /// copy here is newer than the bucket's, or that the bucket lacks, is
    /// read from here and left as it is, where `get` would push it.
    /// `koto session origin` reads link bodies through this, since a read
    /// verb that writes nothing must not repair the bucket as it reads. It
    /// still pulls a newer remote copy into this host's mirror, as every
    /// read does.
    pub fn get_without_push(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.get_keyed(session, key, false)
    }

    /// Whether the bucket answered for `session`'s context keys, so a read can
    /// tell a key that isn't there from one it couldn't ask about: `false`
    /// when this host's copy may stand in, because no request is sent for the
    /// session, it has no home, or its listing failed. A listing that shows a
    /// manifest which can't be read is an error. For a session of another
    /// workspace the read of its log before this has already failed when the
    /// bucket can't be asked.
    ///
    /// It asks what [`ContextStore::list_keys`] asks. When the bucket answered,
    /// the answers are kept and a `list_keys` right after it sends nothing
    /// more; after a failed listing it still asks for the manifest.
    pub(crate) fn keys_answered(&self, session: &str) -> anyhow::Result<bool> {
        self.check_not_migrated(session)?;
        if offline(session) || self.home_prefix(session).is_err() {
            return Ok(false);
        }
        self.prime_manifest(session);
        // An empty manifest is kept when the listing shows none.
        if self.manifest_cache.get(session).is_some() {
            return Ok(true);
        }
        if self.probe(session).is_err() {
            return Ok(false);
        }
        let key = self.manifest_key(session);
        anyhow::ensure!(
            sync::fetch_remote_manifest(&self.bucket, &key, session, &self.manifest_cache)
                .is_some(),
            "cloud sync: the bucket lists a context manifest for session '{session}' but reading \
             it failed, so links it holds may be missing here; run the command again"
        );
        Ok(true)
    }

    /// The body of [`ContextStore::get`]; `push_kept` says whether a key
    /// this host holds a newer copy of, or the bucket lacks, is pushed.
    fn get_keyed(&self, session: &str, key: &str, push_kept: bool) -> anyhow::Result<Vec<u8>> {
        self.check_not_migrated(session)?;
        // A key an open batch wrote is read as the batch left it, and a
        // host-local key only ever lives here.
        if is_host_local_key(key) || self.batch_wrote(session, key) {
            return self.local.get(session, key);
        }
        // A session with no home is read as this host holds it, never pulled
        // from this directory's prefix (koto#457).
        let Ok(home) = self.home_prefix(session) else {
            return self.local.get(session, key);
        };
        // A home that isn't this directory's own is read strictly: a bucket
        // whose listing fails is an error, not the local copy.
        if !home.own_workspace {
            self.probe(session)?;
        }
        // Pull from remote if a newer version exists. A pull that wrote the
        // local store is logged as a `sync` write -- before the read the
        // caller is about to log, which it produced. From anything but the
        // session's own tick, `append_event` spools it beside the read
        // instead, so only this host's mirror of the key changes.
        self.prime_manifest(session);
        // What the session's listing said of a manifest the priming couldn't
        // fetch: one it showed fails the pull rather than reading a local
        // copy the bucket may have moved past (koto#457), and none at all is
        // a home that lacks every key (koto#524). The listing is the one the
        // priming made, so this asks the bucket nothing.
        let listing = if self.manifest_cache.get(session).is_some() {
            sync::Listing::Shows
        } else {
            match self.probe(session) {
                Ok(probe) if probe.manifest_etag.is_some() => sync::Listing::Shows,
                Ok(_) => sync::Listing::Lacks,
                Err(_) => sync::Listing::Unknown,
            }
        };
        let pulled = sync::pull_context_if_newer(
            &self.local,
            &self.bucket,
            &self.home(session),
            session,
            key,
            &self.manifest_cache,
            listing,
            &|| self.check_context_pull(session),
        )?;
        match pulled {
            sync::Pull::Wrote => {
                if let Some(meta) = self.local.meta(session, key) {
                    crate::session::context_log::append_to_session_best_effort(
                        self,
                        session,
                        &crate::session::context_log::added_event_from_meta(
                            key,
                            &meta,
                            crate::session::context_log::WRITER_SYNC,
                        ),
                    );
                }
            }
            sync::Pull::LocalNewer if push_kept => self.push_kept_key(session, key, false)?,
            sync::Pull::LocalOnly if push_kept => self.push_kept_key(session, key, true)?,
            sync::Pull::LocalNewer | sync::Pull::LocalOnly | sync::Pull::Unchanged => {}
        }
        self.local.get(session, key)
    }
}

/// Every method but `get_local`, which sends no request at all, asks
/// [`CloudBackend::check_not_migrated`] first, so a session imported
/// elsewhere neither reads nor writes its keys here: the
/// methods that return a `Result` refuse with `SessionMigrated`, while
/// `ctx_exists` answers false and `meta` none, having no room for a
/// reason. The answer is cached per session, so a command that touches
/// many keys pays for it once.
impl ContextStore for CloudBackend {
    fn add(&self, session: &str, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.add_as(session, key, content, None)
    }

    fn add_with_writer(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        self.add_as(session, key, content, Some(writer))
    }

    fn add_confirmed(
        &self,
        session: &str,
        key: &str,
        content: &[u8],
        writer: &str,
    ) -> anyhow::Result<()> {
        self.add_confirmed_as(session, key, content, writer)
    }

    /// The local metadata, or for a key only the remote store has, the
    /// remote manifest's.
    ///
    /// A migrated session has no metadata to give: `None`.
    fn meta(&self, session: &str, key: &str) -> Option<crate::session::context::KeyMeta> {
        if self.check_not_migrated(session).is_err() {
            return None;
        }
        if let Some(meta) = self.local.meta(session, key) {
            return Some(meta);
        }
        if !crate::session::context_log::loggable_key(key) || is_host_local_key(key) {
            return None;
        }
        if self.batch_wrote(session, key) {
            return None;
        }
        // A session with no home has no manifest here to merge (koto#457).
        if self.home_prefix(session).is_err() {
            return None;
        }
        self.prime_manifest(session);
        sync::remote_key_meta(
            &self.bucket,
            &self.home(session),
            session,
            key,
            &self.manifest_cache,
        )
    }

    fn get(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.get_keyed(session, key, true)
    }

    fn get_local(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.local.get(session, key)
    }

    /// A migrated session holds no key here: `false`. Callers that must
    /// tell the operator why ask [`CloudBackend::check_not_migrated`].
    fn ctx_exists(&self, session: &str, key: &str) -> bool {
        if self.check_not_migrated(session).is_err() {
            return false;
        }
        if self.local.ctx_exists(session, key) {
            return true;
        }
        if is_host_local_key(key) || self.batch_wrote(session, key) {
            return false;
        }
        // A session with no home has no manifest here to merge (koto#457).
        if self.home_prefix(session).is_err() {
            return false;
        }
        // Fall back to checking remote manifest.
        self.prime_manifest(session);
        sync::remote_key_exists(
            &self.bucket,
            &self.home(session),
            session,
            key,
            &self.manifest_cache,
        )
        .unwrap_or(false)
    }

    fn remove(&self, session: &str, key: &str) -> anyhow::Result<()> {
        self.refuse_if_read_only(&format!("removing '{}' from '{}'", key, session))?;
        self.check_not_migrated_to_write(session)?;
        // As the local removal checks them, but before a batch names the key
        // or anything is marked owed.
        crate::session::links::check_decision_key(key)?;
        crate::session::validate::validate_context_key(key)?;
        let dir = self.local.session_dir(session);
        let content = dir.join("ctx").join(key);
        let held_before = content.exists();
        // The content goes first, so a removal that failed with it still
        // here changed nothing.
        let removed_nothing =
            |e: &anyhow::Error| session_id_changed(e) || (held_before && content.exists());
        // A removal that marks nothing owed notes itself.
        let remove_noted = || {
            note_own_write(&dir);
            self.local.remove(session, key).inspect_err(|e| {
                if removed_nothing(e) {
                    take_back_own_write(&dir);
                }
            })
        };
        if is_host_local_key(key) {
            return remove_noted();
        }
        // A copy this host writes again later is one the home never had.
        crate::session::sync_stamp::forget_synced(&self.local.session_dir(session), key);
        // A removed key owes the bucket nothing, once it is gone here. Kept
        // owed when the record can't be changed, a later push drops it,
        // finding no copy here.
        let forget_owed = || {
            if let Err(e) = sync_stamp::forget_owed(&self.local.session_dir(session), key) {
                eprintln!("warning: cloud sync: {:#}", e);
            }
        };
        // The manifest lock before the batch lock, the order every context
        // write takes them in, and the local removal runs under it. Taken
        // whenever the session's directory exists, ctx directory or not: the
        // local removal looks for ctx/ again, and one that another process's
        // deferred add created in between would have it wait on the manifest
        // lock, which that add holds, while holding the batch lock the add
        // waits on. Taking it creates ctx/ and its manifest.lock in a session
        // that had neither. A session with no directory opens no batch (the
        // batch lock has nowhere to go), so its removal isn't deferred and
        // goes the undeferred way below, which holds no batch lock while it
        // removes locally; store_key's deferred write makes the same check.
        if self.defers(session) && self.local.session_dir(session).is_dir() {
            let batched = self.local.with_manifest_lock(session, || {
                let Some((journal, lock)) = self.open_batch(session)? else {
                    return Ok(false);
                };
                journal.record(
                    &lock,
                    &batch::Op::Remove {
                        key: key.to_string(),
                    },
                )?;
                remove_noted()?;
                forget_owed();
                Ok(true)
            })?;
            if batched {
                return Ok(());
            }
        }
        self.settle_batch(session)?;
        self.note_removal_in_open_batch(session, key)?;
        // Checked before the local removal, under the version lock held to
        // the version PUT, as a context add's write is.
        let _version_lock = self.lock_version(session)?;
        self.version_guard(session)?;
        let held_locally = self.local.ctx_exists(session, key);
        // The manifest that drops the key is owed before the key leaves
        // this host, as an add's is before its write: a process stopped
        // between the removal and the manifest's upload leaves it listed,
        // so a later push sends it rather than finding every key synced. A
        // mark that can't be written refuses the removal.
        let owed_before = owed::pending(&dir, OwedClass::ContextManifest);
        let noted = dir.is_dir();
        if noted {
            owed::mark(&dir, OwedClass::ContextManifest).with_context(|| {
                format!(
                    "recording the manifest of '{}' as owed to the bucket before removing '{}'",
                    session, key
                )
            })?;
        }
        let marked = owed::pending(&dir, OwedClass::ContextManifest);
        self.local.remove(session, key).inspect_err(|e| {
            // The manifest stays marked, which costs a push.
            if noted && removed_nothing(e) {
                take_back_own_write(&dir);
            }
        })?;
        forget_owed();
        if crate::session::store_context::push_given_up(session) {
            // Kept here: the manifest that drops the key is owed, and a
            // later push sends it.
            return Ok(());
        }

        // A key neither copy has leaves nothing to delete or to drop from
        // the manifest: the removal is a no-op, as it is locally, and costs
        // the one manifest read that says so. A manifest that can't be read
        // goes the long way round. The mark this removal made is taken back;
        // one an earlier command left stays.
        if !held_locally
            && sync::remote_key_exists(
                &self.bucket,
                &self.home(session),
                session,
                key,
                &self.manifest_cache,
            ) == Some(false)
        {
            if owed_before.is_none() {
                owed::confirm(&dir, OwedClass::ContextManifest, marked);
            }
            if noted {
                take_back_own_write(&dir);
            }
            return Ok(());
        }

        let confirmed = sync::delete_context_key(
            &self.local,
            &self.bucket,
            &self.home(session),
            session,
            key,
            &self.manifest_cache,
        );
        self.forget_remote_manifest(session);

        // The record is marked synced only once the bucket confirmed the
        // manifest that drops the key, as an add's is only once its key is
        // confirmed: after a failed upload it stays unsynced and owed, for
        // the push that sends the manifest to confirm.
        if confirmed {
            let _ = self.finalize_version_after_push(session);
        } else if let Err(e) =
            owed::mark(&self.local.session_dir(session), OwedClass::VersionRecord)
        {
            eprintln!("warning: cloud sync: {:#}", e);
        }

        Ok(())
    }

    fn list_keys(&self, session: &str, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        self.check_not_migrated(session)?;
        let mut keys = self.local.list_keys(session, prefix)?;
        let pending = self.pending_keys(session).unwrap_or_default();
        // A session with no home has no manifest here to merge (koto#457).
        let Ok(home) = self.home_prefix(session) else {
            keys.sort();
            return Ok(keys);
        };
        // Merge in remote-only keys, leaving out those an open batch
        // removed here.
        self.prime_manifest(session);
        let remote = sync::remote_list_keys(
            &self.bucket,
            &home.prefix,
            session,
            prefix,
            &self.manifest_cache,
        );
        // A home that isn't this directory's own is read strictly: a
        // listing that fails, or a manifest it shows that can't be fetched,
        // is an error rather than the local keys alone.
        if remote.is_none() && !home.own_workspace && self.probe(session)?.manifest_etag.is_some() {
            anyhow::bail!(
                "cloud sync: the bucket lists a context manifest for session '{}' under prefix \
                 {} but fetching it failed, so the local list may be stale; run the command \
                 again",
                session,
                home.prefix
            );
        }
        for k in remote.into_iter().flatten() {
            if !keys.contains(&k) && !pending.removed.contains(&k) {
                keys.push(k);
            }
        }
        keys.sort();
        Ok(keys)
    }
}

// ---------------------------------------------------------------------------
// Import: `koto session import <name> --from <workspace-path>`
// ---------------------------------------------------------------------------

/// Why `koto session import` stopped, as the code it prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportErrorCode {
    /// The backend is local: there is no remote copy to read.
    RequiresCloud,
    /// The source workspace's prefix holds no state file for the session.
    SourceNotFound,
    /// The source already carries a migration marker.
    SourceMigrated,
    /// The source is a child session, which isn't imported on its own.
    SourceIsChild,
    /// The source is an anchor's close session (`kind: "anchor-close"`),
    /// which records a close on its own host and is never imported.
    SourceIsAnchorClose,
    /// The name is taken on this machine or under this workspace's prefix.
    NameTaken,
    /// This machine's template cache has no usable compiled template with
    /// the session's hash.
    TemplateUnavailable,
    /// A source object couldn't be read, or failed validation.
    SourceUnreadable,
    /// A source context key couldn't be fetched because the bucket didn't
    /// answer: a dropped connection, a timeout, a throttle or a 5xx, still
    /// failing after retries. A retry after a backoff can clear it, and
    /// the keys fetched before it are kept for the re-run.
    SourceUnreachable,
    /// Building the imported session here, pushing it under this
    /// workspace's prefix or moving it into place failed, or something the
    /// import needs on this side couldn't be read: this machine's id, the
    /// listing that checks this workspace's prefix for the name, or the
    /// manifest of a target an earlier run left here. A failure while
    /// staging, pushing or moving removes the staging directory and takes
    /// back what the run pushed; the others come before anything is
    /// written, so there is nothing to take back.
    PushFailed,
    /// The imported session is in place and pushed, but the marker on the
    /// source couldn't be written.
    Unmarked,
    /// A same-host import found another process holding the source's lock.
    SourceRunning,
    /// The source's host holds writes the bucket lacks: a same-host import
    /// found the source's local copy ahead of the bucket, or any import
    /// found the source's batch-open marker.
    SourceUnpushed,
    /// A same-host import found a local session naming the source as its
    /// parent.
    SourceHasChildren,
    /// A re-run found the copy already built, holding a continues relation
    /// that names another session than the source. Nothing was changed.
    RelationConflict,
    /// The source's log records a background run no tick has settled: it
    /// may still be running on the source's host, holding a pool slot.
    BackgroundRunInFlight,
    /// The source's log holds a `session_superseded` line: a later session
    /// took it over (a supersede or a replace), so its history lives on
    /// there and a copy would be a second claim to it.
    SourceSuperseded,
    /// A `koto session replace` attempt record beside the source names its
    /// current seq: a replace of it may be about to seal it.
    SourceReplacing,
}

impl ImportErrorCode {
    /// The code as printed in the error object.
    pub fn as_str(self) -> &'static str {
        match self {
            ImportErrorCode::RequiresCloud => "import_requires_cloud",
            ImportErrorCode::SourceNotFound => "import_source_not_found",
            ImportErrorCode::SourceMigrated => "import_source_migrated",
            ImportErrorCode::SourceIsChild => "import_source_is_child",
            ImportErrorCode::SourceIsAnchorClose => "import_source_is_anchor_close",
            ImportErrorCode::NameTaken => "import_name_taken",
            ImportErrorCode::TemplateUnavailable => "import_template_unavailable",
            ImportErrorCode::SourceUnreadable => "import_source_unreadable",
            ImportErrorCode::SourceUnreachable => "import_source_unreachable",
            ImportErrorCode::PushFailed => "import_push_failed",
            ImportErrorCode::Unmarked => "import_unmarked",
            ImportErrorCode::SourceRunning => "import_source_running",
            ImportErrorCode::BackgroundRunInFlight => "background_run_in_flight",
            ImportErrorCode::SourceSuperseded => "import_source_superseded",
            ImportErrorCode::SourceReplacing => "import_source_replacing",
            ImportErrorCode::SourceUnpushed => "import_source_unpushed",
            ImportErrorCode::SourceHasChildren => "import_source_has_children",
            ImportErrorCode::RelationConflict => "relation_conflict",
        }
    }

    /// 2 for a refusal the caller acts on (pick another name, compile the
    /// template, import from the right workspace), 1 for a failure.
    pub fn exit_code(self) -> i32 {
        match self {
            ImportErrorCode::RequiresCloud
            | ImportErrorCode::SourceNotFound
            | ImportErrorCode::SourceMigrated
            | ImportErrorCode::SourceIsChild
            | ImportErrorCode::SourceIsAnchorClose
            | ImportErrorCode::NameTaken
            | ImportErrorCode::TemplateUnavailable
            | ImportErrorCode::SourceRunning
            | ImportErrorCode::SourceUnpushed
            | ImportErrorCode::SourceHasChildren
            | ImportErrorCode::RelationConflict
            | ImportErrorCode::BackgroundRunInFlight
            | ImportErrorCode::SourceSuperseded
            | ImportErrorCode::SourceReplacing => 2,
            ImportErrorCode::SourceUnreadable
            | ImportErrorCode::SourceUnreachable
            | ImportErrorCode::PushFailed
            | ImportErrorCode::Unmarked => 1,
        }
    }
}

/// An import refusal or failure: a code and a message for the operator.
#[derive(Debug)]
pub struct ImportError {
    pub code: ImportErrorCode,
    pub message: String,
}

impl ImportError {
    pub fn new(code: ImportErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: without_url_userinfo(&message.into()),
        }
    }
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ImportError {}

/// Where an import took the session's compiled template from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateOrigin {
    /// This machine's template cache, which `koto template compile` fills.
    LocalCache,
    /// The source's `template.json` in the bucket, under `--trust-template`.
    Bucket,
    /// None: a re-run that found the target already built took no
    /// template, and the one in the target's directory is unchanged.
    Unchanged,
}

impl TemplateOrigin {
    /// The value of the import output's `template` field.
    pub fn as_str(self) -> &'static str {
        match self {
            TemplateOrigin::LocalCache => "local-cache",
            TemplateOrigin::Bucket => "bucket",
            TemplateOrigin::Unchanged => "unchanged",
        }
    }
}

/// What `koto session import` was asked to do.
#[derive(Debug, Clone, Copy)]
pub struct ImportRequest<'a> {
    /// The session's name in the source workspace.
    pub name: &'a str,
    /// The name it gets here: `--as`, else `name`.
    pub target: &'a str,
    /// The source workspace, as `--from` gave it.
    pub from: &'a Path,
    /// The canonical current directory, which anchors the new session.
    pub anchor: &'a Path,
    /// `--trust-template`: take the compiled template from the bucket.
    pub trust_template: bool,
    /// `--as` was given. A same-host takeover of the source's own copy runs
    /// only without it; with it the import behaves as it always has.
    pub explicit_as: bool,
    /// The importing command's `KOTO_ANCHOR`: the anchor a held-by link
    /// whose anchor isn't open here is rewritten to (Decision 6 of
    /// DESIGN-session-retention.md). `None`, or a name that is no anchor
    /// here, drops such a link instead.
    pub importer_anchor: Option<&'a str>,
}

/// What a completed import did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The new local session's name.
    pub name: String,
    /// The source workspace, as recorded in the `session_imported` event.
    pub from_workspace: String,
    /// The source session's name.
    pub from_session: String,
    /// How many context keys came across.
    pub keys: usize,
    /// Where the compiled template came from.
    pub template: TemplateOrigin,
}

/// The source's state log, parsed for validation but kept as text so its
/// events are carried byte for byte.
struct SourceLog {
    header: crate::engine::types::StateFileHeader,
    /// Every event line, verbatim, without its line terminator.
    event_lines: Vec<String>,
    /// The last event's `seq`.
    last_seq: u64,
}

/// Parse and check a source state file.
///
/// Refuses (with the reason) a log this build can't carry intact: not
/// UTF-8, no header, a `schema_version` other than 1, an event line that
/// doesn't parse, or a gap in the sequence numbers. Blank lines are
/// dropped. The `template_hash` is checked by the caller, after it has
/// refused a child session, whose hash may legitimately be empty.
///
/// The marker prune reads both a migrated source's log and its target's
/// with it too, so "reads to the end" means the same there as here; the
/// name and [`SourceLog`] say "source" because the import came first.
fn parse_source_log(bytes: &[u8]) -> Result<SourceLog, String> {
    use crate::engine::types::{Event, StateFileHeader};

    let text = std::str::from_utf8(bytes).map_err(|_| "the state file is not UTF-8".to_string())?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines.next().ok_or("the state file is empty")?;
    let header: StateFileHeader = serde_json::from_str(header_line)
        .map_err(|e| format!("the state file's header doesn't parse: {}", e))?;
    if header.schema_version != 1 {
        return Err(format!(
            "the state file has schema_version {}; this koto reads version 1",
            header.schema_version
        ));
    }
    let mut event_lines = Vec::new();
    let mut last_seq = 0;
    for (i, line) in lines.enumerate() {
        let event: Event = serde_json::from_str(line)
            .map_err(|e| format!("event {} doesn't parse: {}", i + 1, e))?;
        if event.seq != last_seq + 1 {
            return Err(format!(
                "event {} has seq {}, expected {}",
                i + 1,
                event.seq,
                last_seq + 1
            ));
        }
        last_seq = event.seq;
        event_lines.push(line.to_string());
    }
    Ok(SourceLog {
        header,
        event_lines,
        last_seq,
    })
}

/// The successor a source log's `session_superseded` line names, the last
/// one when there are several; `None` when it holds none. A line that
/// doesn't parse is the log check's to report, not this one's.
fn superseded_by(event_lines: &[String]) -> Option<String> {
    event_lines.iter().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v.get("type")?.as_str()? != "session_superseded" {
            return None;
        }
        let by = v
            .get("payload")
            .and_then(|p| p.get("by"))
            .and_then(|b| b.as_str());
        Some(by.unwrap_or("another session").to_string())
    })
}

/// The refusal for a source whose log names a successor.
fn source_superseded(name: &str, workspace: &str, by: &str) -> ImportError {
    ImportError::new(
        ImportErrorCode::SourceSuperseded,
        format!(
            "session '{}' in workspace {} was superseded by '{}', which holds its history now, so \
             it isn't imported; import '{}' instead",
            name, workspace, by, by
        ),
    )
}

/// The marker an import writes beside the source session.
#[derive(serde::Serialize)]
struct MigrationMarker<'a> {
    schema: u32,
    target: MarkerTarget<'a>,
    machine_id: &'a str,
    migrated_at: String,
}

#[derive(serde::Serialize)]
struct MarkerTarget<'a> {
    session: &'a str,
    session_id: &'a str,
    workspace: String,
    prefix: &'a str,
}

/// The source session an import reads: where its objects are and its
/// parsed log.
struct ImportSource {
    /// The session's name in the source workspace.
    name: String,
    /// The source workspace, canonical when it resolves here.
    workspace: String,
    /// `<source prefix>/<name>/`, the source session's key prefix.
    session: String,
    /// The source workspace's prefix alone.
    prefix: String,
    log: SourceLog,
    /// The source's marker, when it names this workspace's prefix and the
    /// import's target: an earlier run of this import may have written it
    /// and then been told the PUT failed.
    own_marker: Option<Vec<u8>>,
}

impl ImportSource {
    /// The id of a background run the source's log records as started and
    /// never settled by `background_finished`.
    fn unsettled_run(&self) -> Option<String> {
        let events: Vec<crate::engine::types::Event> = self
            .log
            .event_lines
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        crate::engine::types::unsettled_background_run(&events)
    }

    /// The bucket key of `rest` under the source session.
    fn key(&self, rest: &str) -> String {
        format!("{}{}", self.session, rest)
    }

    /// The refusal for a source object that couldn't be read or failed
    /// validation.
    fn unreadable(&self, what: &str, e: &dyn std::fmt::Display) -> ImportError {
        unreadable_source(&self.name, &self.workspace, what, e)
    }

    /// The relation a copy with session id `holder_session_id` holds,
    /// naming this source (R5).
    fn relation<'a>(
        &'a self,
        holder_session_id: &'a str,
    ) -> crate::session::import_links::ImportRelation<'a> {
        crate::session::import_links::ImportRelation {
            source: &self.name,
            source_session_id: &self.log.header.session_id,
            source_workspace: &self.workspace,
            source_prefix: &self.prefix,
            holder_session_id,
        }
    }
}

fn unreadable_source(
    name: &str,
    workspace: &str,
    what: &str,
    e: &dyn std::fmt::Display,
) -> ImportError {
    ImportError::new(
        ImportErrorCode::SourceUnreadable,
        format!(
            "could not read {} of session '{}' from workspace {}: {}",
            what, name, workspace, e
        ),
    )
}

/// The refusal for a source that already carries another import's marker.
fn already_migrated(name: &str, workspace: &str, marker: &[u8]) -> ImportError {
    let migrated = migrated_from_marker(name, marker);
    ImportError::new(
        ImportErrorCode::SourceMigrated,
        format!(
            "session '{}' in workspace {} was already migrated to '{}' in {}",
            name, workspace, migrated.target, migrated.workspace
        ),
    )
}

/// What already holds the import's target name.
enum ExistingTarget {
    /// Nothing, or only an earlier run of this same import that pushed the
    /// target but never moved it into place here (it stopped between the
    /// push and the rename). Either way the import runs in full, writing
    /// over any such copy key for key.
    Free,
    /// An earlier run of this same import, complete on this machine
    /// (it stopped at `import_unmarked`). Only the marker is missing.
    Local {
        /// The `session_id` that run gave the target.
        session_id: String,
    },
}

/// The `session_imported` event a log ends its imports with, and the
/// header's `session_id`: enough to tell whether a log is an earlier run of
/// a given import.
struct ImportedAs {
    session_id: String,
    from_workspace: String,
    from_session: String,
    from_session_id: String,
}

impl ImportedAs {
    /// Read from a state log's bytes; `None` when the log doesn't parse or
    /// records no import.
    fn read(bytes: &[u8]) -> Option<Self> {
        use crate::engine::types::{Event, EventPayload, StateFileHeader};

        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: StateFileHeader = serde_json::from_str(lines.next()?).ok()?;
        let mut last = None;
        for line in lines {
            if let Ok(Event {
                payload:
                    EventPayload::SessionImported {
                        from_workspace,
                        from_session,
                        from_session_id,
                        ..
                    },
                ..
            }) = serde_json::from_str::<Event>(line)
            {
                last = Some((from_workspace, from_session, from_session_id));
            }
        }
        let (from_workspace, from_session, from_session_id) = last?;
        Some(ImportedAs {
            session_id: header.session_id,
            from_workspace,
            from_session,
            from_session_id,
        })
    }

    /// Whether this log's latest import is of `source`. Workspace, name and
    /// session id must all agree: a log written before koto recorded
    /// session ids has an empty one, which alone would match any other.
    fn is_of(&self, source: &ImportSource) -> bool {
        self.from_workspace == source.workspace
            && self.from_session == source.name
            && self.from_session_id == source.log.header.session_id
    }
}

/// The directory an import builds its target in, inside the session store.
/// Removed when dropped, unless it was moved into place.
///
/// A process killed mid-import can leave one behind as
/// `<sessions>/.import-<target>-<random>/`. Nothing reads it and no
/// session is named like it (a session name starts with a letter), so it
/// is safe to delete by hand.
struct Staging {
    dir: PathBuf,
    moved: bool,
}

/// What [`CloudBackend::local_guard`] last answered for a name, and the
/// state file it read.
type LocalCheck = (Option<(u64, u64)>, Option<SessionMigrated>);

/// One kept answer of [`CloudBackend::home_prefix`]: the identity of the
/// state file it was read from, and the home.
type KnownHome = ((u64, u64), Home);

/// The device and inode of `path`, or `None` when it can't be read or the
/// platform has none.
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.moved {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The context keys an import has fetched and checked, kept in
/// `.import-fetched-<target>` while it runs. Removed when dropped unless
/// `for_rerun` says the bucket couldn't be reached, so a refusal a re-run
/// can't finish leaves nothing behind. A failure to remove them costs only
/// disk: a later run checks every kept key against its manifest first.
struct KeptFetches {
    dir: PathBuf,
    for_rerun: bool,
}

impl Drop for KeptFetches {
    fn drop(&mut self) {
        if !self.for_rerun {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Create the directory `path`, mode 0700, failing when anything is
/// already there: not recursive, so the directory is the caller's alone.
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[path = "cloud_takeover.rs"]
mod takeover;

#[path = "cloud_workspace_read.rs"]
pub mod workspace_read;

#[path = "cloud_continues.rs"]
mod continues;

#[path = "cloud_fleet.rs"]
mod fleet;
pub(crate) use fleet::LocalFirst;

#[path = "cloud_chain.rs"]
mod chain;

#[cfg(test)]
#[path = "cloud_push_tests.rs"]
mod push_tests;

#[cfg(test)]
#[path = "../../tests/support/refused_addr.rs"]
pub(crate) mod refused_addr;

#[path = "cloud_supersede.rs"]
mod supersede;

#[path = "cloud_replace.rs"]
mod replace;

#[path = "cloud_follow.rs"]
mod follow;
pub use follow::{
    follow_refused, live_place, note_named, refusal_in as follow_refusal_in, FollowRefused,
};
pub(crate) use replace::{ListedObject, PutIf, SWAP_NOTE};
pub(crate) use supersede::{
    check_fence_names, BucketReadFailed, CarryEntry, CarrySourceError, CloudFence, PulledState,
};

impl CloudBackend {
    /// Import session `req.name` from the workspace at `req.from` into this
    /// workspace as `req.target`, anchored at `req.anchor`.
    ///
    /// Reads and checks the source's remote objects; builds the target in
    /// a staging directory inside the session store, with the source's
    /// events plus a `session_imported` event, its context keys and
    /// manifest verbatim, the compiled template, and the relation
    /// `koto/links/continues/<source>` naming the source (any relation the
    /// source held is left behind); writes the relation's back-reference
    /// beside the source; pushes the copy under this workspace's prefix;
    /// renames it into place; and only then writes `migrated.json` beside
    /// the source. A failure before the rename removes the staging
    /// directory, exactly the objects this run pushed and the
    /// back-reference, so no marker is ever left naming a copy that didn't
    /// reach the bucket. Besides the marker and the back-reference, the
    /// import never writes any object under the source's prefix.
    ///
    /// Rollback ends at the rename: once the target is in place, the
    /// marker step never takes anything back, whatever it reports.
    ///
    /// A re-run of an import that stopped at `import_unmarked` writes only
    /// the marker; one whose target reached the bucket but not this
    /// machine builds and pushes it again. A re-run that finds the copy
    /// complete here adds the relation when the copy holds none (a copy an
    /// earlier release built), and refuses `relation_conflict`, changing
    /// nothing, when it holds one naming another session.
    ///
    /// It is defined for a stopped source: no process advancing the
    /// session, and its last write on the remote. Nothing here can tell a
    /// source that is still moving.
    pub fn import_session(&self, req: &ImportRequest<'_>) -> Result<ImportOutcome, ImportError> {
        let source = self.read_import_source(req)?;
        let outcome = |keys: usize, template: TemplateOrigin| ImportOutcome {
            name: req.target.to_string(),
            from_workspace: source.workspace.clone(),
            from_session: source.name.clone(),
            keys,
            template,
        };

        // The source is marked for this very target: an earlier run's
        // marker PUT landed though it reported a failure. With that run's
        // target here, the import is already complete; nothing is written.
        if let Some(marker) = &source.own_marker {
            // A same-host takeover that marked the source but stopped before
            // the exchange: the source's own copy still holds the name.
            // Finish it with the session id the marker recorded.
            if self.is_takeover(req, &source) {
                let session_id = marker_target_field(marker, "session_id");
                return self.takeover(req, &source, Some(&session_id));
            }
            return match self.local_import_of(req.target, &source) {
                Some(session_id) if session_id == marker_target_field(marker, "session_id") => {
                    // A takeover that stopped after the exchange leaves its
                    // `.takeover-<name>` to journal and delete.
                    if std::fs::symlink_metadata(takeover_dir(self.local.base_dir(), req.target))
                        .is_ok()
                    {
                        self.finish_takeover(req.target, &source, None);
                    }
                    self.settle_relation(req.target, &source)?;
                    Ok(outcome(
                        self.local_key_count(req.target)?,
                        TemplateOrigin::Unchanged,
                    ))
                }
                _ => {
                    let local = self.local.session_dir(req.target);
                    let (what, hint) = if local.exists() {
                        (
                            "the session here is a different one".to_string(),
                            format!(
                                "the conflict is the local session at {}: import again under \
                                 --as <new-name>, or remove that session if it is not wanted",
                                local.display()
                            ),
                        )
                    } else {
                        (
                            "that session is missing here".to_string(),
                            format!(
                                "remove '{}' from this workspace's prefix in the bucket, or \
                                 import again under --as <new-name>",
                                req.target
                            ),
                        )
                    };
                    Err(ImportError::new(
                        ImportErrorCode::SourceMigrated,
                        format!(
                            "session '{}' in workspace {} carries this import's own marker, \
                             naming '{}' in this workspace, but {}; {}",
                            source.name, source.workspace, req.target, what, hint
                        ),
                    ))
                }
            };
        }

        // A new import of a session whose background run hasn't been
        // settled would carry a log that says the run is going, to a host
        // that can't read it (PRD R24). The source's own host settles it on
        // its next tick, or `koto cancel` there stops it. The log decides,
        // not the run's locks: those live on the source's host, which this
        // one usually can't probe. A source whose host is gone for good
        // stays refused until its log is settled there; no import guesses
        // that a run it can't see has ended.
        if let Some(run_id) = source.unsettled_run() {
            return Err(ImportError::new(
                ImportErrorCode::BackgroundRunInFlight,
                format!(
                    "session '{}' in workspace {} has background run '{}' in flight, by its \
                     log; tick it on its own host once the run has ended (or cancel it there), \
                     then import again",
                    source.name, source.workspace, run_id
                ),
            ));
        }

        if self.is_takeover(req, &source) {
            return self.takeover(req, &source, None);
        }

        let (session_id, machine_id, keys, template_origin) =
            match self.existing_target(req, &source)? {
                ExistingTarget::Local { session_id } => {
                    // The relation goes in before the marker, as on a
                    // first run.
                    self.settle_relation(req.target, &source)?;
                    (
                        session_id,
                        import_machine_id()?,
                        self.local_key_count(req.target)?,
                        TemplateOrigin::Unchanged,
                    )
                }
                ExistingTarget::Free => {
                    // The manifest first: it refuses a close session as a
                    // source before the template is looked for.
                    let manifest = self.read_source_manifest(&source)?;
                    let template = self.import_template(req, &source)?;
                    let machine_id = import_machine_id()?;
                    // The path index's lock, shared, until the copy is in
                    // place: a rebuild can't replace the index between the
                    // rows the settlement appends and the move they describe.
                    let _index = crate::session::path_index::hold_shared(self.local.base_dir());
                    let (mut staging, session_id, manifest) =
                        self.stage_import(req, &source, &template, manifest, &machine_id, None)?;
                    // The back-reference first, so no copy holding the
                    // relation ever reaches the bucket without it; a push
                    // or a move that fails takes it back.
                    let owed =
                        self.put_import_backref(req.target, &staging.dir, &source, &session_id)?;
                    let pushed = self
                        .push_staged(req.target, &staging.dir, &source, &manifest)
                        .inspect_err(|_| self.take_back_backref(&owed))?;
                    self.move_into_place(req.target, &mut staging, &pushed)
                        .inspect_err(|_| self.take_back_backref(&owed))?;
                    // The session is in place: journal it as a new run, with
                    // the state its carried log leaves it in. This comes
                    // before the marker, since a marker failure leaves the
                    // imported session where it is, and a retry that adopts
                    // it takes the `Local` branch above and journals nothing
                    // further. A rollback never reaches here.
                    if let Ok((header, events)) = self.local.read_events(req.target) {
                        let current = crate::engine::persistence::derive_state_from_log(&events);
                        crate::telemetry::imported(
                            self.local.journal_root(),
                            &self.local,
                            req.target,
                            &header,
                            current.as_deref(),
                            &source.log.header.session_id,
                        );
                    }
                    let origin = if req.trust_template {
                        TemplateOrigin::Bucket
                    } else {
                        TemplateOrigin::LocalCache
                    };
                    (session_id, machine_id, carried_key_count(&manifest), origin)
                }
            };

        self.mark_source(req, &source, &session_id, &machine_id)?;
        Ok(outcome(keys, template_origin))
    }

    /// PUT the back-reference the copy staged at `staged` (session id
    /// `session_id`, to be named `target` here) owes beside the source, and
    /// record it as confirmed in the staged directory, so the copy's first
    /// push carries its relation. Runs before anything of the copy is
    /// pushed; a PUT the bucket doesn't confirm refuses `import_push_failed`
    /// with nothing written.
    fn put_import_backref(
        &self,
        target: &str,
        staged: &Path,
        source: &ImportSource,
        session_id: &str,
    ) -> Result<crate::session::continues_bucket::OwedPointer, ImportError> {
        let failed = |e: &dyn std::fmt::Display| {
            ImportError::new(
                ImportErrorCode::PushFailed,
                format!(
                    "could not write the back-reference beside session '{}' in workspace {} \
                     that the copy's relation needs; nothing was pushed: {}",
                    source.name, source.workspace, e
                ),
            )
        };
        let owed = self.pointer_for(target, &source.prefix, &source.name, session_id);
        self.put_backref(&owed)
            .map_err(|e| failed(&format!("{e:#}")))?;
        if let Err(e) = crate::session::continues_bucket::mark_confirmed(staged, &owed.key) {
            self.take_back_backref(&owed);
            return Err(failed(&e));
        }
        Ok(owed)
    }

    /// Delete the back-reference an import wrote before its copy failed to
    /// reach the bucket, best-effort: one left behind names a holder with no
    /// relation, which every walk reads as stale.
    fn take_back_backref(&self, owed: &crate::session::continues_bucket::OwedPointer) {
        if let Err(e) = self.delete_object(&owed.key) {
            eprintln!(
                "warning: cloud sync: failed to remove the back-reference {} after a failed \
                 import; with no relation behind it, walks read it as stale: {}",
                owed.key, e
            );
        }
    }

    /// On a re-run that found the copy `target` complete here: add the
    /// relation naming `source` when the copy holds none, back-reference
    /// first, as `koto init --continues --supersede` records one. A copy that
    /// already holds it is left alone. A copy holding a relation naming
    /// another session refuses `relation_conflict`, and nothing is written.
    fn settle_relation(&self, target: &str, source: &ImportSource) -> Result<(), ImportError> {
        use crate::session::links::{self, ContinuesHints, LinkBody, LinkHints};
        use ImportErrorCode::*;

        let failed = |e: &dyn std::fmt::Display| {
            ImportError::new(
                PushFailed,
                format!(
                    "the copy '{}' is in place, but the relation naming session '{}' from {} \
                     could not be recorded in it: {}; run the same import again to record it",
                    target, source.name, source.workspace, e
                ),
            )
        };
        let held =
            links::continues_of(&self.local, target).map_err(|e| failed(&format!("{e:#}")))?;
        // A relation under the source's name counts as this one unless its
        // body records another session id or another prefix.
        let names_source = |pred: &str| {
            if pred != source.name {
                return false;
            }
            let key = links::link_key(links::LinkKind::Continues, pred);
            let Ok(bytes) = std::fs::read(self.local.session_dir(target).join("ctx").join(&key))
            else {
                return true;
            };
            let Ok(body) = serde_json::from_slice::<LinkBody>(&bytes) else {
                return true;
            };
            let sid = &source.log.header.session_id;
            let same_id = match &body.session_id {
                Some(id) if !id.is_empty() && !sid.is_empty() => id == sid,
                _ => true,
            };
            let same_prefix = body.prefix.value().is_none_or(|p| p == source.prefix);
            same_id && same_prefix
        };
        if held.iter().any(|p| names_source(p)) {
            return Ok(());
        }
        if let Some(other) = held.first() {
            return Err(ImportError::new(
                RelationConflict,
                format!(
                    "the copy '{}' here already continues '{}', not session '{}' from {}, and a \
                     session continues at most one predecessor; nothing was changed",
                    target, other, source.name, source.workspace
                ),
            ));
        }

        let holder_id = self
            .local
            .read_header(target)
            .map(|h| h.session_id)
            .map_err(|e| failed(&format!("{e:#}")))?;
        if holder_id.is_empty() {
            return Err(failed(
                &"the copy's header records no session id, which its back-reference needs",
            ));
        }
        let hints = ContinuesHints {
            peer: LinkHints {
                session_id: Some(source.log.header.session_id.clone()).filter(|id| !id.is_empty()),
                workspace: Some(source.workspace.clone()),
            },
            prefix: Some(source.prefix.clone()),
            holder_session_id: Some(holder_id.clone()),
            holder_prefix: Some(self.prefix.clone()),
        };
        let owed = self.pointer_for(target, &source.prefix, &source.name, &holder_id);
        self.record_continues_with_pointer(target, &owed, || {
            links::write_continues(self, target, &source.name, &hints)
        })
        .map(|_| ())
        .map_err(|e| failed(&format!("{e:#}")))
    }

    /// The `session_id` of the local session `target` when its log is an
    /// import of `source`.
    fn local_import_of(&self, target: &str, source: &ImportSource) -> Option<String> {
        let bytes =
            std::fs::read(self.local.session_dir(target).join(state_file_name(target))).ok()?;
        let imported = ImportedAs::read(&bytes)?;
        imported.is_of(source).then_some(imported.session_id)
    }

    /// How many keys the local session `target`'s manifest lists, leaving
    /// out the host-local ones the import never carries, so a re-run reports
    /// what the first run did. A manifest that can't be read fails the
    /// import rather than reporting none.
    fn local_key_count(&self, target: &str) -> Result<usize, ImportError> {
        self.local
            .read_manifest(target)
            .map(|mut m| {
                m.drop_host_local();
                carried_key_count(&m)
            })
            .map_err(|e| {
                ImportError::new(
                    ImportErrorCode::PushFailed,
                    format!(
                        "could not read the context manifest of the imported session '{}': {:#}",
                        target, e
                    ),
                )
            })
    }

    /// Read and check the source: refuse a marked one, then fetch its state
    /// file and parse all of it before anything is written.
    fn read_import_source(&self, req: &ImportRequest<'_>) -> Result<ImportSource, ImportError> {
        use ImportErrorCode::*;

        let name = req.name;
        let source_prefix = crate::session::local::prefix_for_workspace(req.from)
            .map_err(|e| ImportError::new(SourceNotFound, format!("--from: {}", e)))?;
        let workspace = std::fs::canonicalize(req.from)
            .unwrap_or_else(|_| req.from.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let session = format!("{}/{}/", source_prefix, session_part(name));

        // A source already marked was imported before. A marker naming this
        // workspace's prefix and this import's target may be this import's
        // own; that is settled once the source's log is read.
        let marker = self
            .get_object_if_present(&format!("{}{}", session, MIGRATED_MARKER))
            .map_err(|e| unreadable_source(name, &workspace, "the migration marker", &e))?;
        let own_marker = match &marker {
            None => None,
            Some(bytes) => {
                if marker_target_field(bytes, "prefix") != self.prefix
                    || marker_target_field(bytes, "session") != req.target
                {
                    return Err(already_migrated(name, &workspace, bytes));
                }
                Some(bytes.clone())
            }
        };

        // A batch the source's host hasn't flushed: its copy in the bucket
        // lacks writes the host holds, and an import would carry the copy
        // without them and mark the source, silently. It refuses rather than
        // flushes: the writes are in a journal on the source's host, out of
        // reach from here. A source this import already marked is past that
        // point.
        if own_marker.is_none()
            && self
                .object_listed(&format!("{}{}", session, BATCH_MARKER))
                .map_err(|e| unreadable_source(name, &workspace, "the batch-open marker", &e))?
        {
            return Err(ImportError::new(
                SourceUnpushed,
                format!(
                    "session '{}' in workspace {} has writes its host hasn't pushed to the \
                     bucket yet (a `koto next` stopped before it pushed them); run any koto \
                     command on the session in that workspace, such as `koto status {}`, to \
                     push them, then import again",
                    name, workspace, name
                ),
            ));
        }

        let state_bytes = self
            .get_object_if_present(&format!("{}{}", session, state_file_name(name)))
            .map_err(|e| unreadable_source(name, &workspace, "the state file", &e))?;
        let state_bytes = match (state_bytes, &marker) {
            (Some(bytes), _) => bytes,
            (None, Some(bytes)) => return Err(already_migrated(name, &workspace, bytes)),
            (None, None) => {
                return Err(ImportError::new(
                    SourceNotFound,
                    format!(
                        "workspace {} has no session '{}' in the bucket; pass the source \
                         workspace's absolute path as it is on the host that created the session",
                        workspace, name
                    ),
                ))
            }
        };
        let log = parse_source_log(&state_bytes)
            .map_err(|e| unreadable_source(name, &workspace, "the state file", &e))?;
        if let Some(parent) = &log.header.parent_workflow {
            return Err(ImportError::new(
                SourceIsChild,
                format!(
                    "session '{}' is a child of '{}'; a child session is not imported on its own",
                    name, parent
                ),
            ));
        }
        if let Some(by) = superseded_by(&log.event_lines) {
            return Err(source_superseded(name, &workspace, &by));
        }
        if let Some(record) = self
            .replace_attempt_at(&session, log.last_seq)
            .map_err(|e| unreadable_source(name, &workspace, "the replace attempt records", &e))?
        {
            return Err(ImportError::new(
                SourceReplacing,
                format!(
                    "session '{}' in workspace {} has a replace attempt at its current seq ({}): \
                     `koto session replace` may be about to seal it, so it isn't imported. Let \
                     the replace finish, or remove the record once nothing runs it",
                    name, workspace, record
                ),
            ));
        }
        // The hash becomes a file name, so it must be one.
        if !crate::engine::persistence::is_template_hash(&log.header.template_hash) {
            return Err(unreadable_source(
                name,
                &workspace,
                "the state file",
                &"its header's template_hash is not 64 lowercase hex digits",
            ));
        }
        Ok(ImportSource {
            name: name.to_string(),
            workspace,
            session,
            prefix: source_prefix,
            log,
            own_marker,
        })
    }

    /// The key of a replace attempt record beside the source session at
    /// `session` (`<session>replace/<id>.json`) whose cut is `seq`, the
    /// source's current seq; `None` when there is none. A record that can't
    /// be read or parsed counts, since it may be one: the import is refused
    /// rather than racing a replace.
    fn replace_attempt_at(&self, session: &str, seq: u64) -> anyhow::Result<Option<String>> {
        let area = format!("{session}replace/");
        let pages = self.bucket.list(area.clone(), None).map_err(|e| {
            BucketRequestFailed::error(&e, format!("listing {} failed: {}", area, e))
        })?;
        for key in pages
            .iter()
            .flat_map(|p| p.contents.iter())
            .map(|o| o.key.as_str())
        {
            if !key.ends_with(".json") {
                continue;
            }
            // A record removed since the listing is no attempt.
            let Some(bytes) = self.fetch_object(key)? else {
                continue;
            };
            let at = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.get("through_seq").and_then(serde_json::Value::as_u64));
            if at.is_some_and(|at| at != seq) {
                continue;
            }
            return Ok(Some(key.to_string()));
        }
        Ok(None)
    }

    /// Whether the target name is free, here and under this workspace's
    /// prefix. A session holding it is an earlier run of this import when
    /// the latest `session_imported` event in its log names this source;
    /// anything else holding it refuses `import_name_taken`.
    fn existing_target(
        &self,
        req: &ImportRequest<'_>,
        source: &ImportSource,
    ) -> Result<ExistingTarget, ImportError> {
        use ImportErrorCode::*;

        let target = req.target;
        let taken = |place: &str| {
            ImportError::new(
                NameTaken,
                format!(
                    "{} already has a session named '{}', and it is not an import of session \
                     '{}' from {}; pass --as <new-name> to import it under another name",
                    place, target, source.name, source.workspace
                ),
            )
        };

        let dir = self.local.session_dir(target);
        if dir.exists() {
            return match std::fs::read(dir.join(state_file_name(target)))
                .ok()
                .and_then(|bytes| ImportedAs::read(&bytes))
            {
                Some(imported) if imported.is_of(source) => Ok(ExistingTarget::Local {
                    session_id: imported.session_id,
                }),
                _ => Err(taken("this machine")),
            };
        }

        self.remote_name_free(req, source)?;
        Ok(ExistingTarget::Free)
    }

    /// Whether this workspace's prefix in the bucket leaves the target name
    /// free: nothing there, or only an earlier run of this same import.
    /// Anything else refuses `import_name_taken`.
    fn remote_name_free(
        &self,
        req: &ImportRequest<'_>,
        source: &ImportSource,
    ) -> Result<(), ImportError> {
        use ImportErrorCode::*;

        let target = req.target;
        let taken = |place: &str| {
            ImportError::new(
                NameTaken,
                format!(
                    "{} already has a session named '{}', and it is not an import of session \
                     '{}' from {}; pass --as <new-name> to import it under another name",
                    place, target, source.name, source.workspace
                ),
            )
        };
        let key = self.own_state_key(target);
        let could_not_check = |e: &dyn std::fmt::Display| {
            ImportError::new(
                PushFailed,
                format!(
                    "could not check this workspace's prefix for a session named '{}': {}",
                    target, e
                ),
            )
        };
        match self.object_listed(&key) {
            Ok(false) => Ok(()),
            Ok(true) => match self.fetch_object(&key) {
                Ok(bytes) => match bytes.as_deref().and_then(ImportedAs::read) {
                    Some(imported) if imported.is_of(source) => Ok(()),
                    _ => Err(taken("this workspace's prefix in the bucket")),
                },
                Err(e) => Err(could_not_check(&e)),
            },
            Err(e) => Err(could_not_check(&e)),
        }
    }

    /// The compiled template, checked against the header's `template_hash`
    /// and parsed: from this machine's cache, or under `--trust-template`
    /// from the source's `template.json`. Without the flag the bucket's
    /// copy is never fetched.
    fn import_template(
        &self,
        req: &ImportRequest<'_>,
        source: &ImportSource,
    ) -> Result<Vec<u8>, ImportError> {
        use ImportErrorCode::*;

        let hash = &source.log.header.template_hash;
        let usable = |bytes: Vec<u8>| -> Result<Vec<u8>, String> {
            let actual = crate::cache::sha256_hex(&bytes);
            if &actual != hash {
                return Err(format!("its contents hash to {}", actual));
            }
            serde_json::from_slice::<crate::template::types::CompiledTemplate>(&bytes)
                .map_err(|e| format!("it doesn't parse as a compiled template: {}", e))?;
            Ok(bytes)
        };

        if req.trust_template {
            let key = source.key(TEMPLATE_OBJECT);
            let bytes = self
                .get_object_if_present(&key)
                .map_err(|e| source.unreadable("the compiled template", &e))?;
            return bytes
                .ok_or_else(|| "the source has none in the bucket".to_string())
                .and_then(usable)
                .map_err(|why| {
                    ImportError::new(
                        TemplateUnavailable,
                        format!(
                            "the source's {} can't be used as the compiled template with hash \
                             {}: {}; import without --trust-template after running \
                             `koto template compile` here on the session's template",
                            TEMPLATE_OBJECT, hash, why
                        ),
                    )
                });
        }

        let template_file = crate::cache::cache_dir().join(format!("{}.json", hash));
        let cached = std::fs::read(&template_file)
            .map_err(|_| "it is not there".to_string())
            .and_then(usable);
        // An anchor's template is embedded in koto and never reaches the
        // cache: this build's copy serves when its hash is the anchor's.
        let cached = match cached {
            Err(why)
                if source.log.header.session_kind()
                    == crate::engine::types::SessionKind::Anchor =>
            {
                crate::session::anchor::compiled_anchor_template()
                    .map_err(|e| e.to_string())
                    .and_then(usable)
                    .map_err(|_| why)
            }
            other => other,
        };
        cached.map_err(|why| {
            let source_file = source
                .log
                .header
                .template_source_file
                .as_deref()
                .map(|f| format!(" ({})", f))
                .unwrap_or_default();
            ImportError::new(
                TemplateUnavailable,
                format!(
                    "this machine has no usable compiled template with hash {} at {}: {}; \
                         run `koto template compile` here on the session's template{} from a \
                         checkout that matches it, then import again",
                    hash,
                    template_file.display(),
                    why,
                    source_file
                ),
            )
        })
    }

    /// The source's context manifest without the keys the import leaves
    /// behind, with every key name checked before any key is fetched.
    ///
    /// It refuses a source whose header has `kind: "anchor-close"`: a close
    /// session records a close on its own host, and a copy elsewhere could
    /// only close an anchor early. The bucket is untrusted for the reserved
    /// area, so besides the host-local keys it drops the observed marker,
    /// any close record, every `koto/links/closes/*` link and any
    /// `koto/imported-from` (see [`crate::session::import_links`]).
    fn read_source_manifest(
        &self,
        source: &ImportSource,
    ) -> Result<crate::session::context::Manifest, ImportError> {
        use crate::session::context::Manifest;
        use crate::session::validate::validate_context_key;

        if source.log.header.session_kind() == crate::engine::types::SessionKind::AnchorClose {
            return Err(ImportError::new(
                ImportErrorCode::SourceIsAnchorClose,
                format!(
                    "session '{}' in workspace {} is an anchor's close session (its header has \
                     kind \"anchor-close\"); a close session records a close on its own host and \
                     is never imported",
                    source.name, source.workspace
                ),
            ));
        }
        let bytes = self
            .get_object_if_present(&source.key("ctx/manifest.json"))
            .map_err(|e| source.unreadable("the context manifest", &e))?;
        let mut manifest: Manifest = match &bytes {
            Some(bytes) => serde_json::from_slice(bytes)
                .map_err(|e| source.unreadable("the context manifest", &e))?,
            None => Manifest::default(),
        };
        // An older koto listed host-local keys, often without their
        // objects. They describe the source's host, so the import leaves
        // them behind and the new session resolves its own.
        manifest.drop_host_local();
        // A manifest another writer replaced can lack keys the state log
        // says were added (koto#838): a copy made from it would come up
        // short with no word, so the read fails naming them.
        let added = sync::keys_the_log_adds(source.log.event_lines.iter().map(String::as_str));
        let lacking: Vec<String> = added
            .into_iter()
            .filter(|key| !manifest.keys.contains_key(key))
            .collect();
        if !lacking.is_empty() {
            return Err(source.unreadable(
                "the context manifest",
                &format!(
                    "it lacks {}, which the state log records as added; the source's next sync \
                     puts them back, so import again after it",
                    lacking.join(", ")
                ),
            ));
        }
        // The pin and its release record are objects of their own, carried
        // by `stage_import` from what the bucket holds, whatever the
        // manifest says of them.
        manifest.drop_pin_records();
        crate::session::import_links::drop_from_manifest(&mut manifest);
        for key in manifest.keys.keys() {
            validate_context_key(key)
                .and_then(|()| object_names::check_stored_key(&source.name, key))
                .map_err(|e| source.unreadable(&format!("context key {:?}", key), &e))?;
        }
        Ok(manifest)
    }

    /// Build the target in `<sessions>/.import-<target>-<random>/`, created
    /// exclusively with mode 0700: the state log, the context keys (each
    /// checked against the manifest), the manifest, the compiled template
    /// and a fresh version record. Returns the staging directory, removed
    /// when dropped, the target's new `session_id`, and the manifest the
    /// copy holds.
    ///
    /// After every key is checked against the source's manifest and before
    /// the staged manifest is written, the copy's reserved area is settled
    /// (see [`crate::session::import_links`]): each link body is validated,
    /// the `koto/links/held-by/*` links are kept, rewritten to
    /// `req.importer_anchor` or dropped, and `koto/imported-from` is
    /// written. The manifest is then serialised from what the copy holds, so
    /// the push and any later verification see the changed keys.
    ///
    /// A source with no manifest gets an empty one, so every imported
    /// session has a `ctx/` manifest.
    fn stage_import(
        &self,
        req: &ImportRequest<'_>,
        source: &ImportSource,
        template: &[u8],
        mut manifest: crate::session::context::Manifest,
        machine_id: &str,
        into: Option<(&Path, Option<&str>)>,
    ) -> Result<(Staging, String, crate::session::context::Manifest), ImportError> {
        use crate::engine::types::{
            generate_session_id, now_iso8601, Event, EventPayload, SessionOrigin,
        };
        use ImportErrorCode::*;

        let target = req.target;
        let write_failed = |what: &Path, e: &dyn std::fmt::Display| {
            ImportError::new(
                PushFailed,
                format!("could not write {}: {}", what.display(), e),
            )
        };

        let base = self.local.base_dir();
        crate::session::local::ensure_koto_root(base)
            .and_then(|()| std::fs::create_dir_all(base).map_err(anyhow::Error::from))
            .map_err(|e| write_failed(base, &e))?;
        // A same-host takeover passes its own staging directory, which it
        // renames to `.takeover-<name>` once complete, and may reuse the
        // session id its marker already names; every other import stages in
        // a fresh `.import-<target>-<random>` with a new id.
        let dir = match into {
            Some((dir, _)) => dir.to_path_buf(),
            None => base.join(format!(".import-{}-{}", target, generate_session_id())),
        };
        create_private_dir(&dir).map_err(|e| write_failed(&dir, &e))?;
        let staging = Staging { dir, moved: false };
        let dir = staging.dir.as_path();

        // Context keys. The manifest says each exists, so each is one GET
        // with no listing first, asked again while the bucket fails
        // transiently and sent FLUSH_PARALLELISM at a time. Each key whose
        // size and hash match the manifest is kept in
        // `.import-fetched-<target>` as it lands, and a run reuses every
        // kept key that still matches, so a re-run after a failed read
        // fetches only what's left.
        let ctx_dir = dir.join("ctx");
        std::fs::create_dir_all(&ctx_dir).map_err(|e| write_failed(&ctx_dir, &e))?;
        let fetched_dir = self.fetched_dir(target);
        if !fetched_dir.is_dir() {
            create_private_dir(&fetched_dir).map_err(|e| write_failed(&fetched_dir, &e))?;
        }
        // The kept keys outlive this call only when the bucket couldn't be
        // reached, the one refusal a re-run can finish. Any other way out
        // removes them: a missing or corrupt object refuses the re-run too,
        // and once every key is copied into staging they aren't needed.
        let mut kept = KeptFetches {
            dir: fetched_dir.clone(),
            for_rerun: false,
        };
        let matches = |bytes: &[u8], size: u64, hash: &str| {
            bytes.len() as u64 == size && crate::cache::sha256_hex(bytes) == hash
        };
        let missing: Vec<(&String, u64, &str)> = manifest
            .keys
            .iter()
            .map(|(key, meta)| (key, meta.size, meta.hash.as_str()))
            .filter(|(key, size, hash)| {
                !std::fs::read(fetched_dir.join(key))
                    .is_ok_and(|bytes| matches(&bytes, *size, hash))
            })
            .collect();
        let keep = |path: &Path, bytes: &[u8]| -> Result<(), ImportError> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| write_failed(parent, &e))?;
            }
            std::fs::write(path, bytes).map_err(|e| write_failed(path, &e))
        };
        let total = manifest.keys.len();
        let mut held = total - missing.len();
        for chunk in missing.chunks(FLUSH_PARALLELISM) {
            let results = each_in_parallel(chunk, |(key, _, _)| {
                Ok(self.fetch_object_retrying(&source.key(&format!("ctx/{}", key))))
            });
            let mut failure = None;
            for ((key, size, hash), result) in chunk.iter().zip(results) {
                let what = format!("context key {:?}", key);
                let err =
                    match result {
                        Ok(Ok(Some(bytes))) if matches(&bytes, *size, hash) => {
                            keep(&fetched_dir.join(key), &bytes)?;
                            held += 1;
                            continue;
                        }
                        Ok(Ok(Some(_))) => source
                            .unreadable(&what, &"its size or SHA-256 doesn't match the manifest"),
                        Ok(Ok(None)) => source
                            .unreadable(&what, &"the manifest lists it but the object is missing"),
                        Ok(Err(e)) if is_transient(&e) => ImportError::new(
                            SourceUnreachable,
                            format!(
                                "could not reach the bucket for {} of session '{}': {}",
                                what, source.name, e
                            ),
                        ),
                        Ok(Err(e)) => source.unreadable(&what, &e),
                        Err(e) => source.unreadable(&what, &e),
                    };
                failure.get_or_insert(err);
            }
            if let Some(mut err) = failure {
                if err.code == SourceUnreachable {
                    kept.for_rerun = true;
                    err.message.push_str(&format!(
                        "; {} of {} context keys are kept for a re-run, which fetches only the rest",
                        held, total
                    ));
                }
                return Err(err);
            }
        }
        for key in manifest.keys.keys() {
            let from = fetched_dir.join(key);
            let bytes = std::fs::read(&from).map_err(|e| write_failed(&from, &e))?;
            keep(&ctx_dir.join(key), &bytes)?;
        }
        drop(kept);
        // The source's pin and release record, as the bucket holds them,
        // carried verbatim, an unreadable pin included (R25). They stay out
        // of the copy's manifest, as on every cloud copy (R20a), and
        // `push_staged` pushes each as its own object.
        let carried = self.source_decision_records(source)?;
        for (key, bytes) in self.source_pin_records(source)?.into_iter().chain(carried) {
            let path = ctx_dir.join(&key);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| write_failed(parent, &e))?;
            }
            std::fs::write(&path, &bytes).map_err(|e| write_failed(&path, &e))?;
        }
        // The copy's session id, which its relation records as the holder's.
        let session_id = into
            .and_then(|(_, id)| id)
            .map(str::to_string)
            .unwrap_or_else(generate_session_id);
        crate::session::import_links::Settlement {
            local_base: base,
            importer_anchor: req.importer_anchor,
            target,
            from_session: &source.name,
            from_session_id: &source.log.header.session_id,
            relation: source.relation(&session_id),
        }
        .apply(&ctx_dir, &mut manifest)
        .map_err(|e| write_failed(&ctx_dir, &e))?;
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).expect("Manifest serialize is infallible");
        let path = ctx_dir.join("manifest.json");
        std::fs::write(&path, manifest_bytes).map_err(|e| write_failed(&path, &e))?;

        let hash = &source.log.header.template_hash;
        let path = dir.join(format!("{}.json", hash));
        std::fs::write(&path, template).map_err(|e| write_failed(&path, &e))?;

        let path = dir.join("version.json");
        crate::session::version::SessionVersion::new(machine_id.to_string())
            .save(&path)
            .map_err(|e| write_failed(&path, &e))?;

        // The header is the source's, renamed, re-identified and
        // re-anchored here, with a command environment taken on this host.
        let mut header = source.log.header.clone();
        header.workflow = target.to_string();
        header.session_id = session_id.clone();
        header.execution_dir = Some(req.anchor.to_path_buf());
        header.origin = self.store_identity().map(|store| SessionOrigin {
            anchor: req.anchor.to_path_buf(),
            store,
            pointers: Vec::new(),
        });
        header.command_environment = Some(crate::engine::command_env::record_from_process(false).0);

        let payload = EventPayload::SessionImported {
            from_workspace: source.workspace.clone(),
            from_session: source.name.clone(),
            from_session_id: source.log.header.session_id.clone(),
            machine_id: machine_id.to_string(),
            machine_name: Some(crate::session::version::machine_name()),
        };
        let imported = Event {
            seq: source.log.last_seq + 1,
            timestamp: now_iso8601(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        };

        let mut log =
            serde_json::to_string(&header).expect("StateFileHeader serialize is infallible");
        log.push('\n');
        for line in &source.log.event_lines {
            log.push_str(line);
            log.push('\n');
        }
        log.push_str(
            &crate::engine::step_home::event_line(&imported)
                .expect("Event serialize is infallible"),
        );
        log.push('\n');
        let path = dir.join(state_file_name(target));
        std::fs::write(&path, log).map_err(|e| write_failed(&path, &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| write_failed(&path, &e))?;
        }

        Ok((staging, session_id, manifest))
    }

    /// Push the staged target under this workspace's prefix with the strict
    /// push: its name-index entry, then state file, template, each key,
    /// manifest, version record. On a failure, delete exactly what this run
    /// pushed, the entry aside, and refuse `import_push_failed`. Returns the
    /// keys pushed, which never include the entry.
    fn push_staged(
        &self,
        target: &str,
        staged: &Path,
        source: &ImportSource,
        manifest: &crate::session::context::Manifest,
    ) -> Result<Vec<String>, ImportError> {
        let prefix = self.own_session_prefix(target);
        let hash = &source.log.header.template_hash;
        let mut uploads = vec![
            (
                self.own_state_key(target),
                staged.join(state_file_name(target)),
            ),
            (
                format!("{}{}", prefix, TEMPLATE_OBJECT),
                staged.join(format!("{}.json", hash)),
            ),
        ];
        for key in manifest.keys.keys() {
            uploads.push((
                format!("{}ctx/{}", prefix, key),
                staged.join("ctx").join(key),
            ));
        }
        let ctx_dir = staged.join("ctx");
        for key in staged_pin_records(&ctx_dir)
            .into_iter()
            .chain(staged_decision_records(&ctx_dir))
        {
            uploads.push((
                format!("{}ctx/{}", prefix, key),
                staged.join("ctx").join(&key),
            ));
        }
        uploads.push((
            format!("{}ctx/manifest.json", prefix),
            staged.join("ctx").join("manifest.json"),
        ));
        uploads.push((
            format!("{}version.json", prefix),
            staged.join("version.json"),
        ));

        let failed = |e: anyhow::Error| {
            ImportError::new(
                ImportErrorCode::PushFailed,
                format!("could not push the imported session: {:#}", e),
            )
        };
        // The target's name-index entry goes up first, so no copy is in the
        // bucket without it. It is never taken back: an entry left by a
        // failed import costs a later lookup one listing, never a reply.
        self.refuse_if_read_only(&format!("S3 PUT of {}", self.own_state_key(target)))
            .and_then(|()| self.write_entry(target, &self.prefix))
            .map_err(failed)?;
        // So do the index pointers of the aimed records the import
        // carries, as `put_decision_object` writes them, so none lands
        // unindexed (koto#841). Like the name entry, they're never taken
        // back: a pointer whose record never landed is harmless.
        for key in staged_decision_records(&ctx_dir) {
            if let Some(pointer) = aimed_pointer(&prefix, &key) {
                self.put_pointer(&pointer)
                    .map_err(|e| failed(anyhow::anyhow!(e)))?;
            }
        }

        let mut pushed = Vec::new();
        for (key, path) in uploads {
            let result = std::fs::read(&path)
                .with_context(|| format!("reading {}", path.display()))
                .and_then(|data| self.put_object(&key, &data));
            if let Err(e) = result {
                self.take_back(&pushed);
                return Err(failed(e));
            }
            pushed.push(key);
        }
        Ok(pushed)
    }

    /// The source's pin and release record objects, as `(key, bytes)` with
    /// each key relative to `ctx/`: `koto/links/pin`, any object under it
    /// (an unreadable pin), and `koto/pin-release`, from one listing of the
    /// source's `ctx/koto/` objects and one read of each. The bytes are the
    /// bucket's, unchecked: an unreadable pin travels as it is.
    fn source_pin_records(
        &self,
        source: &ImportSource,
    ) -> Result<Vec<(String, Vec<u8>)>, ImportError> {
        use crate::session::context::is_pin_record_key;
        let ctx = source.key("ctx/");
        let pages = self
            .bucket
            .list(format!("{ctx}koto/"), None)
            .map_err(|e| source.unreadable("the pin records", &e))?;
        let mut records = Vec::new();
        for obj in pages.iter().flat_map(|page| page.contents.iter()) {
            let Some(key) = obj.key.strip_prefix(&ctx) else {
                continue;
            };
            if !is_pin_record_key(key) {
                continue;
            }
            object_names::context_path(&source.name, Path::new(""), key)
                .map_err(|e| source.unreadable("a pin record", &e))?;
            let what = format!("context key {:?}", key);
            // One gone between the listing and the read was unpinned there.
            if let Some(bytes) = self
                .fetch_object(&obj.key)
                .map_err(|e| source.unreadable(&what, &e))?
            {
                records.push((key.to_string(), bytes));
            }
        }
        Ok(records)
    }

    /// The source's decision objects an import carries, as `(key, bytes)`
    /// with each key relative to `ctx/`: every object under the decision
    /// areas whose body the source records as its own (its session id is
    /// the source header's), and every question content file under
    /// `koto/packets/`. They sit outside the manifest, like the pin, so
    /// each area is listed and each object read on its own. The copy reads
    /// a carried body as its own through `koto/imported-from`; a body the
    /// source itself carried from an earlier import names another session
    /// id and stays behind, as does anything past the size cap or with a
    /// name that isn't a decision id (DESIGN-decision-record.md,
    /// Decision 1).
    fn source_decision_records(
        &self,
        source: &ImportSource,
    ) -> Result<Vec<(String, Vec<u8>)>, ImportError> {
        use crate::decisions::body::{DecisionBody, MAX_BODY_BYTES};
        use crate::decisions::{is_decision_id, AREAS, MAX_AREA_ENTRIES, PACKETS_AREA};
        let ctx = source.key("ctx/");
        let own_id = source.log.header.session_id.as_str();
        let mut records = Vec::new();
        for area in AREAS.iter().chain(std::iter::once(&PACKETS_AREA)) {
            let pages = self
                .bucket
                .list(format!("{ctx}{area}/"), None)
                .map_err(|e| source.unreadable(&format!("its {area}/ area"), &e))?;
            let objects: Vec<_> = pages.iter().flat_map(|p| p.contents.iter()).collect();
            if objects.len() > MAX_AREA_ENTRIES {
                return Err(source.unreadable(
                    &format!("its {area}/ area"),
                    &"it holds more objects than a session may",
                ));
            }
            for obj in objects {
                let Some(key) = obj.key.strip_prefix(&ctx) else {
                    continue;
                };
                let name = key.rsplit('/').next().unwrap_or("");
                object_names::context_path(&source.name, Path::new(""), key)
                    .map_err(|e| source.unreadable("a decision record", &e))?;
                if !is_decision_id(name) || obj.size > MAX_BODY_BYTES as u64 {
                    continue;
                }
                let what = format!("context key {:?}", key);
                let Some(bytes) = self
                    .fetch_object(&obj.key)
                    .map_err(|e| source.unreadable(&what, &e))?
                else {
                    continue;
                };
                if *area != PACKETS_AREA {
                    let own = DecisionBody::parse(&bytes)
                        .map(|b| b.session.id == own_id)
                        .unwrap_or(false);
                    if !own {
                        continue;
                    }
                }
                records.push((key.to_string(), bytes));
            }
        }
        Ok(records)
    }

    /// Delete objects an import pushed before it failed.
    ///
    /// On a re-run over a target an earlier run left only in the bucket,
    /// the keys deleted can be ones that run pushed too, the state file
    /// included: this run wrote over them. The next run then finds the name
    /// free and imports afresh over whatever is left.
    fn take_back(&self, pushed: &[String]) {
        for key in pushed {
            if let Err(e) = self.delete_object(key) {
                eprintln!(
                    "warning: cloud sync: failed to remove {} after a failed import: {}",
                    key, e
                );
            }
        }
    }

    /// Rename the staging directory to `<sessions>/<target>/`. No lock is
    /// taken: the staging directory is private and complete, and the rename
    /// is atomic, so nothing can open the target before it exists whole.
    ///
    /// The rename never replaces anything, not even an empty directory: a
    /// target that appeared while the import ran refuses
    /// `import_name_taken`. On any failure, take back what this run pushed;
    /// the staging directory goes when `staging` drops.
    fn move_into_place(
        &self,
        target: &str,
        staging: &mut Staging,
        pushed: &[String],
    ) -> Result<(), ImportError> {
        use crate::engine::atomic_fs::{atomic_rename_dir, AtomicCreateError};

        let target_dir = self.local.session_dir(target);
        match atomic_rename_dir(&staging.dir, &target_dir) {
            Ok(()) => {
                staging.moved = true;
                Ok(())
            }
            Err(AtomicCreateError::Collision) => {
                self.take_back(pushed);
                Err(ImportError::new(
                    ImportErrorCode::NameTaken,
                    format!(
                        "{} appeared while the import ran; what this import pushed was taken \
                         back. Pass --as <new-name> to import under another name",
                        target_dir.display()
                    ),
                ))
            }
            Err(AtomicCreateError::Io(e)) => {
                self.take_back(pushed);
                Err(ImportError::new(
                    ImportErrorCode::PushFailed,
                    format!(
                        "could not move the imported session to {}: {}",
                        target_dir.display(),
                        e
                    ),
                ))
            }
        }
    }

    /// Mark the source as migrated to the target, last: the copy and the
    /// back-reference beside the source went up before this, and the marker
    /// leaves the source as a read-only predecessor, served from its bucket
    /// copy for reads and refused for writes. The marker is read
    /// again first: when another import marked the source while this one
    /// ran, this one keeps its target and refuses `import_source_migrated`
    /// naming the other, leaving the operator to remove one of the two. The
    /// re-read narrows that window but doesn't close it; the stopped-source
    /// rule is what rules out two imports at once.
    ///
    /// A marker that can't be read or written refuses `import_unmarked`,
    /// keeping the target: running the same import again writes only the
    /// marker.
    fn mark_source(
        &self,
        req: &ImportRequest<'_>,
        source: &ImportSource,
        session_id: &str,
        machine_id: &str,
    ) -> Result<(), ImportError> {
        use ImportErrorCode::*;

        let unmarked = |e: &dyn std::fmt::Display| {
            ImportError::new(
                Unmarked,
                format!(
                    "session '{}' was imported and pushed as '{}', but the marker on the source \
                     could not be written, so the source's host will not refuse it: {}; run the \
                     same import again to write it",
                    source.name, req.target, e
                ),
            )
        };

        let key = source.key(MIGRATED_MARKER);
        match self.get_object_if_present(&key) {
            Ok(None) => {}
            Ok(Some(bytes)) => {
                let other = migrated_from_marker(&source.name, &bytes);
                return Err(ImportError::new(
                    SourceMigrated,
                    format!(
                        "while this import ran, another import marked session '{}' in workspace \
                         {} as migrated to '{}' in {}; this import's copy, '{}' in {}, is kept. \
                         Continue one of the two and remove the other with \
                         `koto session cleanup`",
                        source.name,
                        source.workspace,
                        other.target,
                        other.workspace,
                        req.target,
                        req.anchor.display()
                    ),
                ));
            }
            Err(e) => return Err(unmarked(&format!("{:#}", e))),
        }

        // A replace may have sealed the source while this import copied it.
        // The seal is the arbiter, so the marker is never written beside
        // one: the copy is kept, and the refusal says what happened.
        match self.fetch_object(&source.key(&state_file_name(&source.name))) {
            Ok(Some(bytes)) => {
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<String> = text.lines().skip(1).map(str::to_string).collect();
                if let Some(by) = superseded_by(&lines) {
                    return Err(source_superseded(&source.name, &source.workspace, &by));
                }
            }
            Ok(None) => {}
            Err(e) => return Err(unmarked(&format!("{:#}", e))),
        }

        let marker = MigrationMarker {
            schema: 1,
            target: MarkerTarget {
                session: req.target,
                session_id,
                workspace: req.anchor.to_string_lossy().into_owned(),
                prefix: &self.prefix,
            },
            machine_id,
            migrated_at: crate::engine::types::now_iso8601(),
        };
        let bytes = serde_json::to_vec(&marker).expect("marker serialize is infallible");
        self.put_object(&key, &bytes)
            .map_err(|e| unmarked(&format!("{:#}", e)))
    }
}

/// The import output's `keys`: the context keys the copy holds, leaving out
/// the `koto/imported-from` record and the relation naming the source, which
/// the import itself writes, so the count is of what came across.
fn carried_key_count(manifest: &crate::session::context::Manifest) -> usize {
    let relations = crate::session::links::continues_prefix();
    manifest
        .keys
        .keys()
        .filter(|k| {
            k.as_str() != crate::session::import_links::IMPORTED_FROM_KEY
                && !k.starts_with(&relations)
        })
        .count()
}

/// This machine's id, for the `session_imported` event, the target's
/// version record and the marker.
fn import_machine_id() -> Result<String, ImportError> {
    crate::session::version::get_or_create_machine_id().map_err(|e| {
        ImportError::new(
            ImportErrorCode::PushFailed,
            format!("could not read this machine's id: {}", e),
        )
    })
}

/// `text` with the userinfo (`user:password@`) taken out of every URL in
/// it, so an endpoint configured with credentials in its URL never prints
/// them.
pub(crate) fn without_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| {
                matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>') || c.is_whitespace()
            })
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        out.push_str(match authority.rfind('@') {
            Some(at) => &authority[at + 1..],
            None => authority,
        });
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Construct an S3 `Bucket` from cloud configuration. A bucket that isn't
/// set is [`crate::config::session_env::CloudBucketUnset`].
/// The configured bucket with its floor guard, for the CLI's floor
/// pre-check. Sends no request.
pub(crate) fn floor_bucket(config: &CloudConfig) -> anyhow::Result<GatedBucket> {
    create_bucket(config)
}

fn create_bucket(config: &CloudConfig) -> anyhow::Result<GatedBucket> {
    let region = Region::Custom {
        region: config.region.clone().unwrap_or_default(),
        endpoint: config.endpoint.clone().unwrap_or_default(),
    };
    let credentials = Credentials::new(
        config.access_key.as_deref(),
        config.secret_key.as_deref(),
        None,
        None,
        None,
    )?;
    // No default bucket: a cloud backend with none set would otherwise
    // write to one nobody chose.
    let name = config
        .bucket
        .as_deref()
        .filter(|b| !b.trim().is_empty())
        .ok_or(crate::config::session_env::CloudBucketUnset)?;
    let bucket = Bucket::new(name, region, credentials)?.with_request_timeout(REQUEST_TIMEOUT)?;
    let bucket = if config.path_style == Some(true) {
        GatedBucket::new(bucket.with_path_style())
    } else {
        GatedBucket::new(bucket)
    };
    // Every write checks the bucket's version floor first.
    let guard = crate::session::floor::FloorGuard::for_bucket(
        config.endpoint.as_deref().unwrap_or_default(),
        name,
    );
    Ok(bucket.with_floor(guard))
}

/// A copy of `bucket` whose requests time out after
/// [`LOOKUP_REQUEST_TIMEOUT`], for a lookup's or a probe's small reads
/// ([`CloudBackend::probe_bucket`]). It keeps the
/// bucket's name, endpoint, credentials and addressing.
///
/// That timeout starts only once the connection is up, so it isn't the
/// bound a caller relies on: [`bounded_ask`] is. It is what ends, by
/// itself, a read koto stopped waiting for.
fn lookup_bucket(bucket: &GatedBucket) -> anyhow::Result<GatedBucket> {
    Ok(bucket.with_request_timeout(LOOKUP_REQUEST_TIMEOUT)?)
}

/// Whether an S3 error is a 404: the object (or bucket) isn't there.
pub(crate) fn is_not_found(e: &S3Error) -> bool {
    matches!(e, S3Error::HttpFailWithBody(404, _))
}

/// Whether an S3 error is a 412: a conditional request's `If-Match` or
/// `If-None-Match` didn't hold.
fn is_precondition_failed(e: &S3Error) -> bool {
    matches!(e, S3Error::HttpFailWithBody(412, _))
}

/// Whether the bucket answered a failed request with a throttle (429, or
/// 503 `SlowDown`) or a failure on its side (500, 502, 504): it was
/// reached, and asked again it may answer. The dashboard's reader classes
/// a 500 `unreachable`, not with the throttles
/// ([`crate::session::remote_feed::failure_class`]): it asks again only
/// after a throttle, so a 500 there is an answer it can only report.
fn is_answered_failure(e: &S3Error) -> bool {
    matches!(e, S3Error::HttpFailWithBody(429 | 500 | 502 | 503 | 504, _))
}

/// Whether a failed request is worth asking again: the bucket answered it
/// with a [throttle or a failure on its side](is_answered_failure), or the
/// connection failed. A refusal such as a 403, or an answer koto can't
/// parse, would only fail again, and so would a request the command's
/// deadline [cut off](is_cut_off).
pub(crate) fn is_transient(e: &S3Error) -> bool {
    is_answered_failure(e) || (matches!(e, S3Error::Atto(_) | S3Error::Io(_)) && !is_cut_off(e))
}

/// A failed listing of `prefix`, with the request's error kept whole so a
/// caller can tell a bucket that answered ([`is_answered_failure`]) from
/// one it couldn't reach. Its message is the one the probe always gave.
#[derive(Debug)]
struct ListingFailed {
    prefix: String,
    source: S3Error,
}

impl std::fmt::Display for ListingFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "listing {} failed: {}", self.prefix, self.source)
    }
}

impl std::error::Error for ListingFailed {}

/// Every push of a settle was confirmed, and a required class is owed all the
/// same: the log for an unfinished line the push left out, or what another
/// process has written since.
#[derive(Debug)]
struct StillOwed;

impl std::fmt::Display for StillOwed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cloud sync: the bucket didn't confirm every object")
    }
}

impl std::error::Error for StillOwed {}

/// The unfinished last line of a session's log was left in place, because the
/// bucket's copy couldn't be looked at first
/// ([`CloudBackend::cut_unfinished_line`]). The log is as it was. `koto session
/// flush` reports it; `koto next` recognises it by this type and goes on
/// without a word. Its message is fixed text: nothing the bucket or the
/// endpoint said is in it.
#[derive(Debug)]
pub(crate) struct TailNotCompared {
    session: String,
}

impl TailNotCompared {
    fn new(session: &str) -> Self {
        TailNotCompared {
            session: session.to_string(),
        }
    }
}

impl std::fmt::Display for TailNotCompared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the log of session '{0}' ends in an unfinished line, which wasn't cut because the \
             bucket couldn't be asked for a longer copy; the log is as it was, so run `koto \
             session flush {0}` again later",
            self.session
        )
    }
}

impl std::error::Error for TailNotCompared {}

/// A listing of `prefix`, split at `delimiter` when there is one, asked up
/// to [`LIST_ATTEMPTS`] times while it fails with a
/// [transient](is_transient) error, waiting [`LIST_BACKOFF`], doubled each
/// time, between asks. A [`HELD_ELSEWHERE_FANOUT`]-wide burst is what an
/// endpoint is likeliest to throttle, and rust-s3's own single retry a
/// second later can meet the same throttle.
pub(crate) fn list_retrying(
    bucket: &GatedBucket,
    prefix: String,
    delimiter: Option<&str>,
) -> Result<Vec<s3::serde_types::ListBucketResult>, S3Error> {
    list_retrying_when(bucket, prefix, delimiter, is_transient).map_err(|(e, _)| e)
}

/// [`list_retrying`], asking again only while the failure is one `retry`
/// accepts; a failure carries how long its ask took. The dashboard's reader
/// asks again after a throttle and never after a timeout, so a listing that
/// gets no answer is asked once. That costs one request timeout only where
/// rust-s3 doesn't ask again on its own: in a process that called
/// `s3::set_retries(0)`, as `koto dashboard` does. Elsewhere each ask is a
/// request and rust-s3's retry of it a second later, so it costs two.
pub(crate) fn list_retrying_when(
    bucket: &GatedBucket,
    prefix: String,
    delimiter: Option<&str>,
    retry: impl Fn(&S3Error) -> bool,
) -> Result<Vec<s3::serde_types::ListBucketResult>, (S3Error, std::time::Duration)> {
    let delimiter = delimiter.map(str::to_string);
    asked_retrying(
        || {
            let started = std::time::Instant::now();
            bucket
                .list(prefix.clone(), delimiter.clone())
                .map_err(|e| (e, started.elapsed()))
        },
        retry,
    )
}

/// `ask`, made up to [`LIST_ATTEMPTS`] times while it fails with an error
/// `retry` accepts, waiting [`LIST_BACKOFF`], doubled each time, between
/// asks: [`list_retrying_when`]'s policy for any one request.
fn asked_retrying<T>(
    ask: impl Fn() -> Result<T, (S3Error, std::time::Duration)>,
    retry: impl Fn(&S3Error) -> bool,
) -> Result<T, (S3Error, std::time::Duration)> {
    let mut wait = LIST_BACKOFF;
    for _ in 1..LIST_ATTEMPTS {
        match ask() {
            Err((e, _)) if retry(&e) => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            result => return result,
        }
    }
    ask()
}

/// A process-wide cap on live lookup request threads ([`bounded_ask`]):
/// how many are alive, and the condition an ask waiting for a free slot
/// sleeps on. A request thread holds its slot ([`RequestSlot`]) until it
/// ends, whether koto is still waiting for it or not.
struct RequestSlots {
    limit: usize,
    live: Mutex<usize>,
    freed: std::sync::Condvar,
}

impl RequestSlots {
    const fn new(limit: usize) -> Self {
        RequestSlots {
            limit,
            live: Mutex::new(0),
            freed: std::sync::Condvar::new(),
        }
    }

    /// A slot, once one is free; `None` when none frees within `wait`.
    fn take(&'static self, wait: std::time::Duration) -> Option<RequestSlot> {
        let deadline = std::time::Instant::now() + wait;
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        while *live >= self.limit {
            let now = std::time::Instant::now();
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                return None;
            }
            live = self
                .freed
                .wait_timeout(live, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *live += 1;
        Some(RequestSlot { slots: self })
    }

    /// How many slots are held now.
    #[cfg(test)]
    fn live(&self) -> usize {
        *self.live.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One [`RequestSlots`] slot, given back when it is dropped: when its
/// request thread ends, a panicking one included.
struct RequestSlot {
    slots: &'static RequestSlots,
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        let mut live = self.slots.live.lock().unwrap_or_else(|e| e.into_inner());
        *live = live.saturating_sub(1);
        drop(live);
        self.slots.freed.notify_one();
    }
}

/// The limits a lookup's asks run under: [`LookupLimits::lookup`] for a
/// command, [`LookupLimits::probe`] for the probe path's reads, and short
/// ones in tests, each with request slots of its own.
#[derive(Clone, Copy)]
struct LookupLimits {
    /// The longest koto waits for one ask ([`bounded_ask`]).
    ask_deadline: std::time::Duration,
    /// How long after the lookup began asks may start and run: the
    /// lookup's end-to-end deadline.
    deadline: std::time::Duration,
    /// How many listings one [`any_holds`] call has in flight at once.
    fanout: usize,
    /// The cap on live request threads.
    slots: &'static RequestSlots,
}

impl LookupLimits {
    /// A command's limits: [`LOOKUP_REQUEST_TIMEOUT`], [`LOOKUP_DEADLINE`],
    /// [`HELD_ELSEWHERE_FANOUT`] and the process-wide slots.
    fn lookup() -> Self {
        LookupLimits {
            ask_deadline: LOOKUP_REQUEST_TIMEOUT,
            deadline: LOOKUP_DEADLINE,
            fanout: HELD_ELSEWHERE_FANOUT,
            slots: &LOOKUP_SLOTS,
        }
    }

    /// The probe path's limits: one ask of [`LOOKUP_REQUEST_TIMEOUT`]
    /// within [`PROBE_DEADLINE`], on slots of its own ([`PROBE_SLOTS`]).
    /// Its reads make one listing or HEAD at a time, so the fanout is 1.
    fn probe() -> Self {
        LookupLimits {
            ask_deadline: LOOKUP_REQUEST_TIMEOUT,
            deadline: PROBE_DEADLINE,
            fanout: 1,
            slots: &PROBE_SLOTS,
        }
    }
}

/// One lookup ([`CloudBackend::check_located`]'s, for a name with no local
/// copy): its limits, and when it began, which is where its deadline counts
/// from. Every read of the lookup asks within it: the own-prefix probe, the
/// index, declaration and top-level reads, and every [`any_holds`] listing.
/// One of the probe path's reads ([`probe_ask`]) runs within one too.
#[derive(Clone, Copy)]
struct LookupRun {
    limits: LookupLimits,
    started: std::time::Instant,
}

impl LookupRun {
    fn new(limits: LookupLimits) -> Self {
        LookupRun {
            limits,
            started: std::time::Instant::now(),
        }
    }

    /// The time left before the deadline, from now.
    fn deadline_left(&self) -> std::time::Duration {
        let end = self.started + self.limits.deadline;
        end.saturating_duration_since(std::time::Instant::now())
    }

    /// How long an ask starting now may take: the ask deadline, clamped to
    /// the time left before the lookup's deadline. `None` once that is
    /// spent, when no ask starts.
    fn wait(&self) -> Option<std::time::Duration> {
        let left = self.deadline_left();
        (!left.is_zero()).then(|| left.min(self.limits.ask_deadline))
    }
}

/// Why one of a lookup's reads came back with no answer.
#[derive(Debug)]
enum Unanswered<E> {
    /// It was asked and failed for good, with this error.
    Failed(E),
    /// It was never asked: the deadline was spent before its first ask.
    NotAsked,
}

impl<E> Unanswered<E> {
    fn map<F>(self, f: impl FnOnce(E) -> F) -> Unanswered<F> {
        match self {
            Unanswered::Failed(e) => Unanswered::Failed(f(e)),
            Unanswered::NotAsked => Unanswered::NotAsked,
        }
    }
}

impl Unanswered<S3Error> {
    /// The error a read reports outside [`any_holds`]: a read never asked
    /// before the deadline reads as a timeout, which is transient.
    fn into_error(self) -> S3Error {
        match self {
            Unanswered::Failed(e) => e,
            Unanswered::NotAsked => timed_out(
                "not asked before koto stopped waiting at the lookup's deadline".to_string(),
            ),
        }
    }
}

/// A transient failure of koto's own: an `S3Error::Io` of kind
/// `TimedOut`, which [`is_transient`] accepts.
fn timed_out(text: String) -> S3Error {
    S3Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, text))
}

/// Whether `e` is a failed listing ([`ListingFailed`]) that got no answer
/// in time: a [`timed_out`] ask, or a transport timeout. The bucket may be
/// reachable, only slow, so a message says so rather than "unreachable".
fn is_timed_out(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ListingFailed>().is_some_and(
        |f| matches!(&f.source, S3Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut),
    )
}

/// `d` cut to whole milliseconds, so a wait clamped to the deadline reads
/// `3.2s` in a message rather than to the nanosecond.
fn whole_ms(d: std::time::Duration) -> std::time::Duration {
    std::time::Duration::from_millis(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `request` run on a request thread of its own, named
/// `koto-lookup-request`, while the caller waits at most `wait` for its
/// answer (koto#635). The wait covers the whole call: name resolution,
/// connect, the request, the reply and rust-s3's own retry. The transport's
/// own timeout starts only once the connection is up, and name resolution
/// has none. The pattern is `run_with_deadline`'s in `src/decider/http.rs`.
///
/// For reads only: a LIST or a GET. A request koto stops waiting for is
/// left to end on its own, and its late answer is dropped, so a write
/// through here could land after koto had reported it failed. Never use it
/// for a write.
///
/// Each request thread holds one of `run`'s slots ([`RequestSlots`]) until
/// it ends. When none frees within `wait`, the ask fails without touching
/// the network. A miss of either kind is an `S3Error::Io` of kind
/// `TimedOut`, which [`is_transient`] accepts, so the retry policy asks
/// again on a fresh connection, as it did for a stalled reply (koto#634).
///
/// The wait is at most [`LOOKUP_REQUEST_TIMEOUT`], the lookup bucket's own
/// read deadline, and usually less ([`LookupRun::wait`]). When both are
/// 10 s either can fire first; both failures are transient and are asked
/// again alike, so the tie needs no breaking.
///
/// A lookup's reads ask through here, and so do the probe path's
/// ([`probe_ask`]), which ask once.
fn bounded_ask<T: Send + 'static>(
    run: LookupRun,
    wait: std::time::Duration,
    request: impl FnOnce() -> Result<T, S3Error> + Send + 'static,
) -> Result<T, S3Error> {
    use std::sync::mpsc::RecvTimeoutError;

    let asked = std::time::Instant::now();
    let Some(slot) = run.limits.slots.take(wait) else {
        return Err(timed_out(format!(
            "no free lookup request slot within {:?}",
            whole_ms(wait)
        )));
    };
    let (answer_tx, answer_rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("koto-lookup-request".to_string())
        .spawn(move || {
            let answer = {
                // Given back before the answer is sent, and on a panic.
                let _slot = slot;
                request()
            };
            let _ = answer_tx.send(answer);
        });
    if let Err(e) = spawned {
        return Err(S3Error::Io(e));
    }
    match answer_rx.recv_timeout(wait.saturating_sub(asked.elapsed())) {
        Ok(answer) => answer,
        Err(RecvTimeoutError::Timeout) => Err(timed_out(format!(
            "no answer within {:?}, connect included; koto stopped waiting",
            whole_ms(wait)
        ))),
        Err(RecvTimeoutError::Disconnected) => {
            let ended = "the lookup request ended without an answer";
            Err(S3Error::Io(std::io::Error::other(ended)))
        }
    }
}

/// One of the probe path's reads (koto#605): `request` asked once
/// ([`bounded_ask`]), waiting at most [`LookupRun::wait`]. A read whose
/// `run` has no time left isn't asked and fails as a [`timed_out`] one.
/// No retry of koto's own: rust-s3's single retry still runs inside the
/// ask, so a failure costs the requests it always did, only bounded.
///
/// For reads only, as [`bounded_ask`] is.
fn probe_ask<T: Send + 'static>(
    run: LookupRun,
    request: impl FnOnce() -> Result<T, S3Error> + Send + 'static,
) -> Result<T, S3Error> {
    let Some(wait) = run.wait() else {
        return Err(timed_out(format!(
            "not asked: koto stopped waiting at the probe's {:?} deadline",
            whole_ms(run.limits.deadline)
        )));
    };
    bounded_ask(run, wait, request)
}

/// [`asked_retrying`]'s policy for one of a lookup's reads, where `ask`
/// takes the longest it may wait: up to [`LIST_ATTEMPTS`] asks with
/// [`LIST_BACKOFF`], doubled each time, between them. Each ask is given
/// [`LookupRun::wait`], the ask deadline clamped to the time left before
/// the lookup's deadline, each backoff sleep is clamped to that time too,
/// and no ask starts once it is spent; a read never asked at all is
/// [`Unanswered::NotAsked`].
fn asked_retrying_within<T>(
    run: LookupRun,
    ask: impl Fn(std::time::Duration) -> Result<T, S3Error>,
    retry: impl Fn(&S3Error) -> bool,
) -> Result<T, Unanswered<S3Error>> {
    let mut backoff = LIST_BACKOFF;
    let mut failed = None;
    for attempt in 1..=LIST_ATTEMPTS {
        if attempt > 1 {
            std::thread::sleep(backoff.min(run.deadline_left()));
            backoff *= 2;
        }
        let Some(wait) = run.wait() else { break };
        match ask(wait) {
            Err(e) if retry(&e) => failed = Some(e),
            Err(e) => return Err(Unanswered::Failed(e)),
            Ok(answer) => return Ok(answer),
        }
    }
    Err(failed.map_or(Unanswered::NotAsked, Unanswered::Failed))
}

/// A lookup's listing of `prefix`, split at `delimiter` when there is one:
/// each ask bounded ([`bounded_ask`]) and asked again as
/// [`asked_retrying_within`] asks.
fn lookup_list(
    run: LookupRun,
    bucket: &GatedBucket,
    prefix: &str,
    delimiter: Option<&str>,
) -> Result<Vec<s3::serde_types::ListBucketResult>, Unanswered<S3Error>> {
    asked_retrying_within(
        run,
        |wait| {
            let bucket = bucket.clone();
            let prefix = prefix.to_string();
            let delimiter = delimiter.map(str::to_string);
            bounded_ask(run, wait, move || bucket.list(prefix, delimiter))
        },
        is_transient,
    )
}

/// A listing of `prefix` with no delimiter, page by page, that stops
/// asking for pages once it holds `cap` keys or more. Each page is asked
/// as [`lookup_list`] asks a listing. The flag says whether it stopped at
/// the cap.
fn list_capped(
    run: LookupRun,
    bucket: &GatedBucket,
    prefix: &str,
    cap: usize,
) -> Result<(Vec<s3::serde_types::ListBucketResult>, bool), S3Error> {
    let mut pages = Vec::new();
    let mut keys = 0;
    let mut token: Option<String> = None;
    loop {
        let page = asked_retrying_within(
            run,
            |wait| {
                let bucket = bucket.clone();
                let prefix = prefix.to_string();
                let token = token.clone();
                bounded_ask(run, wait, move || {
                    bucket
                        .list_page(prefix, None, token, None, None)
                        .map(|(page, _)| page)
                })
            },
            is_transient,
        )
        .map_err(|e| e.into_error())?;
        keys += page.contents.len();
        token = page.next_continuation_token.clone();
        pages.push(page);
        if keys >= cap {
            return Ok((pages, true));
        }
        if token.is_none() {
            return Ok((pages, false));
        }
    }
}

/// What [`CloudBackend::located_probe`] learned of a session's state under
/// this directory's prefix.
enum LocatedProbe {
    /// The bucket answered the listing.
    Answered(sync_stamp::Probe),
    /// The listing failed without the bucket answering it, with the error.
    Unreachable(anyhow::Error),
}

/// What [`CloudBackend::start_lookup`] got back: the index read, and the
/// declaration read and the top-level listing when it was asked for them.
struct LookupStart {
    index: anyhow::Result<IndexRead>,
    declaration: Option<name_index::DeclarationRead>,
    top_level: Option<anyhow::Result<Vec<String>>>,
}

/// How [`CloudBackend::start_lookup`] reads the declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclarationAsk {
    /// Not at all: the memo's "declared" is younger than the check window.
    Skip,
    /// Listed first, then fetched if listed
    /// ([`name_index::read_declaration`]): the usual undeclared bucket
    /// costs one listing and no 404 GET.
    ListFirst,
    /// Fetched alone ([`get_declaration_retrying`]): the memo says the
    /// object is there.
    Get,
}

/// [`name_index::get_declaration`], each ask bounded ([`bounded_ask`]) and
/// asked again as [`lookup_list`] asks a listing while it fails with a
/// [transient](is_transient) error.
fn get_declaration_retrying(run: LookupRun, bucket: &GatedBucket) -> name_index::DeclarationRead {
    asked_retrying_within(
        run,
        |wait| {
            let bucket = bucket.clone();
            bounded_ask(run, wait, move || name_index::get_declaration(&bucket))
        },
        is_transient,
    )
    .unwrap_or_else(|e| name_index::unanswered_get(&e.into_error()))
}

/// [`name_index::read_declaration`], its listing and its read together in
/// one ask bounded by [`LookupRun::wait`] ([`bounded_ask`]). One koto
/// stopped waiting for, or never started because the lookup's deadline was
/// spent, reads `Unreadable`, which [`name_index::Memo::record`] ignores,
/// so the memo stays as it was.
fn read_declaration_within(run: LookupRun, bucket: &GatedBucket) -> name_index::DeclarationRead {
    let Some(wait) = run.wait() else {
        return name_index::unanswered_get(&Unanswered::NotAsked.into_error());
    };
    let bucket = bucket.clone();
    bounded_ask(run, wait, move || Ok(name_index::read_declaration(&bucket)))
        .unwrap_or_else(|e| name_index::unanswered_get(&e))
}

/// One lookup's read of the name index for a name.
struct IndexRead {
    /// The other workspace prefixes the index names as having held the
    /// name, through [`name_index::prefixes_from`].
    prefixes: Vec<String>,
    /// Whether the listing stopped at
    /// [`name_index::MAX_ENTRIES_PER_LOOKUP`] entries: the name is treated
    /// as polluted and no entry of it is confirmed.
    capped: bool,
    /// Whether the listing holds `own`'s entry too.
    own_listed: bool,
}

/// What [`CloudBackend::held_elsewhere`] read of the name index, for the
/// refusal that follows it: the other prefixes an uncapped listing named,
/// and whether it named this workspace's own.
#[derive(Debug, Default)]
pub(super) struct IndexSeen {
    pub(super) prefixes: Vec<String>,
    pub(super) own_listed: bool,
}

/// Read `koto-names/<id>/`, at most up to the page that reaches
/// [`name_index::MAX_ENTRIES_PER_LOOKUP`] entries, and keep the prefixes
/// other than `own` it validly names.
fn read_index(
    run: LookupRun,
    bucket: &GatedBucket,
    id: &str,
    own: &str,
) -> anyhow::Result<IndexRead> {
    let listing = name_index::listing_prefix(id)?;
    let listed = list_capped(run, bucket, &listing, name_index::MAX_ENTRIES_PER_LOOKUP);
    let (pages, capped) = listed.map_err(|e| {
        anyhow::anyhow!(
            "listing {listing} failed: {}",
            without_url_userinfo(&e.to_string())
        )
    })?;
    let own_key = name_index::entry_key(id, own).ok();
    let own_listed = pages
        .iter()
        .flat_map(|page| page.contents.iter())
        .any(|obj| Some(&obj.key) == own_key.as_ref());
    Ok(IndexRead {
        prefixes: name_index::prefixes_from(&pages, id, own),
        capped,
        own_listed,
    })
}

/// The workspace prefixes the bucket's top-level listing names, other than
/// `own`.
fn top_level_prefixes(
    run: LookupRun,
    bucket: &GatedBucket,
    own: &str,
) -> anyhow::Result<Vec<String>> {
    let pages = lookup_list(run, bucket, "", Some("/")).map_err(|e| {
        let e = e.into_error();
        anyhow::anyhow!("listing the bucket's workspace prefixes failed: {e}")
    })?;
    Ok(pages
        .iter()
        .filter_map(|page| page.common_prefixes.as_ref())
        .flatten()
        .filter_map(|cp| cp.prefix.strip_suffix('/'))
        .filter(|p| is_workspace_prefix(p) && *p != own)
        .map(str::to_string)
        .collect())
}

/// Whether any of `prefixes` holds `id`'s state object: one listing of
/// each `<prefix>/<id>/`, [`HELD_ELSEWHERE_FANOUT`] at a time
/// ([`holds_among`]).
///
/// `Ok(false)` only when every prefix was asked and answered that it holds
/// no state for `id`. A listing that fails is asked again
/// ([`lookup_list`]); one that still fails is `Err`, since koto can't tell
/// what that prefix holds, and the error names it with every other prefix
/// that failed or was left unasked ([`PrefixesUnanswered`]).
fn any_holds(
    run: LookupRun,
    bucket: &GatedBucket,
    id: &str,
    prefixes: &[String],
) -> anyhow::Result<bool> {
    holds_among(run, id, prefixes, |prefix, run| {
        let session = format!("{prefix}/{}/", session_part(id));
        let state = format!("{session}{}", state_file_name(id));
        let pages =
            lookup_list(run, bucket, &session, Some("/")).map_err(|e| e.map(|e| e.to_string()))?;
        Ok(pages
            .iter()
            .flat_map(|page| page.contents.iter())
            .any(|obj| obj.key == state))
    })
    .map_err(anyhow::Error::new)
}

/// How many prefixes a [`PrefixesUnanswered`] message names; it counts the
/// rest.
const MAX_NAMED_PREFIXES: usize = 10;

/// [`any_holds`]'s core: whether `holds` answers held for any of
/// `prefixes`, asking `run`'s fanout of them at a time, each on a scoped
/// worker that takes the next prefix once it is done with one.
///
/// Asked in turn, a bucket with hundreds of prefixes kept a probe of a
/// name that exists nowhere waiting minutes (koto#526). Once a prefix is
/// found holding the session, no further listing starts, though those
/// already in flight finish; a hit wins over any failure. A listing that
/// fails for good doesn't stop the others (koto#645). A worker takes a new
/// prefix, and an ask starts, only until `run`'s deadline is spent, each
/// ask clamped to the time left ([`LookupRun::wait`]); a prefix taken after
/// that, or never taken, is recorded as not asked (koto#597). Each `holds`
/// returns within one clamped wait, so the scope joins promptly.
///
/// `Ok(false)` only when every prefix was asked and answered that it holds
/// nothing. Otherwise the error holds every listing that failed and every
/// prefix not asked.
///
/// `Relaxed` ordering is enough for every atomic. The index needs only
/// atomicity: `fetch_add` is a read-modify-write, so each prefix is handed
/// to exactly one worker whatever the ordering. `found` is only an early
/// stop: a worker that reads one late makes one listing more,
/// or one more ask, and never changes the answer, which is read after the
/// scope has joined every worker, and the join makes all their writes
/// visible. The answer stays exact: `found` is set only by a listing that
/// showed the state object, and `Ok(false)` needs no stop at all, so every
/// worker ran until the index passed the last prefix, each one asked and
/// answered.
fn holds_among(
    run: LookupRun,
    id: &str,
    prefixes: &[String],
    holds: impl Fn(&str, LookupRun) -> Result<bool, Unanswered<String>> + Sync,
) -> Result<bool, PrefixesUnanswered> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let found = AtomicBool::new(false);
    let failed: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let not_asked: Mutex<Vec<String>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..prefixes.len().min(run.limits.fanout) {
            scope.spawn(|| {
                while !found.load(Ordering::Relaxed) && run.wait().is_some() {
                    let Some(prefix) = prefixes.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    match holds(prefix.as_str(), run) {
                        Ok(false) => {}
                        Ok(true) => found.store(true, Ordering::Relaxed),
                        Err(Unanswered::Failed(error)) => {
                            failed
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((prefix.clone(), error));
                        }
                        Err(Unanswered::NotAsked) => not_asked
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(prefix.clone()),
                    }
                }
            });
        }
    });
    if found.into_inner() {
        return Ok(true);
    }
    let mut failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut not_asked = not_asked.into_inner().unwrap_or_else(|e| e.into_inner());
    // The prefixes no worker took before the deadline was spent.
    let taken = next.into_inner().min(prefixes.len());
    not_asked.extend_from_slice(&prefixes[taken..]);
    if failed.is_empty() && not_asked.is_empty() {
        return Ok(false);
    }
    failed.sort();
    not_asked.sort();
    Err(PrefixesUnanswered {
        id: id.to_string(),
        failed,
        not_asked,
        deadline: run.limits.deadline,
    })
}

/// The prefixes one [`any_holds`] call got no answer from: each listing
/// that failed for good, with its error, and each prefix not asked before
/// the lookup's deadline was spent, both sorted by prefix.
///
/// Its message names at most [`MAX_NAMED_PREFIXES`] of them, failed ones
/// first, and ends each group it cut with "and N more", so a bucket with
/// hundreds of unreachable prefixes gets a message of a few lines
/// (koto#645). One failure with nothing unasked reads as a failed listing
/// always has: `listing <prefix>/<id>/ failed: <error>`.
#[derive(Debug)]
struct PrefixesUnanswered {
    id: String,
    /// Each failed listing's prefix and error.
    failed: Vec<(String, String)>,
    not_asked: Vec<String>,
    /// The lookup's deadline, which the not-asked group names.
    deadline: std::time::Duration,
}

impl std::fmt::Display for PrefixesUnanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let id = &self.id;
        if let ([(prefix, error)], []) = (self.failed.as_slice(), self.not_asked.as_slice()) {
            return write!(f, "listing {prefix}/{id}/ failed: {error}");
        }
        let named_failed = self.failed.len().min(MAX_NAMED_PREFIXES);
        let named_unasked = self.not_asked.len().min(MAX_NAMED_PREFIXES - named_failed);
        let mut groups = Vec::new();
        if !self.failed.is_empty() {
            let count = self.failed.len();
            let mut listings: Vec<String> = self.failed[..named_failed]
                .iter()
                .map(|(prefix, error)| format!("listing {prefix}/{id}/ failed: {error}"))
                .collect();
            if named_failed < count {
                listings.push(format!("and {} more", count - named_failed));
            }
            let noun = if count == 1 { "listing" } else { "listings" };
            groups.push(format!("{count} {noun} failed: {}", listings.join("; ")));
        }
        if !self.not_asked.is_empty() {
            let count = self.not_asked.len();
            let noun = if count == 1 { "prefix" } else { "prefixes" };
            let mut group = format!(
                "{count} {noun} not asked before koto stopped waiting at the lookup's {:?} \
                 deadline",
                whole_ms(self.deadline)
            );
            if named_unasked > 0 {
                group.push_str(": ");
                group.push_str(&self.not_asked[..named_unasked].join(", "));
                if named_unasked < count {
                    group.push_str(&format!(", and {} more", count - named_unasked));
                }
            }
            groups.push(group);
        }
        f.write_str(&groups.join("; "))
    }
}

impl std::error::Error for PrefixesUnanswered {}

/// The value of a scoped thread, or its panic carried on.
fn joined<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A response's `ETag` header, without its quotes; `None` when it has none.
pub(crate) fn response_etag(response: &s3::request::ResponseData) -> Option<String> {
    response
        .headers()
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| sync_stamp::normalize_etag(value))
        .filter(|etag| !etag.is_empty())
}

/// How many of a flush's independent requests (one per context key) are in
/// flight at once. Each waits a full round trip, so a batch of many keys
/// would otherwise cost the flush that many round trips in a row.
pub(crate) const FLUSH_PARALLELISM: usize = 8;

/// Run `f` on every item, [`FLUSH_PARALLELISM`] at a time, and return the
/// first error once every started call has finished. A chunk that fails
/// stops the run: no later chunk is started.
fn in_parallel<T: Sync>(
    items: &[T],
    f: impl Fn(&T) -> anyhow::Result<()> + Sync,
) -> anyhow::Result<()> {
    for chunk in items.chunks(FLUSH_PARALLELISM) {
        each_in_parallel(chunk, &f)
            .into_iter()
            .collect::<anyhow::Result<()>>()?;
    }
    Ok(())
}

/// Run `f` on every item, [`FLUSH_PARALLELISM`] at a time, and return each
/// item's result in item order, not the order the calls finished in. Each
/// chunk's calls all finish before the next chunk starts, and every chunk
/// runs whatever an earlier one returned; a caller that should stop at a
/// failure hands it one chunk at a time, as [`in_parallel`] does. A call
/// that panicked is an error in its item's place.
fn each_in_parallel<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> anyhow::Result<R> + Sync,
) -> Vec<anyhow::Result<R>> {
    let mut results = Vec::with_capacity(items.len());
    for chunk in items.chunks(FLUSH_PARALLELISM) {
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunk.iter().map(|item| scope.spawn(|| f(item))).collect();
            results.extend(handles.into_iter().map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("a cloud sync request panicked")))
            }));
        });
    }
    results
}

/// What tells whether a write that failed left the file at `path` as it
/// was: its length, its times and, where there is one, its inode, which a
/// file renamed into its place doesn't share. `None` when it can't be told.
fn file_stamp(path: &Path) -> Option<(u64, std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some((meta.len(), meta.modified().ok()?, inode))
}

/// Whether the file at `path` is still the one `before` was read from
/// ([`file_stamp`]), unchanged.
fn unchanged_since(path: &Path, before: Option<(u64, std::time::SystemTime, u64)>) -> bool {
    before.is_some() && file_stamp(path) == before
}

/// Whether the log at `path`, to which nobody else has written since `before`
/// was read from it ([`file_stamp`]), holds the same bytes again: an append
/// that failed took back what it wrote, which leaves another time. Any repair
/// of the log's end makes it longer or puts another file there.
fn taken_back_since(path: &Path, before: Option<(u64, std::time::SystemTime, u64)>) -> bool {
    let place = |stamp: Option<(u64, _, u64)>| stamp.map(|(len, _, inode)| (len, inode));
    before.is_some() && place(file_stamp(path)) == place(before)
}

/// Whether a sync failure must stop the command rather than warn: the
/// session was imported elsewhere, or another host's writes conflict with
/// this one's. Everything else (an unreachable bucket, a refused request)
/// leaves the local write standing and the push for later.
fn is_hard_sync_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<SessionMigrated>().is_some() || e.to_string().starts_with("session conflict:")
}

/// The refusal in `e`'s chain of causes, as a command reports it: the
/// session imported elsewhere or superseded. `None` for anything
/// else.
pub(crate) fn push_refusal_of(
    e: &anyhow::Error,
) -> Option<crate::session::store_context::PushRefusal> {
    use crate::session::store_context::PushRefusal;
    if let Some(migrated) = e.chain().find_map(|c| c.downcast_ref::<SessionMigrated>()) {
        return Some(PushRefusal {
            code: "session_migrated",
            message: migrated.to_string(),
            fields: serde_json::Value::Null,
        });
    }
    if let Some(superseded) = crate::engine::persistence::session_superseded(e) {
        return Some(PushRefusal {
            code: "session_superseded",
            message: superseded.to_string(),
            fields: crate::engine::persistence::superseded_fields(&superseded.fence),
        });
    }
    None
}

/// The bucket holds a session's `version.json` that doesn't parse: its
/// version is unknown, so nothing that would write over it is sent.
#[derive(Debug)]
pub(crate) struct VersionUnparseable {
    /// The record's key.
    key: String,
}

impl std::fmt::Display for VersionUnparseable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the bucket's version record {} doesn't parse, so its version is unknown",
            self.key
        )
    }
}

impl std::error::Error for VersionUnparseable {}

/// Why a push left objects owed: what the bucket's answer to the failed
/// request was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushReason {
    /// No answer, a refused connection or a failed TLS handshake, a
    /// timeout, throttling or a 5xx; or a bucket that answered while its
    /// copy of the state log changed under every try of the push
    /// ([`STATE_PUT_TRIES`]).
    Unreachable,
    /// A 401 or 403: the credentials were refused.
    CredentialsRejected,
    /// The object to push was read and can't stand as what it claims to be,
    /// so no request was made and a later flush can't change it: a compiled
    /// template that doesn't match the session's record.
    Refused,
    /// Another koto process on this host held the session's log or its version
    /// record past the wait. Only `koto session flush` gives it.
    ConcurrentAccess,
    /// The log's unfinished last line couldn't be cut off on this host, so the
    /// log stays owed. Only `koto session flush` gives it.
    LocalFailure,
}

impl PushReason {
    /// The reason a failed request gives, from
    /// [`crate::session::remote_feed::failure_class`].
    pub fn of(e: &S3Error) -> Self {
        use crate::session::remote_feed::{failure_class, FailureClass};
        match failure_class(e) {
            FailureClass::Denied => PushReason::CredentialsRejected,
            FailureClass::Unreachable | FailureClass::Timeout | FailureClass::Throttled => {
                PushReason::Unreachable
            }
        }
    }

    /// The reason in an error's chain: an [`S3Error`], or a
    /// [`BucketRequestFailed`] that rewrote one's message. `None` for a
    /// failure no bucket request made.
    pub fn in_chain(e: &anyhow::Error) -> Option<Self> {
        e.chain().find_map(|cause| {
            cause
                .downcast_ref::<S3Error>()
                .map(PushReason::of)
                .or_else(|| {
                    cause
                        .downcast_ref::<BucketRequestFailed>()
                        .map(|b| b.reason)
                })
        })
    }
}

/// Whether `e` is a bucket request that got no usable answer (no
/// connection, a timeout, a throttle or a 5xx), or a push whose copy in the
/// bucket changed under every try, which a retry can clear, rather than
/// refused credentials or an object that was read and is wrong.
pub(crate) fn is_network_failure(e: &anyhow::Error) -> bool {
    use crate::session::remote_feed::FailureClass;
    match e.chain().find_map(|c| c.downcast_ref::<BucketReadFailed>()) {
        Some(read) => read.class() != FailureClass::Denied,
        None => PushReason::in_chain(e) == Some(PushReason::Unreachable),
    }
}

/// A push that didn't leave the bucket holding everything this host wrote
/// (DESIGN-koto-cloud-write-integrity, Decision 3). `owed` is what the
/// session's owed record ([`crate::session::owed::owed`]) lists once the
/// push stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushFailure {
    /// The bucket couldn't be reached, refused the credentials, or held a
    /// copy of the state log that kept changing under the push.
    Owed {
        reason: PushReason,
        owed: Vec<crate::session::owed::OwedObject>,
    },
    /// This host's copy can't be pushed over the bucket's: the two state
    /// logs diverged, each with an event the other lacks, or the bucket's
    /// version record has moved past the one this host last synced.
    Conflict {
        owed: Vec<crate::session::owed::OwedObject>,
    },
}

impl PushFailure {
    /// The typed failure an error carries, when a push made it
    /// ([`FailedPush`]).
    pub fn of(e: &anyhow::Error) -> Option<&PushFailure> {
        e.downcast_ref::<FailedPush>().map(|f| &f.failure)
    }

    /// What the bucket is owed.
    pub fn owed(&self) -> &[crate::session::owed::OwedObject] {
        match self {
            PushFailure::Owed { owed, .. } | PushFailure::Conflict { owed } => owed,
        }
    }

    /// The same failure with `owed` as its list.
    fn with_owed(self, owed: Vec<crate::session::owed::OwedObject>) -> Self {
        match self {
            PushFailure::Owed { reason, .. } => PushFailure::Owed { reason, owed },
            PushFailure::Conflict { .. } => PushFailure::Conflict { owed },
        }
    }
}

/// A [`PushFailure`] travelling as an error, beside the error the push
/// failed with. It reads exactly as that error does, its message and its
/// chain of causes, so a caller that prints or string-matches the error
/// sees what it saw before the failure was typed; [`PushFailure::of`]
/// gets the typed failure back.
#[derive(Debug)]
pub struct FailedPush {
    pub failure: PushFailure,
    cause: anyhow::Error,
}

impl FailedPush {
    /// Whether no push failed: each was confirmed, and something is owed all
    /// the same.
    pub(crate) fn only_still_owed(&self) -> bool {
        self.cause.is::<StillOwed>()
    }
}

impl std::fmt::Display for FailedPush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The cause's own message only: its causes follow through
        // `source`, which is how `{:#}` prints them.
        std::fmt::Display::fmt(&*self.cause, f)
    }
}

impl std::error::Error for FailedPush {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.source()
    }
}

/// A failed bucket request whose message was written without the
/// [`S3Error`] (to drop a URL's credentials, say), keeping the
/// [`PushReason`] the error would have given.
#[derive(Debug)]
pub struct BucketRequestFailed {
    pub reason: PushReason,
    message: String,
}

impl BucketRequestFailed {
    /// `message` as an error carrying `e`'s reason.
    pub fn error(e: &S3Error, message: String) -> anyhow::Error {
        Self::with_reason(PushReason::of(e), message)
    }

    /// `message` as an error carrying `reason`.
    pub fn with_reason(reason: PushReason, message: String) -> anyhow::Error {
        anyhow::Error::new(Self { reason, message })
    }
}

impl std::fmt::Display for BucketRequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BucketRequestFailed {}

/// The test seam that stops a process after its local write and before its
/// push sends a request, as a process killed there would stop, in the
/// pattern of the other `KOTO_TEST_*` hooks: a debug build reads it, a
/// release build never does.
const PUSH_FAULT_ENV: &str = "KOTO_TEST_PUSH_FAULT";

/// A debug build's stop point ([`crate::test_hold`]) at the same place, for a
/// push that goes on.
const PUSH_HOLD_ENV: &str = "KOTO_TEST_PUSH_HOLD";

/// Stop here when [`PUSH_FAULT_ENV`] is `before_push`: no destructor runs.
/// The command's first push waits here when [`PUSH_HOLD_ENV`] names a file.
fn crash_before_push() {
    static HELD: std::sync::Once = std::sync::Once::new();
    if let Some(file) = crate::test_hold::file_in(PUSH_HOLD_ENV) {
        HELD.call_once(|| crate::test_hold::wait_at(&file, ""));
    }
    if cfg!(debug_assertions) && std::env::var(PUSH_FAULT_ENV).as_deref() == Ok("before_push") {
        eprintln!("{}: stopping before the push", PUSH_FAULT_ENV);
        crate::exit::crash(86);
    }
}

/// How a state push that failed has always been reported: a refusal as an
/// error, anything else as a warning; neither stops the command.
fn print_state_push_error(e: &anyhow::Error) {
    if is_hard_sync_error(e) {
        eprintln!("error: cloud sync: {:#}", e);
    } else {
        eprintln!("warning: cloud sync failed for state upload: {:#}", e);
    }
}

/// [`CloudBackend::push_state_after_write`]'s result with an owed push
/// failure set aside: the write is in this host's copy, so it isn't the
/// write's error. The failure was noted for the command when it was typed
/// ([`crate::session::store_context::note_push_failure`]), and the command
/// reports it, with what is owed, where it prints its answer; the stderr
/// line is for a person reading along. A conflict and every refusal stay
/// errors, as before.
fn discard_owed(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(e) if matches!(PushFailure::of(&e), Some(PushFailure::Owed { .. })) => {
            eprintln!("warning: cloud sync failed for state upload: {:#}", e);
            Ok(())
        }
        other => other,
    }
}

/// Whether `key` is the migration marker of the session whose objects live
/// under `session_prefix` (`<prefix>/<id>/`). Exactly that key: a context
/// key that happens to be named `migrated.json` lives under `ctx/` and is
/// not one.
fn is_migration_marker(session_prefix: &str, key: &str) -> bool {
    key.strip_prefix(session_prefix) == Some(MIGRATED_MARKER)
}

/// `<sessions>/.takeover-<id>`: where a same-host import of `id` stages the
/// new session, and where the source's old copy sits after the exchange
/// until the import deletes it. Its presence means the import of `id` has
/// not finished. Hidden from listings, and no session can be named like it
/// (a session name starts with a letter).
pub(crate) fn takeover_dir(sessions_base: &Path, id: &str) -> PathBuf {
    sessions_base.join(format!(".takeover-{}", id))
}

/// Refuse to write `remote` over the local state file at `state_path` when
/// the two are the two sides of an import: different session ids, and one
/// log's latest `session_imported` names the other's id as its source.
fn refuse_cross_import_pull(id: &str, state_path: &Path, remote: &[u8]) -> anyhow::Result<()> {
    let Ok(local) = std::fs::read(state_path) else {
        return Ok(());
    };
    let (Some(local_id), Some(remote_id)) = (header_session_id(&local), header_session_id(remote))
    else {
        return Ok(());
    };
    if local_id == remote_id || local_id.is_empty() || remote_id.is_empty() {
        return Ok(());
    }
    let imports =
        |log: &[u8], other: &str| ImportedAs::read(log).is_some_and(|i| i.from_session_id == other);
    if imports(remote, &local_id) || imports(&local, &remote_id) {
        anyhow::bail!(
            "refusing to pull session '{}' from the bucket over the local copy at {}: one is \
             the session the other was imported into (local session id {}, bucket session id \
             {}); run koto from the workspace the import went to",
            id,
            state_path.display(),
            local_id,
            remote_id
        );
    }
    Ok(())
}

/// The workspace a state log's header anchors it in: its origin anchor,
/// else its execution directory.
fn header_anchor(state: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(state);
    let line = text.lines().find(|l| !l.trim().is_empty())?;
    let header: serde_json::Value = serde_json::from_str(line).ok()?;
    header
        .pointer("/origin/anchor")
        .or_else(|| header.get("execution_dir"))?
        .as_str()
        .map(str::to_string)
}

#[cfg(test)]
thread_local! {
    /// A unit test's stand-in for the enclosing tick's session
    /// ([`reentrancy::enclosing_tick`]), kept to the test's own thread so a
    /// test running beside it never sees it, as it would an environment
    /// variable.
    static TEST_ENCLOSING_TICK: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// The tick this process runs, and its id, once `koto next` minted it
/// ([`CloudBackend::mint_tick`]).
static MINTED_TICK: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// The id this process minted for its tick of `session`, if it did.
fn minted_tick(session: &str) -> Option<String> {
    MINTED_TICK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(s, _)| s == session)
        .map(|(_, id)| id.clone())
}

/// The first line of the file at `path`, without reading the rest: a state
/// log can run to megabytes and only its header is wanted.
fn first_line(path: &Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    Some(line)
}

/// The `session_id` in a state file's header line (its first non-empty
/// line), or `None` when the header doesn't parse or has none.
///
/// Deliberately looser than [`parse_source_log`]: the marker judge reads
/// the header with this first, to tell a target that is another session
/// (`Replaced`) or has no usable header (`Unknown`) from the right session
/// with a damaged log (`Unverified`). Reading it with the strict parser
/// would fold the first two into the third.
/// Where a session's home pointer lives under a prefix it was set to run
/// in: `<prefix>/<name>/koto/home`. Outside the session's manifest, so no
/// sync copies it or counts it as context.
pub(crate) const HOME_POINTER: &str = "koto/home";

/// The bucket key of session `id`'s home pointer under `prefix`.
fn home_pointer_key(prefix: &str, id: &str) -> String {
    format!("{prefix}/{}/{HOME_POINTER}", session_part(id))
}

/// What a home pointer holds: the prefix of the session's own copy and the
/// session's id, which the copy there must carry to be taken.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct HomePointer {
    pub(crate) home: String,
    pub(crate) session_id: String,
}

/// One GET of a lookup's, of `key`, or of its first `upto` bytes: each ask
/// bounded ([`bounded_ask`]) and asked again as [`asked_retrying_within`]
/// asks. `Ok(None)` is a 404.
fn lookup_get(
    run: LookupRun,
    bucket: &GatedBucket,
    key: &str,
    upto: Option<u64>,
) -> anyhow::Result<Option<Vec<u8>>> {
    let answer = asked_retrying_within(
        run,
        |wait| {
            let bucket = bucket.clone();
            let key = key.to_string();
            bounded_ask(run, wait, move || {
                let response = match upto {
                    Some(upto) => bucket.get_object_range(&key, 0, Some(upto)),
                    None => bucket.get_object(&key),
                };
                match response {
                    Ok(response) => match response.status_code() {
                        200 | 206 => Ok(Some(response.bytes().to_vec())),
                        404 => Ok(None),
                        status => Err(S3Error::HttpFailWithBody(
                            status,
                            String::from_utf8_lossy(response.bytes()).into_owned(),
                        )),
                    },
                    Err(e) if is_not_found(&e) => Ok(None),
                    Err(e) => Err(e),
                }
            })
        },
        is_transient,
    );
    answer.map_err(|e| {
        anyhow::anyhow!(
            "GET {key} failed: {}",
            without_url_userinfo(&e.into_error().to_string())
        )
    })
}

fn header_session_id(state: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(state);
    let line = text.lines().find(|l| !l.trim().is_empty())?;
    let header: serde_json::Value = serde_json::from_str(line).ok()?;
    header.get("session_id")?.as_str().map(str::to_string)
}

/// Whether a bucket copy found under a home `via` that isn't this
/// directory's own is the session's own, given the non-empty `session_id`s
/// of the local header and of the copy's. One that carries another id is a
/// different session under the name, and is neither read nor written. With
/// either id missing, a recorded home is trusted, but a located one isn't:
/// nothing else says the copy its listing found is this session's.
fn copy_is_own(local_id: Option<&str>, remote_id: Option<&str>, via: HomeSource) -> bool {
    match (local_id, remote_id) {
        (Some(local_id), Some(remote_id)) => local_id == remote_id,
        _ => via != HomeSource::Located,
    }
}

/// Build the refusal a marker's bytes describe for session `id`.
///
/// Read leniently: a field that is missing or of another shape reads as
/// `unknown` rather than failing, because the refusal must hold whatever a
/// marker's writer put in it.
fn migrated_from_marker(id: &str, bytes: &[u8]) -> SessionMigrated {
    SessionMigrated {
        name: id.to_string(),
        target: marker_target_field(bytes, "session"),
        workspace: marker_target_field(bytes, "workspace"),
    }
}

/// The string field `name` of a marker's `target`, read leniently: a marker
/// that doesn't parse, or a field that is missing or of another shape,
/// reads as `unknown`.
fn marker_target_field(bytes: &[u8], name: &str) -> String {
    marker_target_str(bytes, name).unwrap_or_else(|| "unknown".to_string())
}

/// The string field `name` of a marker's `target` (`session`, `session_id`,
/// `workspace` or `prefix`); `None` when the marker doesn't parse or the
/// field is missing or of another shape.
pub(crate) fn marker_target_str(bytes: &[u8], name: &str) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|m| m.get("target")?.get(name)?.as_str().map(str::to_string))
}

/// An in-memory S3 stand-in and the fixtures that point a `CloudBackend` at
/// it, shared by the tests here and by the CLI tests that run a command
/// against a cloud-backed session.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use s3::creds::Credentials;
    use s3::{Bucket, Region};

    use super::CloudBackend;
    use crate::engine::types::StateFileHeader;
    use crate::session::local::LocalBackend;
    use crate::session::state_file_name;

    /// The key prefix `cloud_backend_at` gives its backend, of the shape
    /// `repo_id` derives, so a header recording it is the session's home.
    pub(crate) const PREFIX: &str = "7e57000000000000";

    /// One request the endpoint answered: method, path (query stripped),
    /// body, and the prefix it lists when it is a listing.
    #[derive(Debug, Clone)]
    pub(crate) struct Request {
        pub(crate) method: String,
        pub(crate) path: String,
        pub(crate) body: Vec<u8>,
        pub(crate) listing: Option<String>,
    }

    /// A running endpoint: its URL and every request it has answered.
    pub(crate) struct Endpoint {
        pub(crate) url: String,
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Endpoint {
        /// Every request answered so far, in arrival order.
        pub(crate) fn requests(&self) -> Vec<Request> {
            self.requests.lock().unwrap().clone()
        }

        /// The body of the last PUT whose path ends with `suffix`.
        pub(crate) fn last_put(&self, suffix: &str) -> Option<Vec<u8>> {
            self.requests()
                .into_iter()
                .rev()
                .find(|r| r.method == "PUT" && r.path.ends_with(suffix))
                .map(|r| r.body)
        }
    }

    /// A ListObjectsV2 body naming `keys`, as rust-s3 parses it.
    pub(crate) fn list_body(keys: &[String]) -> Vec<u8> {
        let tagged: Vec<(String, String)> =
            keys.iter().map(|k| (k.clone(), String::new())).collect();
        list_body_tagged(&tagged)
    }

    /// [`list_body`] with each key's ETag; an empty one is left out.
    pub(crate) fn list_body_tagged(keys: &[(String, String)]) -> Vec<u8> {
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult>\
             <Name>test-bucket</Name><IsTruncated>false</IsTruncated>",
        );
        for (key, etag) in keys {
            let etag = if etag.is_empty() {
                String::new()
            } else {
                format!("<ETag>\"{}\"</ETag>", etag)
            };
            xml.push_str(&format!(
                "<Contents><Key>{}</Key><LastModified>2026-01-01T00:00:00.000Z</LastModified>\
                 {}<Size>1</Size></Contents>",
                key, etag
            ));
        }
        xml.push_str("</ListBucketResult>");
        xml.into_bytes()
    }

    /// The ETag the endpoint gives `bytes`: a hash of the content, so a
    /// changed object gets a new one.
    pub(crate) fn etag_of(bytes: &[u8]) -> String {
        crate::session::sync_stamp::sha256_hex(bytes)[..16].to_string()
    }

    /// The key a stored object answers a listing of `prefix` with, when it
    /// falls under it. Objects are stored under the end of their path:
    /// a seeded `/wf/koto-wf.state.jsonl`, or a PUT's whole
    /// `/test-bucket/<key>`. The stored name is lined up with the end of
    /// `/test-bucket/<prefix>` at the longest overlap, and what follows the
    /// overlap is the rest of the key.
    pub(crate) fn listed_key(prefix: &str, name: &str) -> Option<String> {
        let full = format!("/test-bucket/{}", prefix);
        (1..=name.len())
            .rev()
            .filter(|&j| name.is_char_boundary(j))
            .find(|&j| full.ends_with(&name[..j]))
            .map(|j| format!("{}{}", prefix, &name[j..]))
    }

    /// The `prefix` of a ListObjectsV2 request target, or `None` when the
    /// target isn't a listing.
    pub(crate) fn listing_prefix(target: &str) -> Option<String> {
        let query = target.split_once('?')?.1;
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        if !pairs.iter().any(|(k, v)| k == "list-type" && v == "2") {
            return None;
        }
        Some(
            pairs
                .into_iter()
                .find(|(k, _)| k == "prefix")
                .map(|(_, v)| v)
                .unwrap_or_default(),
        )
    }

    /// Serve `objects` from memory on a `127.0.0.1` port.
    ///
    /// A GET for a path ending in an object's name answers its bytes, and
    /// any other GET answers 404. A listing answers every stored object that
    /// falls under its prefix ([`listed_key`]): a listing of a session's
    /// prefix (the probe every read makes first) sees the objects seeded for
    /// it, and a listing of an object's whole key sees that object alone.
    /// Each listed object, each GET and each PUT's reply carries an ETag
    /// that hashes the content ([`etag_of`]). A PUT
    /// stores its body under its path, replacing whatever a GET of that
    /// path answered before, so a pull after a push reads back what was
    /// pushed. Every other request gets an empty 200. Each request is
    /// recorded, its path stripped of the query.
    ///
    /// rust-s3 retries a 404 once after a second's sleep, so seed every
    /// object a test GETs.
    pub(crate) fn serve(objects: Vec<(String, Vec<u8>)>) -> Endpoint {
        serve_with(objects, None)
    }

    /// [`serve`], answering every listing of a prefix that starts with
    /// `under` 503.
    pub(crate) fn serve_failing_listings(objects: Vec<(String, Vec<u8>)>, under: &str) -> Endpoint {
        serve_with(objects, Some(under.to_string()))
    }

    fn serve_with(objects: Vec<(String, Vec<u8>)>, failing: Option<String>) -> Endpoint {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            let mut objects = objects;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("");
                let path = target.split('?').next().unwrap_or("").to_string();
                let listing = listing_prefix(target);
                let listed = listing.clone();
                let mut etag = None;
                let (status, payload): (&str, Vec<u8>) = match (method.as_str(), listing) {
                    (_, Some(prefix))
                        if failing.as_ref().is_some_and(|f| prefix.starts_with(f)) =>
                    {
                        ("503 Service Unavailable", Vec::new())
                    }
                    (_, Some(prefix)) => {
                        let mut keys: Vec<(String, String)> = objects
                            .iter()
                            .filter_map(|(name, bytes)| {
                                Some((listed_key(&prefix, name)?, etag_of(bytes)))
                            })
                            .collect();
                        keys.sort();
                        keys.dedup_by(|a, b| a.0 == b.0);
                        ("200 OK", list_body_tagged(&keys))
                    }
                    ("GET", None) => match objects
                        .iter()
                        .find(|(name, _)| path.ends_with(name.as_str()))
                    {
                        Some((_, bytes)) => {
                            etag = Some(etag_of(bytes));
                            ("200 OK", bytes.clone())
                        }
                        None => ("404 Not Found", Vec::new()),
                    },
                    ("PUT", None) => {
                        objects.retain(|(name, _)| !path.ends_with(name.as_str()));
                        objects.push((path.clone(), body.clone()));
                        etag = Some(etag_of(&body));
                        ("200 OK", Vec::new())
                    }
                    _ => ("200 OK", Vec::new()),
                };
                let etag = etag
                    .map(|e| format!("ETag: \"{}\"\r\n", e))
                    .unwrap_or_default();
                recorded.lock().unwrap().push(Request {
                    method,
                    path,
                    body,
                    listing: listed,
                });
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(&payload);
            }
        });
        Endpoint {
            url: format!("http://{addr}"),
            requests,
        }
    }

    /// A `CloudBackend` storing sessions under `base_dir` and syncing to
    /// `endpoint` (path-style, under [`PREFIX`]).
    pub(crate) fn cloud_backend_at(base_dir: &Path, endpoint: String) -> CloudBackend {
        cloud_backend_under(base_dir, endpoint, PREFIX)
    }

    /// [`cloud_backend_at`] with `prefix` as its own.
    pub(crate) fn cloud_backend_under(
        base_dir: &Path,
        endpoint: String,
        prefix: &str,
    ) -> CloudBackend {
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint,
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials)
            .unwrap()
            .with_path_style();
        let local = LocalBackend::with_base_dir(base_dir.to_path_buf());
        CloudBackend::with_parts(local, bucket, prefix.to_string())
    }

    /// The suffix of the remote key holding `id`'s state file.
    pub(crate) fn state_key_suffix(id: &str) -> String {
        format!("/{}/{}/{}", PREFIX, id, state_file_name(id))
    }

    /// Write a header-only state file for `id` under `base_dir`, anchored at
    /// `execution_dir`, and return its bytes so a test can seed the remote
    /// copy with them (the state `koto init` would have pushed).
    pub(crate) fn seed_session(
        base_dir: &Path,
        id: &str,
        execution_dir: Option<PathBuf>,
    ) -> Vec<u8> {
        let session_dir = base_dir.join(id);
        std::fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            // Created under the test backend's own prefix, as `koto init`
            // under `cloud_backend_at` would record it, so its reads sync
            // whatever its anchor names (koto#457).
            origin: Some(crate::engine::types::SessionOrigin {
                anchor: base_dir.to_path_buf(),
                store: crate::engine::types::SessionStoreIdentity {
                    kind: "cloud".to_string(),
                    base: base_dir.to_path_buf(),
                    bucket: None,
                    prefix: Some(PREFIX.to_string()),
                },
                pointers: Vec::new(),
            }),
            execution_dir,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        crate::engine::persistence::append_header(&state_path, &header).unwrap();
        std::fs::read(&state_path).unwrap()
    }

    /// The header line of a state file's bytes.
    pub(crate) fn header_of(state: &[u8]) -> StateFileHeader {
        let text = std::str::from_utf8(state).expect("state file is UTF-8");
        let first = text.lines().next().expect("state file has a header line");
        serde_json::from_str(first).expect("header line parses")
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        cloud_backend_at, header_of, list_body, listing_prefix, seed_session, serve,
        state_key_suffix, Endpoint,
    };
    use super::*;
    use crate::engine::persistence::append_header;
    use crate::engine::types::StateFileHeader;
    use crate::session::context::ContextStore;
    use crate::session::SessionBackend;
    use std::fs;
    use tempfile::TempDir;

    /// The warning about names left out of a listing passes over koto's own
    /// probe folder by its exact name, and over nothing else.
    #[test]
    fn the_left_out_warning_passes_over_only_the_probe_folder() {
        let said = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            left_out(&names)
        };
        assert_eq!(said(&[]), None);
        assert_eq!(said(&[PROBE_FOLDER]), None);
        for other in [
            "a b",
            ".koto-probe2",
            ".koto-prob",
            "x.koto-probe",
            ".koto-probe ",
            ".Koto-probe",
            "..",
        ] {
            let alone = said(&[other]).expect("another name is warned about");
            assert!(alone.contains(&shown_name(other)), "{alone}");
            assert_eq!(said(&[PROBE_FOLDER, other]), Some(alone));
        }
    }

    /// An import refuses a source whose log has a background run no tick
    /// settled, and takes one whose every run was settled (PRD R24).
    #[test]
    fn an_unsettled_background_run_is_found_in_the_source_log() {
        use crate::engine::types::{BackgroundFinished, BackgroundStarted, Event, EventPayload};
        let event = |seq: u64, payload: EventPayload| Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        };
        let started = |id: &str| {
            EventPayload::BackgroundStarted(BackgroundStarted {
                state: "test".into(),
                run_id: id.into(),
                machine: "alpha".into(),
                boot_id: None,
                pool: Some("test-suite".into()),
                tick_override: false,
            })
        };
        let finished = |id: &str| {
            EventPayload::BackgroundFinished(BackgroundFinished {
                state: "test".into(),
                run_id: id.into(),
                outcome: "done".into(),
            })
        };
        let lines: Vec<String> = [
            event(1, started("r1")),
            event(2, finished("r1")),
            event(3, started("r2")),
        ]
        .iter()
        .map(|e| serde_json::to_string(e).unwrap())
        .collect();
        let events: Vec<Event> = lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            crate::engine::types::unsettled_background_run(&events).as_deref(),
            Some("r2")
        );
        assert_eq!(
            crate::engine::types::unsettled_background_run(&events[..2]),
            None
        );
    }

    /// What a failed add takes back is what it recorded itself. What another
    /// writer recorded after it stays: its marks, for the same key and for
    /// the manifest, and the write it counted.
    #[test]
    fn a_failed_add_takes_back_its_own_marks_and_no_others() {
        use crate::session::version::SessionVersion;
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let dir = tmp.path().join("s");
        std::fs::create_dir_all(&dir).unwrap();
        let path = backend.local_version_path("s");
        let version = |version| SessionVersion {
            version,
            last_sync_base: 3,
            machine_id: "m".to_string(),
        };
        let owed_manifest = || {
            owed::owed(&dir)
                .iter()
                .any(|o| o.object == OwedClass::ContextManifest)
        };
        let owed_keys = || sync_stamp::OwedKeys::load(&dir).unwrap();
        // An add of `k` as far as its content.
        let begin = || {
            version(4).save(&path).unwrap();
            let before = sync_stamp::mark_owed(&dir, "k", "mine").unwrap();
            WriteMarks {
                version: Some((Some(version(3)), version(4))),
                version_record: None,
                key: Some(("mine".to_string(), before)),
                manifest: owed::mark_new(&dir, OwedClass::ContextManifest).unwrap(),
            }
        };

        let marks = begin();
        backend.take_back_marks("s", "k", &marks);
        assert!(!owed_manifest());
        assert!(!owed_keys().owes("k"));
        assert_eq!(SessionVersion::load(&path).unwrap(), Some(version(3)));

        let marks = begin();
        sync_stamp::mark_owed(&dir, "k", "theirs").unwrap();
        owed::mark(&dir, OwedClass::ContextManifest).unwrap();
        version(5).save(&path).unwrap();
        backend.take_back_marks("s", "k", &marks);
        assert!(owed_manifest());
        assert!(owed_keys().owes("k"));
        assert_eq!(SessionVersion::load(&path).unwrap(), Some(version(5)));

        // The next failed add finds `k` owed at theirs, and leaves it so.
        let marks = begin();
        backend.take_back_marks("s", "k", &marks);
        assert!(owed_manifest());
        assert_eq!(
            sync_stamp::mark_owed(&dir, "k", "x").unwrap().unwrap(),
            "theirs"
        );
    }

    /// The log is replaced, not rewritten: a reader that has it open keeps
    /// the whole of what it was, and a write that stops leaves it.
    #[test]
    fn local_state_bytes_replace_the_log_whole() {
        use std::io::Read;
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        backend
            .write_local_state_bytes("s", b"the old log\n")
            .unwrap();
        let path = tmp.path().join("s").join(state_file_name("s"));
        let mut reader = std::fs::File::open(&path).unwrap();
        backend.write_local_state_bytes("s", b"new\n").unwrap();
        let mut read = String::new();
        reader.read_to_string(&mut read).unwrap();
        assert_eq!(read, "the old log\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    /// Create a CloudBackend backed by a temp directory and a bucket pointing
    /// at a fake endpoint. S3 operations will fail, exercising the non-fatal
    /// error handling paths.
    fn test_cloud_backend(base_dir: &Path) -> CloudBackend {
        let local = LocalBackend::with_base_dir(base_dir.to_path_buf());
        // Use a dummy bucket pointing at a non-routable endpoint.
        // All S3 calls will fail, which is fine -- we're testing that:
        //   1. Local operations succeed
        //   2. S3 failures are swallowed and logged to stderr
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: "http://192.0.2.1:19000".to_string(), // RFC 5737 TEST-NET
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials).unwrap();
        let mut backend = CloudBackend::with_parts(local, bucket, "test-prefix".to_string());
        // Every probe-path read fails here; a short deadline keeps a host
        // whose connects to it hang from waiting the full one.
        backend.probes.limits = test_limits(ms(500), ms(500), 1);
        backend
    }

    #[test]
    fn begin_tick_without_a_minted_tick_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let backend = test_cloud_backend(dir.path());
        let id = "begin-tick-never-minted";
        let session_dir = backend.local.session_dir(id);
        std::fs::create_dir_all(&session_dir).unwrap();
        backend.begin_tick(id);
        assert_eq!(sync_stamp::tick_id(&session_dir), None);
    }

    /// A push stamps the current tick without a listing in hand (`put_state`
    /// drops it first), and the rest of the tick trusts that stamp's manifest
    /// ETag without asking the bucket. A flush pushes without pulling, so the
    /// ETag may be one no listing of this tick showed: the push drops it
    /// unless the stamp it replaces already carried the current tick.
    #[test]
    fn a_push_keeps_a_manifest_etag_only_when_its_tick_checked_it() {
        let dir = tempfile::tempdir().unwrap();
        let backend = test_cloud_backend(dir.path());
        let id = "push-manifest-etag-tick";
        let session_dir = backend.local.session_dir(id);
        std::fs::create_dir_all(&session_dir).unwrap();
        sync_stamp::write_tick_id(&session_dir, "tick-now");
        TEST_ENCLOSING_TICK.with(|t| *t.borrow_mut() = Some(id.to_string()));
        for (verified, kept) in [("tick-before", false), ("tick-now", true)] {
            Stamp {
                state_key: backend.state_key(id),
                manifest_etag: Some("\"manifest-seen-earlier\"".to_string()),
                verified_tick: Some(verified.to_string()),
                ..Stamp::default()
            }
            .save(&session_dir);
            backend.record_synced(id, Some("\"state-pushed\""), b"pushed bytes", false);
            let stamp = backend.stamp(id).unwrap();
            assert_eq!(stamp.verified_tick.as_deref(), Some("tick-now"));
            assert_eq!(
                stamp.manifest_etag.is_some(),
                kept,
                "a push over a stamp verified in {verified}: manifest_etag {:?}",
                stamp.manifest_etag
            );
        }
        TEST_ENCLOSING_TICK.with(|t| *t.borrow_mut() = None);
    }

    /// Helper: write a minimal state file header into a session directory.
    fn write_state_file(base_dir: &Path, id: &str, created_at: &str) {
        let session_dir = base_dir.join(id);
        fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: created_at.to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        append_header(&state_path, &header).unwrap();
    }

    // -- SessionBackend: create delegates to local --

    #[test]
    fn create_delegates_to_local() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let path = backend.create("myworkflow").unwrap();
        assert!(path.is_dir());
        assert_eq!(path, tmp.path().join("myworkflow"));
    }

    #[test]
    fn create_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let p1 = backend.create("wf").unwrap();
        let p2 = backend.create("wf").unwrap();
        assert_eq!(p1, p2);
    }

    // -- SessionBackend: session_dir --

    #[test]
    fn session_dir_delegates_to_local() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        assert_eq!(backend.session_dir("wf"), tmp.path().join("wf"));
    }

    // -- SessionBackend: exists checks local first --

    #[test]
    fn exists_true_when_local_state_file_present() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "present", "2026-01-01T00:00:00Z");
        assert!(backend.exists("present"));
    }

    #[test]
    fn exists_false_when_neither_local_nor_s3() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // S3 call will fail (unreachable endpoint) and return false.
        assert!(!backend.exists("ghost"));
    }

    // -- SessionBackend: cleanup deletes the bucket's copy, then the local one --

    fn unconfirmed(e: &anyhow::Error) -> &RemovalUnconfirmed {
        e.downcast_ref::<RemovalUnconfirmed>()
            .unwrap_or_else(|| panic!("not a removal_unconfirmed refusal: {e:#}"))
    }

    #[test]
    fn cleanup_with_an_unreachable_bucket_keeps_the_local_copy() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "doomed", "2026-01-01T00:00:00Z");
        assert!(tmp.path().join("doomed").exists());

        // The bucket's copy couldn't be listed, so nothing was deleted and
        // the local copy, what a retry starts from, stays.
        let e = backend.cleanup("doomed").unwrap_err();
        assert_eq!(unconfirmed(&e).reason, RemovalReason::ListingFailed);
        assert!(tmp
            .path()
            .join("doomed")
            .join(state_file_name("doomed"))
            .exists());
    }

    #[test]
    fn cleanup_of_a_missing_session_is_unconfirmed_while_the_bucket_cant_be_listed() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // No local copy, but the bucket may still hold one under the name:
        // a cleanup that can't list it can't say the session is gone.
        let e = backend.cleanup("ghost").unwrap_err();
        assert_eq!(unconfirmed(&e).reason, RemovalReason::ListingFailed);
    }

    #[test]
    fn cleanup_with_a_required_class_owed_refuses_before_any_request() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "owing", "2026-01-01T00:00:00Z");
        let dir = tmp.path().join("owing");
        owed::mark(&dir, OwedClass::StateLog).unwrap();

        // Refused from the owed record alone: the unreachable endpoint
        // would make any request take its connect timeout.
        let started = std::time::Instant::now();
        let e = backend.cleanup("owing").unwrap_err();
        assert!(started.elapsed() < ms(400), "{:?}", started.elapsed());
        let refusal = unconfirmed(&e);
        assert_eq!(refusal.reason, RemovalReason::Owed);
        assert!(refusal
            .owed
            .contains(&owed::OwedObject::class(OwedClass::StateLog)));
        assert!(dir.join(state_file_name("owing")).exists());
    }

    #[test]
    fn a_session_of_another_store_gets_no_request_under_its_prefix() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "elsewhere-store", "2026-01-01T00:00:00Z");
        crate::session::store_context::set_offline_session("elsewhere-store");

        // Refused from this process's own state: the unreachable endpoint
        // would make any request take its connect timeout.
        let started = std::time::Instant::now();
        let key = format!("{}ctx/k", backend.session_prefix("elsewhere-store"));
        assert!(backend.delete_object(&key).is_err());
        assert!(backend.put_object(&key, b"x").is_err());
        let e = backend
            .delete_remote_session_checked("elsewhere-store")
            .unwrap_err();
        assert_eq!(unconfirmed(&e).reason, RemovalReason::Offline);
        assert!(started.elapsed() < ms(400), "{:?}", started.elapsed());
    }

    // -- SessionBackend: init_state_file keeps the local init and notes what the bucket is owed --

    #[test]
    fn init_state_file_keeps_the_local_init_and_notes_the_unconfirmed_push() {
        use crate::engine::types::{Event, EventPayload};

        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-04-13T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let events = vec![Event {
            seq: 1,
            timestamp: "2026-04-13T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/tmp/tpl.md".to_string(),
                variables: Default::default(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];

        // The push fails (unreachable endpoint). The local init stands, the
        // log and template are owed, and the failure is noted, typed, for
        // the command to report in place of its answer.
        backend
            .init_state_file("wf", header.clone(), events)
            .unwrap();
        assert!(backend.exists("wf"));
        let got = backend.read_header("wf").unwrap();
        assert_eq!(got.workflow, "wf");
        let owed = owed::owed(&tmp.path().join("wf"));
        for class in [
            OwedClass::StateLog,
            OwedClass::Template,
            OwedClass::VersionRecord,
        ] {
            assert!(
                owed.contains(&owed::OwedObject::class(class)),
                "{class:?} not in {owed:?}"
            );
        }
        assert_eq!(
            crate::session::store_context::noted_push_failure("wf"),
            Some(crate::session::store_context::NotedPush::Owed(
                PushReason::Unreachable
            ))
        );
    }

    #[test]
    fn init_state_file_second_call_returns_collision() {
        use crate::engine::types::{Event, EventPayload};

        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-04-13T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let events = vec![Event {
            seq: 1,
            timestamp: "2026-04-13T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/tmp/tpl.md".to_string(),
                variables: Default::default(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        backend
            .init_state_file("wf", header.clone(), events.clone())
            .unwrap();
        let err = backend
            .init_state_file("wf", header, events)
            .expect_err("second init must fail");
        assert!(
            matches!(err, SessionError::Collision),
            "want SessionError::Collision, got: {:?}",
            err
        );
    }

    // -- SessionBackend: lock_state_file delegates to local --

    #[test]
    fn lock_state_file_delegates_to_local() {
        use crate::engine::types::{Event, EventPayload};

        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-04-13T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        let events = vec![Event {
            seq: 1,
            timestamp: "2026-04-13T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "/tmp/tpl.md".to_string(),
                variables: Default::default(),
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];
        backend.init_state_file("wf", header, events).unwrap();

        // First acquire succeeds; second observes contention. This
        // exercises the intra-host serialization guarantee that
        // CloudBackend is documented to provide.
        let _guard = backend.lock_state_file("wf").expect("first acquire");
        let err = backend
            .lock_state_file("wf")
            .expect_err("second acquire must contend");
        assert!(
            matches!(err, SessionError::Locked { .. }),
            "want SessionError::Locked, got: {:?}",
            err
        );
    }

    // -- SessionBackend: list returns local sessions --

    #[test]
    fn list_returns_local_sessions() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "beta", "2026-02-01T00:00:00Z");
        write_state_file(tmp.path(), "alpha", "2026-01-01T00:00:00Z");

        let sessions = backend.list().unwrap();
        // S3 list will fail silently, so we only get local sessions.
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "alpha");
        assert_eq!(sessions[1].id, "beta");
    }

    // -- SessionBackend: remote-only placeholder rows never carry a
    // template_source_status --
    //
    // `test_cloud_backend` points S3 at an unroutable address, so
    // `s3_list_sessions()` always returns empty in this test suite and the
    // remote-only merge branch in `list()` can't be exercised end-to-end.
    // Test the extracted `placeholder_session_info` helper directly instead.
    #[test]
    fn placeholder_session_info_has_no_template_source_status() {
        let info = placeholder_session_info("remote-only".to_string());
        assert_eq!(info.id, "remote-only");
        assert_eq!(
            info.template_source_status, None,
            "remote-only placeholder rows must always report None, regardless \
             of what a real session with this id might have recorded"
        );
    }

    // -- ContextStore: add writes locally then attempts sync --

    #[test]
    fn context_add_delegates_to_local() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"hello").unwrap();
        let retrieved = backend.get("sess", "scope.md").unwrap();
        assert_eq!(retrieved, b"hello");
    }

    // -- ContextStore: get pulls from remote if newer, then reads locally --

    #[test]
    fn context_get_reads_local_when_s3_unreachable() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"local-data").unwrap();
        // get() tries to pull from remote (fails silently), then reads local.
        let retrieved = backend.get("sess", "scope.md").unwrap();
        assert_eq!(retrieved, b"local-data");
    }

    // -- ContextStore: ctx_exists checks local first, falls back to remote --

    #[test]
    fn context_ctx_exists_true_when_local() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"data").unwrap();
        assert!(backend.ctx_exists("sess", "scope.md"));
    }

    #[test]
    fn context_ctx_exists_false_when_neither_local_nor_remote() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // S3 remote check will fail (unreachable), returns false.
        assert!(!backend.ctx_exists("sess", "missing.md"));
    }

    // -- ContextStore: remove delegates to local, then syncs delete --

    #[test]
    fn context_remove_delegates_to_local() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"data").unwrap();
        assert!(backend.ctx_exists("sess", "scope.md"));

        backend.remove("sess", "scope.md").unwrap();
        assert!(!backend.ctx_exists("sess", "scope.md"));
    }

    // -- ContextStore: list_keys merges local and remote --

    #[test]
    fn context_list_keys_returns_local_when_s3_unreachable() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "alpha.md", b"a").unwrap();
        backend.add("sess", "beta.md", b"b").unwrap();

        // remote_list_keys returns None (S3 unreachable), so only local keys.
        let keys = backend.list_keys("sess", None).unwrap();
        assert_eq!(keys, vec!["alpha.md", "beta.md"]);
    }

    // -- Whose copy a home holds --

    #[test]
    fn copy_is_own_when_both_ids_match() {
        for via in [HomeSource::Recorded, HomeSource::Located] {
            assert!(copy_is_own(Some("a"), Some("a"), via));
        }
    }

    #[test]
    fn copy_is_not_own_when_the_ids_differ() {
        for via in [HomeSource::Recorded, HomeSource::Located] {
            assert!(!copy_is_own(Some("a"), Some("b"), via));
        }
    }

    #[test]
    fn copy_missing_an_id_is_own_only_under_a_recorded_home() {
        for (local, remote) in [(Some("a"), None), (None, Some("a")), (None, None)] {
            assert!(copy_is_own(local, remote, HomeSource::Recorded));
            assert!(!copy_is_own(local, remote, HomeSource::Located));
        }
    }

    // -- S3 key construction --

    #[test]
    fn state_key_format() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        assert_eq!(
            backend.state_key("wf"),
            "test-prefix/wf/koto-wf.state.jsonl"
        );
    }

    #[test]
    fn session_prefix_format() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        assert_eq!(backend.session_prefix("wf"), "test-prefix/wf/");
    }

    // context_key and manifest_key construction is tested indirectly through
    // sync module functions that build the same S3 key format.

    // -- Failed S3 requests: the local copy stands, a failed push is owed and noted --

    #[test]
    fn sync_push_state_with_no_state_file_owes_and_notes_nothing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // No state file exists: nothing to push, so nothing is owed.
        backend.sync_push_state("nonexistent");
        assert!(owed::owed(&tmp.path().join("nonexistent")).is_empty());
        assert_eq!(
            crate::session::store_context::noted_push_failure("nonexistent"),
            None
        );
    }

    #[test]
    fn sync_push_state_on_s3_failure_owes_the_log_and_notes_the_failure() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let path = tmp.path().join("wf").join(state_file_name("wf"));
        let before = std::fs::read(&path).unwrap();
        // The upload fails (unreachable endpoint): the local log is kept as
        // it was, the log is owed, and the failure is noted, typed.
        backend.sync_push_state("wf");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let owed = owed::owed(&tmp.path().join("wf"));
        assert!(
            owed.contains(&owed::OwedObject::class(OwedClass::StateLog)),
            "{owed:?}"
        );
        assert_eq!(
            crate::session::store_context::noted_push_failure("wf"),
            Some(crate::session::store_context::NotedPush::Owed(
                PushReason::Unreachable
            ))
        );
    }

    #[test]
    fn a_remote_delete_whose_listing_fails_owes_nothing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // The listing fails: the delete is unconfirmed, and since a delete
        // is no push, nothing is owed or noted.
        let e = backend.delete_remote_session_checked("wf").unwrap_err();
        assert_eq!(unconfirmed(&e).reason, RemovalReason::ListingFailed);
        assert!(owed::owed(&tmp.path().join("wf")).is_empty());
        assert_eq!(
            crate::session::store_context::noted_push_failure("wf"),
            None
        );
    }

    #[test]
    fn sync_push_context_with_no_file_owes_nothing() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // No file: nothing goes up, so nothing is owed.
        sync::push_context_key(
            &backend.local,
            &backend.bucket,
            &backend.prefix,
            "sess",
            "missing.md",
            &backend.manifest_cache,
        );
        assert!(owed::owed(&tmp.path().join("sess")).is_empty());
    }

    // -- Sync: a pull from an unreachable bucket keeps the local copy --

    #[test]
    fn sync_pull_on_s3_failure_keeps_the_local_copy() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        fs::create_dir_all(tmp.path().join("sess")).unwrap();

        backend.add("sess", "scope.md", b"local").unwrap();
        // An unreachable bucket listed no manifest: the pull leaves the
        // local copy standing, and local data is unaffected.
        let pulled = sync::pull_context_if_newer(
            &backend.local,
            &backend.bucket,
            &backend.prefix,
            "sess",
            "scope.md",
            &backend.manifest_cache,
            sync::Listing::Unknown,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(pulled, sync::Pull::Unchanged);
        let data = backend.local.get("sess", "scope.md").unwrap();
        assert_eq!(data, b"local");
    }

    // -- read_events_local reads the local file with no pull --

    #[test]
    fn read_events_local_makes_no_s3_request() {
        use std::net::TcpListener;

        let tmp = TempDir::new().unwrap();
        // An S3 endpoint that accepts connections but never answers: any
        // pull attempt would show up as a pending connection.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials).unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let backend = CloudBackend::with_parts(local, bucket, "test-prefix".to_string());

        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        backend
            .local
            .append_event(
                "wf",
                &crate::engine::types::EventPayload::Transitioned {
                    from: None,
                    to: "start".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();

        let started = std::time::Instant::now();
        let (header, events) = backend.read_events_local("wf").unwrap();
        assert_eq!(header.workflow, "wf");
        assert_eq!(events.len(), 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        match listener.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("read_events_local contacted S3: {:?}", other.map(|_| ())),
        }
    }

    // -- Sync: a context delete against an unreachable bucket --

    #[test]
    fn sync_delete_context_on_s3_failure_returns() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        // The delete fails; nothing is owed or noted for it.
        sync::delete_context_key(
            &backend.local,
            &backend.bucket,
            &backend.prefix,
            "sess",
            "gone.md",
            &backend.manifest_cache,
        );
        assert!(owed::owed(&tmp.path().join("sess")).is_empty());
        assert_eq!(
            crate::session::store_context::noted_push_failure("sess"),
            None
        );
    }

    // -- Sync: remote_key_exists returns None when S3 is unreachable --

    #[test]
    fn remote_key_exists_returns_none_on_s3_failure() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let result = sync::remote_key_exists(
            &backend.bucket,
            &backend.prefix,
            "sess",
            "scope.md",
            &backend.manifest_cache,
        );
        assert!(result.is_none());
    }

    // -- Sync: remote_list_keys returns None when S3 is unreachable --

    #[test]
    fn remote_list_keys_returns_none_on_s3_failure() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        let result = sync::remote_list_keys(
            &backend.bucket,
            &backend.prefix,
            "sess",
            None,
            &backend.manifest_cache,
        );
        assert!(result.is_none());
    }

    // ------------------------------------------------------------------
    //  scenario-29: classify_reconciliation covers the three non-conflict
    //  auto paths plus the conflict path (Issue #19).
    // ------------------------------------------------------------------

    #[test]
    fn classify_auto_local_extends_remote_is_accept_local() {
        let remote = b"header\nevt1\n";
        let local = b"header\nevt1\nevt2\n";
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(local), Some(remote), "auto"),
            ChildResolution::AcceptedLocal
        );
    }

    #[test]
    fn classify_auto_remote_extends_local_is_accept_remote() {
        let local = b"header\nevt1\n";
        let remote = b"header\nevt1\nevt2\n";
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(local), Some(remote), "auto"),
            ChildResolution::AcceptedRemote
        );
    }

    #[test]
    fn classify_auto_equal_is_identical() {
        let bytes = b"header\nevt1\n";
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(bytes), Some(bytes), "auto"),
            ChildResolution::Identical
        );
    }

    #[test]
    fn classify_auto_divergent_is_conflict() {
        let local = b"header\nevtA\n";
        let remote = b"header\nevtB\n";
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(local), Some(remote), "auto"),
            ChildResolution::Conflict
        );
    }

    #[test]
    fn classify_skip_never_touches_bytes() {
        let a = b"aaa";
        let b = b"bbb";
        // skip must ignore bytes entirely — divergent, identical, and
        // missing all collapse to Skipped.
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(a), Some(b), "skip"),
            ChildResolution::Skipped
        );
        assert_eq!(
            CloudBackend::classify_reconciliation(None, None, "skip"),
            ChildResolution::Skipped
        );
    }

    #[test]
    fn classify_accept_remote_requires_remote_bytes() {
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(b"l"), Some(b"r"), "accept-remote"),
            ChildResolution::AcceptedRemote
        );
        assert!(matches!(
            CloudBackend::classify_reconciliation(Some(b"l"), None, "accept-remote"),
            ChildResolution::Errored { .. }
        ));
    }

    #[test]
    fn classify_accept_local_requires_local_bytes() {
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(b"l"), Some(b"r"), "accept-local"),
            ChildResolution::AcceptedLocal
        );
        assert!(matches!(
            CloudBackend::classify_reconciliation(None, Some(b"r"), "accept-local"),
            ChildResolution::Errored { .. }
        ));
    }

    #[test]
    fn classify_unknown_policy_errors() {
        assert!(matches!(
            CloudBackend::classify_reconciliation(Some(b"x"), Some(b"y"), "nonsense"),
            ChildResolution::Errored { .. }
        ));
    }

    #[test]
    fn classify_auto_one_side_missing_mirrors_the_other() {
        assert_eq!(
            CloudBackend::classify_reconciliation(Some(b"x"), None, "auto"),
            ChildResolution::AcceptedLocal
        );
        assert_eq!(
            CloudBackend::classify_reconciliation(None, Some(b"x"), "auto"),
            ChildResolution::AcceptedRemote
        );
        assert_eq!(
            CloudBackend::classify_reconciliation(None, None, "auto"),
            ChildResolution::Identical
        );
    }

    // ------------------------------------------------------------------
    //  reconcile_child: skip policy is the only path that doesn't need
    //  a reachable S3 endpoint. Other paths either depend on remote
    //  bytes (which the test backend cannot fetch) or on pushing, which
    //  the test backend cannot complete. For the full matrix see the
    //  classify_* tests above.
    // ------------------------------------------------------------------

    #[test]
    fn reconcile_child_skip_never_touches_files_or_network() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "child", "2026-01-01T00:00:00Z");
        let before =
            std::fs::read(tmp.path().join("child").join(state_file_name("child"))).unwrap();

        let outcome = backend.reconcile_child("child", "skip");
        assert_eq!(outcome, ChildResolution::Skipped);

        let after = std::fs::read(tmp.path().join("child").join(state_file_name("child"))).unwrap();
        assert_eq!(before, after, "skip policy must leave local bytes intact");
    }

    #[test]
    fn reconcile_child_unknown_policy_errors() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "child", "2026-01-01T00:00:00Z");
        assert!(matches!(
            backend.reconcile_child("child", "garbage"),
            ChildResolution::Errored { .. }
        ));
    }

    // Regression for Issue #19 Blocker 3: a transient remote fetch
    // failure must surface as ChildResolution::Errored under `auto`, not
    // silently classify as AcceptedLocal and overwrite the remote.
    // test_cloud_backend points at an unreachable endpoint so the fetch
    // always Errs, letting us stand in for the transient-failure case.
    #[test]
    fn reconcile_child_auto_errors_on_transient_fetch_failure() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "child", "2026-01-01T00:00:00Z");
        let before =
            std::fs::read(tmp.path().join("child").join(state_file_name("child"))).unwrap();

        let outcome = backend.reconcile_child("child", "auto");
        match outcome {
            ChildResolution::Errored { .. } => {}
            other => panic!(
                "transient fetch failure must not produce AcceptedLocal under auto; got {:?}",
                other
            ),
        }

        // Local bytes are untouched; no AcceptedLocal write happened.
        let after = std::fs::read(tmp.path().join("child").join(state_file_name("child"))).unwrap();
        assert_eq!(
            before, after,
            "transient fetch failure must not mutate local state"
        );
    }

    // Blocker 3 companion: the same guarantee under `accept-remote`.
    // A transient fetch error must not appear to "succeed" via a
    // misclassified absent remote.
    #[test]
    fn reconcile_child_accept_remote_errors_on_transient_fetch_failure() {
        let tmp = TempDir::new().unwrap();
        let backend = test_cloud_backend(tmp.path());
        write_state_file(tmp.path(), "child", "2026-01-01T00:00:00Z");
        assert!(matches!(
            backend.reconcile_child("child", "accept-remote"),
            ChildResolution::Errored { .. }
        ));
    }

    // -- A cloud pull is a recorded write with writer `sync` --

    #[test]
    fn a_pull_records_writer_sync_in_the_store_and_the_log() {
        use crate::cache::sha256_hex;
        use crate::engine::types::EventPayload;
        use crate::session::context::{KeyMeta, Manifest};

        let content = b"pulled from the remote store".to_vec();
        let meta = |c: &[u8], writer: &str| KeyMeta {
            created_at: "2026-01-01T00:00:00Z".to_string(),
            size: c.len() as u64,
            hash: sha256_hex(c),
            writer: Some(writer.to_string()),
        };
        let mut manifest = Manifest::default();
        manifest
            .keys
            .insert("notes.md".to_string(), meta(&content, "agent"));
        manifest
            .keys
            .insert("remote-only.md".to_string(), meta(b"elsewhere", "agent"));
        let endpoint = serve(vec![
            (
                "/ctx/manifest.json".to_string(),
                serde_json::to_vec(&manifest).unwrap(),
            ),
            ("/ctx/notes.md".to_string(), content.clone()),
        ])
        .url;

        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let backend = cloud_backend_at(tmp.path(), endpoint);

        // A key only the remote store has reads its metadata from there.
        let remote = backend.meta("wf", "remote-only.md").expect("remote meta");
        assert_eq!(remote.hash, sha256_hex(b"elsewhere"));

        assert_eq!(backend.get("wf", "notes.md").unwrap(), content);

        let local_meta = backend.local.meta("wf", "notes.md").unwrap();
        assert_eq!(local_meta.writer.as_deref(), Some("sync"));

        // The read is made outside any tick of `wf`, so its pull is spooled
        // beside the session, as the read is, and the log is left alone
        // (koto#431).
        let (_, events) = backend.local.read_events("wf").unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(&e.payload, EventPayload::ContextAdded { .. })),
            "the pull is not in the read session's log"
        );
        let spool_lines = || {
            std::fs::read_to_string(
                backend
                    .local
                    .session_dir("wf")
                    .join(crate::session::read_spool::SPOOL_FILE),
            )
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .collect::<Vec<_>>()
        };
        let pulls: Vec<_> = spool_lines()
            .into_iter()
            .filter(|l| l["type"] == "context_added")
            .map(|l| (l["payload"]["hash"].clone(), l["payload"]["writer"].clone()))
            .collect();
        assert_eq!(
            pulls,
            vec![(sha256_hex(&content).into(), "sync".into())],
            "one spooled context_added with writer sync for the pull"
        );

        // A second read finds the hashes equal: no pull, nothing logged or
        // spooled for one.
        backend.get("wf", "notes.md").unwrap();
        let (_, again) = backend.local.read_events("wf").unwrap();
        assert_eq!(again.len(), events.len());
        assert_eq!(
            spool_lines()
                .iter()
                .filter(|l| l["type"] == "context_added")
                .count(),
            1
        );
    }

    // -- A header rewrite reaches the remote copy (koto#310) --

    #[test]
    fn rewrite_header_pushes_the_new_header_and_a_later_read_keeps_it() {
        let tmp = TempDir::new().unwrap();
        let seeded = seed_session(tmp.path(), "wf", None);
        let endpoint = serve(vec![(state_key_suffix("wf"), seeded)]);
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
        let anchor = tmp.path().join("anchor");

        backend
            .rewrite_header("wf", &|mut h| {
                h.execution_dir = Some(anchor.clone());
                h
            })
            .unwrap();

        let pushed = endpoint
            .last_put(&state_key_suffix("wf"))
            .expect("the rewrite pushed the state file");
        assert_eq!(header_of(&pushed).execution_dir, Some(anchor.clone()));

        // The next read finds the bucket holding what the rewrite pushed
        // (koto#428): it lists the session's prefix and fetches nothing,
        // and the rewrite survives.
        assert_eq!(
            backend.read_header("wf").unwrap().execution_dir,
            Some(anchor)
        );
        let last = endpoint.requests().pop().unwrap();
        assert_eq!(
            (
                last.method.as_str(),
                last.path.ends_with(&state_key_suffix("wf"))
            ),
            ("GET", false),
            "the read made no GET of the state file it pushed"
        );
    }

    /// What goes up after a header rewrite is the log as it was cut: whole
    /// lines and the mark.
    #[test]
    fn rewrite_header_pushes_no_unfinished_last_line() {
        let tmp = TempDir::new().unwrap();
        let mut torn = seed_session(tmp.path(), "wf", None);
        torn.extend_from_slice(br#"{"seq":1,"times"#);
        let state = tmp.path().join("wf").join(state_file_name("wf"));
        fs::write(&state, torn).unwrap();
        let endpoint = serve(Vec::new());
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());

        backend
            .rewrite_header("wf", &|mut h| {
                h.execution_dir = Some(tmp.path().join("anchor"));
                h
            })
            .unwrap();

        let pushed = endpoint
            .last_put(&state_key_suffix("wf"))
            .expect("the rewrite pushed the state file");
        assert_eq!(pushed, fs::read(&state).unwrap());
        let pushed = String::from_utf8(pushed).unwrap();
        assert!(pushed.ends_with('\n'), "{pushed}");
        let lines: Vec<&str> = pushed.lines().collect();
        assert_eq!(lines.len(), 2, "{pushed}");
        let mark: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(mark["type"], "log_tail_cut");
        assert_eq!(mark["payload"]["bytes"], 15);
        assert_eq!(mark["payload"]["after_seq"], 0);
    }

    /// While a batch another process opened holds the session's writes, the
    /// pull fetches nothing, so the cut a flush makes waits: the log is as it
    /// was and nothing more is owed for it.
    #[test]
    fn a_flush_cuts_nothing_beside_another_writers_open_batch() {
        let tmp = TempDir::new().unwrap();
        let mut torn = seed_session(tmp.path(), "wf", None);
        torn.extend_from_slice(br#"{"seq":1,"times"#);
        let state = tmp.path().join("wf").join(state_file_name("wf"));
        fs::write(&state, &torn).unwrap();
        let endpoint = serve(Vec::new());
        let other = cloud_backend_at(tmp.path(), endpoint.url.clone());
        drop(other.open_batch("wf").unwrap().unwrap());
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
        let _guard = backend.defer_writes_to("wf");
        let owed = owed::pending(&tmp.path().join("wf"), OwedClass::StateLog);

        let e = backend.cut_unfinished_line("wf").unwrap_err();

        assert!(e.downcast_ref::<TailNotCompared>().is_some(), "{e:#}");
        assert_eq!(fs::read(&state).unwrap(), torn);
        assert_eq!(
            owed::pending(&tmp.path().join("wf"), OwedClass::StateLog),
            owed
        );
    }

    // -- session.cloud.path_style --

    #[test]
    fn create_bucket_addresses_the_bucket_path_style_when_asked() {
        let mut config = CloudConfig {
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            bucket: Some("sessions".to_string()),
            region: Some("us-east-1".to_string()),
            access_key: Some("k".to_string()),
            secret_key: Some("s".to_string()),
            path_style: Some(true),
            marker_retain_days: None,
            check_window_secs: None,
        };
        let bucket = create_bucket(&config).unwrap();
        assert!(bucket.is_path_style());
        assert_eq!(bucket.url(), "http://127.0.0.1:9000/sessions");

        config.path_style = None;
        assert!(!create_bucket(&config).unwrap().is_path_style());
        config.path_style = Some(false);
        assert!(!create_bucket(&config).unwrap().is_path_style());
    }

    #[test]
    fn create_bucket_sets_the_request_timeout_explicitly() {
        let mut config = CloudConfig {
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            bucket: Some("sessions".to_string()),
            region: Some("us-east-1".to_string()),
            access_key: Some("k".to_string()),
            secret_key: Some("s".to_string()),
            path_style: Some(true),
            marker_retain_days: None,
            check_window_secs: None,
        };
        let sixty = Some(std::time::Duration::from_secs(60));
        let bucket = create_bucket(&config).unwrap();
        assert!(bucket.is_path_style());
        assert_eq!(bucket.request_timeout(), sixty, "path-style");

        for path_style in [None, Some(false)] {
            config.path_style = path_style;
            let bucket = create_bucket(&config).unwrap();
            assert!(!bucket.is_path_style());
            assert_eq!(bucket.request_timeout(), sixty, "{path_style:?}");
        }
    }

    #[test]
    fn a_lookup_bucket_bounds_its_requests_and_keeps_the_addressing() {
        let mut config = CloudConfig {
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            bucket: Some("sessions".to_string()),
            region: Some("us-east-1".to_string()),
            access_key: Some("k".to_string()),
            secret_key: Some("s".to_string()),
            path_style: Some(true),
            marker_retain_days: None,
            check_window_secs: None,
        };
        let ten = Some(std::time::Duration::from_secs(10));
        for path_style in [Some(true), None, Some(false)] {
            config.path_style = path_style;
            let bucket = create_bucket(&config).unwrap();
            let lookup = lookup_bucket(&bucket).unwrap();
            assert_eq!(lookup.request_timeout(), ten, "{path_style:?}");
            assert_eq!(lookup.is_path_style(), bucket.is_path_style());
            assert_eq!(lookup.url(), bucket.url(), "{path_style:?}");
            assert_eq!(
                bucket.request_timeout(),
                Some(std::time::Duration::from_secs(60)),
                "the backend's own bucket keeps its timeout"
            );
        }
    }

    // -- the lookup's ask deadline and end-to-end deadline (koto#645,
    // koto#635, koto#597) --

    fn ms(millis: u64) -> std::time::Duration {
        std::time::Duration::from_millis(millis)
    }

    /// Lookup limits for a test: `ask` per ask, the lookup's `deadline`,
    /// `fanout` workers, and request slots of the test's own, so no test
    /// shares the process-wide ones.
    fn test_limits(
        ask: std::time::Duration,
        deadline: std::time::Duration,
        fanout: usize,
    ) -> LookupLimits {
        LookupLimits {
            ask_deadline: ask,
            deadline,
            fanout,
            slots: Box::leak(Box::new(RequestSlots::new(LOOKUP_LIVE_REQUESTS))),
        }
    }

    /// `count` workspace prefixes, in sorted order.
    fn test_prefixes(count: usize) -> Vec<String> {
        (0..count).map(|i| format!("{i:016x}")).collect()
    }

    fn stand_in_miss() -> S3Error {
        timed_out("missed".to_string())
    }

    #[test]
    fn a_lookup_request_past_its_deadline_fails_as_transient_within_the_deadline() {
        // Stands in for a connect or a name lookup that never returns: the
        // request blocks on a channel nobody sends to. No network.
        let run = LookupRun::new(test_limits(ms(200), ms(200), 1));
        let (_keep, never) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        let got: Result<(), S3Error> = bounded_ask(run, ms(200), move || {
            let _ = never.recv();
            Ok(())
        });
        let took = started.elapsed();
        assert!(took < ms(450), "took {took:?}");
        let err = got.unwrap_err();
        assert!(
            matches!(&err, S3Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut),
            "{err:?}"
        );
        assert!(is_transient(&err), "{err}");
        assert!(err.to_string().contains("no answer within"), "{err}");
    }

    #[test]
    fn a_prompt_answer_passes_through_the_lookup_deadline() {
        let run = LookupRun::new(test_limits(ms(2000), ms(2000), 1));
        let answered: Result<u8, S3Error> = bounded_ask(run, ms(2000), || Ok(7));
        assert_eq!(answered.unwrap(), 7);

        let throttled: Result<(), S3Error> = bounded_ask(run, ms(2000), || {
            Err(S3Error::HttpFailWithBody(503, "SlowDown".to_string()))
        });
        let throttled = throttled.unwrap_err();
        assert!(
            matches!(throttled, S3Error::HttpFailWithBody(503, _)),
            "{throttled}"
        );
        assert!(is_transient(&throttled));

        let refused: Result<(), S3Error> = bounded_ask(run, ms(2000), || {
            Err(S3Error::HttpFailWithBody(403, "AccessDenied".to_string()))
        });
        let refused = refused.unwrap_err();
        assert!(
            matches!(refused, S3Error::HttpFailWithBody(403, _)),
            "{refused}"
        );
        assert!(!is_transient(&refused));
        assert_eq!(run.limits.slots.live(), 0);
    }

    #[test]
    fn a_lookup_request_that_panics_is_an_error_and_frees_its_slot() {
        let run = LookupRun::new(test_limits(ms(2000), ms(2000), 1));
        let got: Result<(), S3Error> =
            bounded_ask(run, ms(2000), || panic!("the stand-in request panicked"));
        assert!(got.is_err());
        let started = std::time::Instant::now();
        while run.limits.slots.live() != 0 && started.elapsed() < ms(1000) {
            std::thread::sleep(ms(10));
        }
        assert_eq!(
            run.limits.slots.live(),
            0,
            "the panicked request kept its slot"
        );
    }

    #[test]
    fn a_lookup_ask_waits_for_a_free_slot_and_fails_without_asking_when_none_frees() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let limits = LookupLimits {
            slots: Box::leak(Box::new(RequestSlots::new(2))),
            ..test_limits(ms(200), ms(200), 1)
        };
        let run = LookupRun::new(limits);
        // Two asks koto stops waiting for, whose requests stay blocked and
        // keep both slots until their senders go.
        let (release_first, first) = std::sync::mpsc::channel::<()>();
        let (_hold_second, second) = std::sync::mpsc::channel::<()>();
        for blocked in [first, second] {
            let missed: Result<(), S3Error> = bounded_ask(run, ms(100), move || {
                let _ = blocked.recv();
                Ok(())
            });
            assert!(missed.is_err());
        }
        assert_eq!(limits.slots.live(), 2);

        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        let started = std::time::Instant::now();
        let third: Result<(), S3Error> = bounded_ask(run, ms(200), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let took = started.elapsed();
        let err = third.unwrap_err();
        assert!(
            err.to_string()
                .contains("no free lookup request slot within"),
            "{err}"
        );
        assert!(is_transient(&err), "{err}");
        assert!(took < ms(450), "took {took:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 0, "asked without a slot");

        drop(release_first);
        let counter = Arc::clone(&asked);
        let fourth: Result<(), S3Error> = bounded_ask(run, ms(2000), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(fourth.is_ok(), "{fourth:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn asked_retrying_within_asks_three_times_then_stops_at_the_deadline() {
        let waits = Mutex::new(Vec::new());
        let ask = |wait: std::time::Duration| -> Result<(), S3Error> {
            waits.lock().unwrap().push(wait);
            Err(stand_in_miss())
        };

        // A deadline far off: three asks at the full wait.
        let run = LookupRun::new(test_limits(ms(200), ms(30_000), 1));
        let got = asked_retrying_within(run, ask, is_transient);
        assert!(matches!(got, Err(Unanswered::Failed(_))), "{got:?}");
        assert_eq!(*waits.lock().unwrap(), vec![ms(200); 3]);

        // The deadline is spent: no ask at all.
        waits.lock().unwrap().clear();
        let run = LookupRun::new(test_limits(ms(200), ms(0), 1));
        let got = asked_retrying_within(run, ask, is_transient);
        assert!(matches!(got, Err(Unanswered::NotAsked)), "{got:?}");
        assert!(waits.lock().unwrap().is_empty());

        // 100 ms left: one ask within it, and no backoff past it.
        waits.lock().unwrap().clear();
        let run = LookupRun::new(test_limits(ms(200), ms(100), 1));
        let started = std::time::Instant::now();
        let got = asked_retrying_within(run, ask, is_transient);
        let took = started.elapsed();
        assert!(matches!(got, Err(Unanswered::Failed(_))), "{got:?}");
        let asked = waits.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0] <= ms(100), "{asked:?}");
        assert!(took < ms(250), "slept past the deadline: {took:?}");
    }

    #[test]
    fn holds_among_names_every_prefix_that_failed() {
        let run = LookupRun::new(test_limits(ms(1000), ms(30_000), 4));
        let all = test_prefixes(10);
        let failing = [&all[7], &all[2], &all[5]];
        let got = holds_among(run, "wf", &all, |prefix, _| {
            if failing.iter().any(|p| p.as_str() == prefix) {
                Err(Unanswered::Failed("Got HTTP 503".to_string()))
            } else {
                Ok(false)
            }
        });
        let err = got.expect_err("a failed listing is never read as not held");
        let failed: Vec<&str> = err.failed.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            failed,
            vec![all[2].as_str(), all[5].as_str(), all[7].as_str()]
        );
        assert!(err.not_asked.is_empty(), "{:?}", err.not_asked);
        let message = err.to_string();
        assert!(message.starts_with("3 listings failed: "), "{message}");
        for at in [2, 5, 7] {
            let listing = format!("listing {}/wf/ failed: Got HTTP 503", all[at]);
            assert!(message.contains(&listing), "{message}");
        }
        assert!(!message.contains("not asked"), "{message}");
    }

    #[test]
    fn holds_among_keeps_one_failure_in_todays_words() {
        let run = LookupRun::new(test_limits(ms(1000), ms(30_000), 2));
        let all = test_prefixes(4);
        let got = holds_among(run, "wf", &all, |prefix, _| {
            if prefix == all[1] {
                Err(Unanswered::Failed(
                    "Got HTTP 503 with content 'x'".to_string(),
                ))
            } else {
                Ok(false)
            }
        });
        assert_eq!(
            got.unwrap_err().to_string(),
            format!(
                "listing {}/wf/ failed: Got HTTP 503 with content 'x'",
                all[1]
            )
        );
    }

    #[test]
    fn holds_among_names_at_most_ten_prefixes_then_counts_the_rest() {
        let run = LookupRun::new(test_limits(ms(1000), ms(30_000), 4));
        let all = test_prefixes(25);
        let got = holds_among(run, "wf", &all, |_, _| {
            Err(Unanswered::Failed("Got HTTP 503".to_string()))
        });
        let message = got.unwrap_err().to_string();
        assert!(message.starts_with("25 listings failed: "), "{message}");
        let mut last = 0;
        for prefix in &all[..10] {
            let at = message
                .find(&format!("listing {prefix}/wf/"))
                .unwrap_or_else(|| panic!("{prefix} isn't named: {message}"));
            assert!(at >= last, "{prefix} is out of order: {message}");
            last = at;
        }
        assert!(!message.contains(&all[10]), "{message}");
        assert!(message.ends_with("; and 15 more"), "{message}");
    }

    #[test]
    fn holds_among_stops_asking_at_the_deadline() {
        let run = LookupRun::new(test_limits(ms(1000), ms(500), 2));
        let all = test_prefixes(20);
        let answered = Mutex::new(Vec::new());
        let started = std::time::Instant::now();
        let got = holds_among(run, "wf", &all, |prefix, run| {
            let Some(wait) = run.wait() else {
                return Err(Unanswered::NotAsked);
            };
            // Answers after 300 ms, or fails at its wait when that is
            // shorter, as a bounded ask would.
            if wait < ms(300) {
                std::thread::sleep(wait);
                return Err(Unanswered::Failed(format!("no answer within {wait:?}")));
            }
            std::thread::sleep(ms(300));
            answered.lock().unwrap().push(prefix.to_string());
            Ok(false)
        });
        let took = started.elapsed();
        assert!(took < ms(650), "took {took:?}");
        // Every listing answers, only slowly: a sweep cut at the deadline
        // is never read as not held.
        let err = got.expect_err("a sweep cut at the deadline is never read as not held");
        assert!(!err.not_asked.is_empty(), "every prefix was asked: {err}");
        let mut seen: Vec<String> = answered.into_inner().unwrap();
        seen.extend(err.failed.iter().map(|(p, _)| p.clone()));
        seen.extend(err.not_asked.iter().cloned());
        seen.sort();
        assert_eq!(seen, all, "each prefix answered, failed or unasked once");
        assert!(err
            .to_string()
            .contains("not asked before koto stopped waiting at the lookup's 500ms deadline"));
    }

    #[test]
    fn a_hit_before_the_deadline_wins_over_prefixes_left_unasked() {
        let run = LookupRun::new(test_limits(ms(1000), ms(250), 2));
        let all = test_prefixes(20);
        let got = holds_among(run, "wf", &all, |prefix, _| {
            std::thread::sleep(ms(100));
            Ok(prefix == all[1])
        });
        assert!(matches!(got, Ok(true)), "{got:?}");
    }

    #[test]
    fn a_hit_wins_over_a_failed_listing_elsewhere() {
        let run = LookupRun::new(test_limits(ms(1000), ms(30_000), 2));
        let all = test_prefixes(6);
        let got = holds_among(run, "wf", &all, |prefix, _| {
            if prefix == all[1] {
                Err(Unanswered::Failed("Got HTTP 503".to_string()))
            } else {
                Ok(prefix == all[4])
            }
        });
        assert!(matches!(got, Ok(true)), "{got:?}");
    }

    #[test]
    fn a_lookup_listing_that_is_never_answered_is_abandoned_at_the_deadline() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // A loopback stub that accepts every connection and never answers,
        // keeping each one open with its request unread.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                kept.push(stream);
            }
        });
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: format!("http://{addr}"),
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials)
            .unwrap()
            .with_path_style();
        let bucket = lookup_bucket(&GatedBucket::new(bucket)).unwrap();
        let run = LookupRun::new(test_limits(ms(300), ms(30_000), 1));

        let started = std::time::Instant::now();
        let got = lookup_list(run, &bucket, "0000000000000005/wf/", Some("/"));
        let took = started.elapsed();
        assert!(took < ms(3000), "took {took:?}");
        match got {
            Err(Unanswered::Failed(e)) => {
                assert!(e.to_string().contains("no answer within"), "{e}");
            }
            Err(Unanswered::NotAsked) => panic!("the listing was never asked"),
            Ok(_) => panic!("the stub never answers"),
        }
        assert!(
            accepted.load(Ordering::SeqCst) >= 3,
            "{} connection(s) accepted",
            accepted.load(Ordering::SeqCst)
        );
    }

    // -- the probe path's reads (koto#605) --

    #[test]
    fn probe_limits_wait_one_full_ask_and_keep_slots_of_their_own() {
        let probe = LookupLimits::probe();
        assert_eq!(probe.ask_deadline, LOOKUP_REQUEST_TIMEOUT);
        assert_eq!(probe.ask_deadline, std::time::Duration::from_secs(10));
        assert_eq!(probe.deadline, PROBE_DEADLINE);
        assert_eq!(probe.deadline, std::time::Duration::from_secs(10));
        assert!(
            probe.deadline >= probe.ask_deadline,
            "the deadline cuts the probe's one ask short"
        );
        assert!(std::ptr::eq(probe.slots, &PROBE_SLOTS));
        assert!(!std::ptr::eq(probe.slots, &LOOKUP_SLOTS));
        assert_eq!(probe.slots.limit, PROBE_LIVE_REQUESTS);

        // A backend asks its probes under them, until a test sets others.
        let tmp = TempDir::new().unwrap();
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: "http://192.0.2.1:19000".to_string(),
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials).unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let backend = CloudBackend::with_parts(local, bucket, "test-prefix".to_string());
        assert_eq!(backend.probes.limits.deadline, PROBE_DEADLINE);
        assert!(std::ptr::eq(backend.probes.limits.slots, &PROBE_SLOTS));
    }

    /// A backend against a loopback stub that accepts every connection and
    /// never answers, keeping each one open with its request unread, with
    /// probe limits of `ask` per ask within `deadline`; and how many
    /// connections the stub accepted.
    fn never_answering_backend(
        base: &Path,
        ask: std::time::Duration,
        deadline: std::time::Duration,
    ) -> (CloudBackend, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                kept.push(stream);
            }
        });
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: format!("http://{addr}"),
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials)
            .unwrap()
            .with_path_style();
        let local = LocalBackend::with_base_dir(base.to_path_buf());
        let mut backend = CloudBackend::with_parts(local, bucket, "0000000000000005".to_string());
        backend.probes.limits = test_limits(ask, deadline, 1);
        (backend, accepted)
    }

    #[test]
    fn a_stalled_probe_fails_within_its_deadline_and_names_the_timeout() {
        use std::sync::atomic::Ordering;

        let tmp = TempDir::new().unwrap();
        let (backend, accepted) = never_answering_backend(tmp.path(), ms(300), ms(300));

        let started = std::time::Instant::now();
        let err = backend.probe("wf").expect_err("the stub never answers");
        let took = started.elapsed();
        assert!(took < ms(1500), "took {took:?}");
        assert!(is_timed_out(&err), "{err:#}");
        let text = format!("{err:#}");
        assert!(
            text.contains("listing 0000000000000005/wf/ failed"),
            "{text}"
        );
        assert!(text.contains("no answer within"), "{text}");

        // The failure stands for the process: no second listing.
        let waited = std::time::Instant::now();
        while accepted.load(Ordering::SeqCst) == 0 && waited.elapsed() < ms(1000) {
            std::thread::sleep(ms(10));
        }
        let before = accepted.load(Ordering::SeqCst);
        assert!(before >= 1, "the listing never connected");
        let started = std::time::Instant::now();
        let again = backend
            .probe("wf")
            .expect_err("a failed probe stays failed");
        assert!(started.elapsed() < ms(100), "asked again");
        assert!(again.to_string().contains("failed earlier"), "{again:#}");
        std::thread::sleep(ms(50));
        assert_eq!(accepted.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_stalled_candidate_listing_leaves_the_session_unlocated_within_the_deadline() {
        let tmp = TempDir::new().unwrap();
        let (backend, _) = never_answering_backend(tmp.path(), ms(300), ms(500));
        let (first, second) = ("000000000000000a", "000000000000000b");

        let started = std::time::Instant::now();
        let got = backend.locate(
            "wf",
            Some("/the/anchor".to_string()),
            vec![first.to_string(), second.to_string()],
            true,
            backend.probes.limits,
        );
        let took = started.elapsed();
        assert!(took < ms(1500), "took {took:?}");
        let unlocated = got.expect_err("the stub never answers");
        match unlocated.reason {
            UnlocatedReason::NoRecordedPrefix {
                anchor,
                fallback: Fallback::Unreadable { prefix, error },
            } => {
                assert_eq!(anchor.as_deref(), Some("/the/anchor"));
                assert_eq!(prefix, first);
                assert!(error.contains("no answer within"), "{error}");
            }
            other => panic!("not an unreadable candidate: {other:?}"),
        }
    }

    #[test]
    fn a_stalled_head_reads_as_absent_within_the_deadline() {
        let tmp = TempDir::new().unwrap();
        let (backend, _) = never_answering_backend(tmp.path(), ms(300), ms(300));

        let started = std::time::Instant::now();
        assert!(!backend.s3_session_exists("wf"));
        assert!(!backend.exists("wf"));
        assert!(!backend.remote_state_exists("wf"));
        let took = started.elapsed();
        assert!(took < ms(2500), "took {took:?}");
    }

    #[test]
    fn a_stalled_head_fails_the_checked_lookup_as_timed_out() {
        let tmp = TempDir::new().unwrap();
        let (backend, _) = never_answering_backend(tmp.path(), ms(300), ms(300));

        // A command that creates on "absent" is told the check didn't
        // finish, never that the name is free (koto#667).
        let e = backend.exists_checked("wf").unwrap_err();
        let failed = e.downcast_ref::<LookupFailed>().expect("a LookupFailed");
        assert_eq!(failed.reason, LookupFailedReason::TimedOut);
        assert_eq!(failed.index, LookupIndex::Unknown);
        assert_eq!(failed.session, "wf");
        assert!(!failed.message.contains("192.0.2"), "{}", failed.message);
    }

    #[test]
    fn a_probe_ask_with_no_time_left_is_not_asked() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let run = LookupRun::new(test_limits(ms(200), ms(0), 1));
        let asked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&asked);
        let got: Result<(), S3Error> = probe_ask(run, move || {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        let err = got.unwrap_err();
        assert!(
            matches!(&err, S3Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut),
            "{err:?}"
        );
        assert!(!asked.load(Ordering::SeqCst), "asked past the deadline");
    }

    // -- the migration marker on state reads --

    fn marker_bytes(target: &str, workspace: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "target": {
                "session": target,
                "session_id": "id-b",
                "workspace": workspace,
                "prefix": "0123456789abcdef",
            },
            "machine_id": "m",
            "migrated_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn a_marker_refuses_reads_and_leaves_the_local_file_alone() {
        let endpoint = serve(vec![(
            "/wf/migrated.json".to_string(),
            marker_bytes("wf", "/srv/ws-b"),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let state = tmp.path().join("wf").join(state_file_name("wf"));
        let before = fs::read(&state).unwrap();
        let backend = cloud_backend_at(tmp.path(), endpoint);

        let err = backend.read_events("wf").unwrap_err();
        let migrated = err
            .downcast_ref::<SessionMigrated>()
            .expect("a typed SessionMigrated");
        assert_eq!(migrated.target, "wf");
        assert_eq!(migrated.workspace, "/srv/ws-b");
        assert!(err.to_string().starts_with("session_migrated:"), "{err}");

        let err = backend.read_header("wf").unwrap_err();
        assert!(err.downcast_ref::<SessionMigrated>().is_some(), "{err}");

        assert_eq!(fs::read(&state).unwrap(), before);
    }

    #[test]
    fn a_missing_marker_lets_reads_proceed() {
        // The stand-in answers every GET it has no object for with 404.
        let endpoint = serve(vec![]).url;
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let backend = cloud_backend_at(tmp.path(), endpoint);
        assert_eq!(backend.read_header("wf").unwrap().workflow, "wf");
        backend.read_events("wf").unwrap();
    }

    #[test]
    fn an_unreachable_bucket_warns_and_lets_reads_proceed() {
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let backend = test_cloud_backend(tmp.path());
        backend.check_not_migrated("wf").unwrap();
        assert_eq!(backend.read_header("wf").unwrap().workflow, "wf");
    }

    #[test]
    fn a_marker_that_does_not_parse_still_refuses() {
        let endpoint = serve(vec![(
            "/wf/migrated.json".to_string(),
            b"not json".to_vec(),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        let backend = cloud_backend_at(tmp.path(), endpoint);
        let err = backend.check_not_migrated("wf").unwrap_err();
        let migrated = err.downcast_ref::<SessionMigrated>().unwrap();
        assert_eq!(migrated.target, "unknown");
        assert_eq!(migrated.workspace, "unknown");
    }

    #[test]
    fn the_marker_check_is_answered_once_per_session_per_process() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // Count connections: every request is one, since the stand-in
        // closes each after answering. A listing names the marker; any
        // other request gets the marker's body.
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                let _ = reader.read_line(&mut request_line);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let target = request_line.split_whitespace().nth(1).unwrap_or("");
                // A listing of the session's prefix (the probe) or of the
                // marker's own key shows the marker.
                let body = match listing_prefix(target) {
                    Some(prefix) if prefix.ends_with('/') => {
                        list_body(&[format!("{prefix}{MIGRATED_MARKER}")])
                    }
                    Some(prefix) => list_body(&[prefix]),
                    None => marker_bytes("wf", "/srv/ws-b"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        let tmp = TempDir::new().unwrap();
        let backend = cloud_backend_at(tmp.path(), format!("http://{addr}"));

        for _ in 0..3 {
            let err = backend.check_not_migrated("wf").unwrap_err();
            assert_eq!(
                err.downcast_ref::<SessionMigrated>().unwrap().workspace,
                "/srv/ws-b"
            );
        }
        // The listing and the marker's body, once.
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    /// A bucket in which every session carries a migration marker, answering
    /// each request on a thread of its own: `on_list` runs with the prefix
    /// before a listing is answered. Returns its URL.
    fn all_migrated(on_list: impl Fn(&str) + Send + Sync + 'static) -> String {
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let on_list = Arc::new(on_list);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let on_list = Arc::clone(&on_list);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request_line = String::new();
                    let _ = reader.read_line(&mut request_line);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let target = request_line.split_whitespace().nth(1).unwrap_or("");
                    let body = match listing_prefix(target) {
                        Some(prefix) => {
                            on_list(&prefix);
                            list_body(&[format!("{prefix}{MIGRATED_MARKER}")])
                        }
                        None => marker_bytes("wf", "/srv/ws-b"),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&body);
                });
            }
        });
        format!("http://{addr}")
    }

    /// Threads asking about one session at once, reads and writes together,
    /// share one listing and all get its answer.
    #[test]
    fn threads_checking_one_session_make_one_listing_between_them() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listings = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&listings);
        let url = all_migrated(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            // Time for the other threads to ask too, were they able to.
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let tmp = TempDir::new().unwrap();
        let backend = cloud_backend_at(tmp.path(), url);
        let together = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let (backend, together) = (&backend, &together);
                scope.spawn(move || {
                    together.wait();
                    let asked = if i % 2 == 0 {
                        backend.check_not_migrated("wf")
                    } else {
                        backend.check_not_migrated_to_write("wf")
                    };
                    let err = asked.unwrap_err();
                    assert!(err.downcast_ref::<SessionMigrated>().is_some(), "{err}");
                });
            }
        });
        assert_eq!(listings.load(Ordering::SeqCst), 1);
    }

    /// Threads asking about different sessions don't wait for each other:
    /// the bucket answers neither listing until it has both.
    #[test]
    fn threads_checking_two_sessions_list_side_by_side() {
        let asked = Arc::new((Mutex::new(HashSet::new()), std::sync::Condvar::new()));
        let seen = Arc::clone(&asked);
        let url = all_migrated(move |prefix| {
            let (prefixes, both) = &*seen;
            let mut prefixes = prefixes.lock().unwrap();
            prefixes.insert(prefix.to_string());
            both.notify_all();
            let _unused = both.wait_while(prefixes, |p| p.len() < 2).unwrap();
        });
        let tmp = TempDir::new().unwrap();
        let backend = cloud_backend_at(tmp.path(), url);
        std::thread::scope(|scope| {
            for id in ["wf-a", "wf-b"] {
                let backend = &backend;
                scope.spawn(move || {
                    // An unanswered listing lets a read through with a
                    // warning, so only an answered one refuses here.
                    let err = backend.check_not_migrated(id).unwrap_err();
                    assert!(err.downcast_ref::<SessionMigrated>().is_some(), "{err}");
                });
            }
        });
    }

    #[test]
    fn a_missing_marker_costs_one_listing_and_no_retry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // Answers every request with an empty listing, and counts them.
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = list_body(&[]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        let tmp = TempDir::new().unwrap();
        let backend = cloud_backend_at(tmp.path(), format!("http://{addr}"));

        let started = std::time::Instant::now();
        backend.check_not_migrated("wf").unwrap();
        // rust-s3 sleeps a full second before retrying a failed request.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "the check took {:?}",
            started.elapsed()
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_the_sessions_own_marker_counts_as_one() {
        assert!(is_migration_marker("p/wf/", "p/wf/migrated.json"));
        assert!(!is_migration_marker("p/wf/", "p/wf/koto-wf.state.jsonl"));
        // A context key named migrated.json is a context key: cleanup
        // deletes it like any other.
        assert!(!is_migration_marker("p/wf/", "p/wf/ctx/migrated.json"));
        assert!(!is_migration_marker("p/wf/", "p/other/migrated.json"));
    }

    /// A removed holder's carry mark and the entries carried into its own
    /// area go with it, like any context key: the carry keeps nothing back
    /// from a delete, and only the migration marker stays.
    #[test]
    fn a_delete_takes_the_carry_mark_and_carried_entries_with_the_session() {
        let object = |key: &str| s3::serde_types::Object {
            last_modified: String::new(),
            e_tag: None,
            storage_class: None,
            key: key.to_string(),
            owner: None,
            size: 0,
        };
        let keys = [
            "p/wf/koto-wf.state.jsonl",
            "p/wf/ctx/koto/children-carried",
            "p/wf/ctx/koto/children/0123456789abcdef/w/s-1/000000000001",
            "p/wf/ctx/koto/children/0123456789abcdef/mid/s-2/carried/s-1/000000000001",
            "p/wf/migrated.json",
        ];
        let page = s3::serde_types::ListBucketResult {
            name: "b".to_string(),
            delimiter: None,
            max_keys: None,
            prefix: None,
            continuation_token: None,
            encoding_type: None,
            is_truncated: false,
            next_continuation_token: None,
            contents: keys.iter().map(|k| object(k)).collect(),
            common_prefixes: None,
        };
        let pages = [page];
        assert_eq!(
            deletable_keys("p/wf/", "p/wf/koto-wf.state.jsonl", &pages),
            keys[..4].to_vec()
        );
    }

    /// A replaced session's delete keeps its tombstone (the sealed log and
    /// the packs marker) and the attempt records beside it; the same keys
    /// with no marker listed all go but the records.
    #[test]
    fn a_replaced_sessions_delete_keeps_its_tombstone_and_records() {
        let object = |key: &str| s3::serde_types::Object {
            last_modified: String::new(),
            e_tag: None,
            storage_class: None,
            key: key.to_string(),
            owner: None,
            size: 0,
        };
        let page = |keys: &[&str]| s3::serde_types::ListBucketResult {
            name: "b".to_string(),
            delimiter: None,
            max_keys: None,
            prefix: None,
            continuation_token: None,
            encoding_type: None,
            is_truncated: false,
            next_continuation_token: None,
            contents: keys.iter().map(|k| object(k)).collect(),
            common_prefixes: None,
        };
        let state = "p/wf/koto-wf.state.jsonl";
        let record = "p/wf/replace/00000001-0000-4000-8000-000000000000.json";
        let bulk = ["p/wf/ctx/notes/a", "p/wf/summary.json"];
        let mut keys = vec![state, "p/wf/ctx/koto/packs/replaced", record];
        keys.extend(bulk);
        let pages = [page(&keys)];
        assert_eq!(deletable_keys("p/wf/", state, &pages), bulk.to_vec());
        let mut unreplaced = vec![state, record];
        unreplaced.extend(bulk);
        let pages = [page(&unreplaced)];
        let mut all = vec![state];
        all.extend(bulk);
        assert_eq!(deletable_keys("p/wf/", state, &pages), all);
    }

    #[test]
    fn a_marker_target_prefix_must_be_sixteen_lowercase_hex() {
        assert!(is_workspace_prefix("0123456789abcdef"));
        for bad in [
            "",
            "0123456789ABCDEF",
            "0123456789abcde",
            "0123456789abcdef0",
            "../../0123456789",
            "0123456789abcde/",
        ] {
            assert!(!is_workspace_prefix(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_target_session_id_is_read_from_the_header_line() {
        assert_eq!(
            header_session_id(b"\n{\"workflow\":\"foo\",\"session_id\":\"id-1\"}\n{\"seq\":1}\n"),
            Some("id-1".to_string())
        );
        assert_eq!(header_session_id(b"{\"workflow\":\"foo\"}\n"), None);
        assert_eq!(header_session_id(b"not json\n"), None);
        assert_eq!(header_session_id(b""), None);
    }

    // -- the import's source checks --

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn source_log(header: serde_json::Value, events: &[serde_json::Value]) -> Vec<u8> {
        let mut out = serde_json::to_string(&header).unwrap();
        out.push('\n');
        for e in events {
            out.push_str(&serde_json::to_string(e).unwrap());
            out.push('\n');
        }
        out.into_bytes()
    }

    fn header_json(hash: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "workflow": "wf",
            "template_hash": hash,
            "created_at": "2026-01-01T00:00:00Z",
            "session_id": "id-a",
        })
    }

    fn event_json(seq: u64) -> serde_json::Value {
        serde_json::json!({
            "seq": seq,
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "intent_updated",
            "payload": {"intent": "x"},
        })
    }

    #[test]
    fn parse_source_log_keeps_event_lines_verbatim() {
        // Keys in an order serde wouldn't produce, to prove the line is
        // carried rather than re-serialized.
        let line = r#"{"payload":{"intent":"x"},"type":"intent_updated","timestamp":"2026-01-01T00:00:00Z","seq":1}"#;
        let mut bytes = serde_json::to_vec(&header_json(HASH)).unwrap();
        bytes.extend_from_slice(b"\n");
        bytes.extend_from_slice(line.as_bytes());
        bytes.extend_from_slice(b"\n\n");
        let log = parse_source_log(&bytes).unwrap();
        assert_eq!(log.event_lines, vec![line.to_string()]);
        assert_eq!(log.last_seq, 1);
        assert_eq!(log.header.session_id, "id-a");
    }

    #[test]
    fn parse_source_log_refuses_what_it_cannot_carry() {
        let mut v2 = header_json(HASH);
        v2["schema_version"] = serde_json::json!(2);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("schema 2", source_log(v2, &[])),
            (
                "seq gap",
                source_log(header_json(HASH), &[event_json(1), event_json(3)]),
            ),
            ("not utf-8", vec![0xff, 0xfe]),
        ];
        for (what, bytes) in cases {
            assert!(parse_source_log(&bytes).is_err(), "{what} must be refused");
        }
        let mut garbage = source_log(header_json(HASH), &[event_json(1)]);
        garbage.extend_from_slice(b"{not an event\n");
        assert!(parse_source_log(&garbage).is_err());
    }

    /// A target directory that appears while the import runs, even an
    /// empty one, is never renamed over: the move refuses
    /// `import_name_taken`, takes back exactly what was pushed, and the
    /// staging directory goes.
    #[test]
    fn a_target_that_appeared_meanwhile_is_not_renamed_over() {
        let endpoint = serve(vec![]);
        let tmp = TempDir::new().unwrap();
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
        let staged = tmp.path().join(".import-wf-test");
        create_private_dir(&staged).unwrap();
        fs::write(staged.join(state_file_name("wf")), b"{}\n").unwrap();
        // Created by someone else between the push and the rename.
        fs::create_dir(tmp.path().join("wf")).unwrap();

        let pushed = vec![
            "test-prefix/wf/koto-wf.state.jsonl".to_string(),
            "test-prefix/wf/version.json".to_string(),
        ];
        let mut staging = Staging {
            dir: staged.clone(),
            moved: false,
        };
        let err = backend
            .move_into_place("wf", &mut staging, &pushed)
            .unwrap_err();
        assert_eq!(err.code, ImportErrorCode::NameTaken, "{}", err);
        assert!(err.message.contains("--as"), "{}", err);
        drop(staging);

        assert!(!staged.exists(), "the staging directory was left");
        assert_eq!(
            fs::read_dir(tmp.path().join("wf")).unwrap().count(),
            0,
            "the other directory was written into"
        );
        let seen: Vec<String> = endpoint
            .requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.path))
            .collect();
        assert_eq!(
            seen,
            vec![
                "DELETE /test-bucket/test-prefix/wf/koto-wf.state.jsonl".to_string(),
                "DELETE /test-bucket/test-prefix/wf/version.json".to_string(),
            ]
        );
    }

    /// The staging directory is created mode 0700, inside the session
    /// store, and creating it where anything already is fails.
    #[cfg(unix)]
    #[test]
    fn the_staging_directory_is_private_and_exclusive() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".import-wf-x");
        create_private_dir(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "mode {:o}", mode);

        let err = create_private_dir(&dir).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // Not even an empty directory is reused, nor a file.
        let file = tmp.path().join(".import-wf-y");
        fs::write(&file, b"").unwrap();
        assert_eq!(
            create_private_dir(&file).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn userinfo_is_taken_out_of_every_url() {
        assert_eq!(
            without_url_userinfo(
                "GET http://user:pass@127.0.0.1:9000/b/k failed; see https://key@host/x"
            ),
            "GET http://127.0.0.1:9000/b/k failed; see https://host/x"
        );
        assert_eq!(
            without_url_userinfo("endpoint \"http://a:b@host\" refused"),
            "endpoint \"http://host\" refused"
        );
        // An @ past the authority is the path's, not userinfo.
        assert_eq!(
            without_url_userinfo("http://host/p@q and no url here"),
            "http://host/p@q and no url here"
        );
        let err = ImportError::new(
            ImportErrorCode::SourceUnreadable,
            "listing at http://AKIA:secret@10.0.0.1:9000/b failed",
        );
        assert_eq!(err.message, "listing at http://10.0.0.1:9000/b failed");
    }

    #[test]
    fn import_codes_print_and_exit_as_documented() {
        use ImportErrorCode::*;
        for (code, text, exit) in [
            (RequiresCloud, "import_requires_cloud", 2),
            (SourceNotFound, "import_source_not_found", 2),
            (SourceMigrated, "import_source_migrated", 2),
            (SourceIsChild, "import_source_is_child", 2),
            (SourceIsAnchorClose, "import_source_is_anchor_close", 2),
            (NameTaken, "import_name_taken", 2),
            (TemplateUnavailable, "import_template_unavailable", 2),
            (SourceUnreadable, "import_source_unreadable", 1),
            (SourceUnreachable, "import_source_unreachable", 1),
            (PushFailed, "import_push_failed", 1),
            (Unmarked, "import_unmarked", 1),
            (SourceRunning, "import_source_running", 2),
            (SourceUnpushed, "import_source_unpushed", 2),
            (SourceHasChildren, "import_source_has_children", 2),
            (RelationConflict, "relation_conflict", 2),
        ] {
            assert_eq!(code.as_str(), text);
            assert_eq!(code.exit_code(), exit, "{text}");
        }
    }

    // -- The local guards a same-host import relies on --------------------

    /// A log for session `id` with header session id `sid`, whose last
    /// event is a `session_imported` from `from_workspace`'s `from_session`
    /// (session id `from_sid`); `None` writes a plain log.
    fn guard_log(id: &str, sid: &str, imported: Option<(&str, &str, &str)>) -> Vec<u8> {
        let header = serde_json::json!({
            "schema_version": 1,
            "workflow": id,
            "template_hash": "a".repeat(64),
            "created_at": "2026-01-01T00:00:00Z",
            "session_id": sid,
            // Created under the test backend's own prefix, so the pull
            // tests reach the pull's own checks (koto#457).
            "origin": {"anchor": "/srv/ws-b", "store": {"kind": "cloud", "base": "/x", "prefix": test_support::PREFIX}},
        });
        let mut lines = vec![header.to_string(), event_json(1).to_string()];
        if let Some((ws, from, from_sid)) = imported {
            lines.push(
                serde_json::json!({
                    "seq": 2,
                    "timestamp": "2026-01-01T00:00:00Z",
                    "type": "session_imported",
                    "payload": {
                        "from_workspace": ws,
                        "from_session": from,
                        "from_session_id": from_sid,
                        "machine_id": "m",
                    },
                })
                .to_string(),
            );
        }
        let mut out = lines.join("\n");
        out.push('\n');
        out.into_bytes()
    }

    fn write_log(base: &Path, id: &str, bytes: &[u8]) -> PathBuf {
        let dir = base.join(id);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(state_file_name(id));
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A backend whose prefix is the one koto derives for `ws`, against an
    /// unreachable endpoint: the local guards must answer before any
    /// request is tried.
    fn backend_for_workspace(base: &Path, ws: &Path) -> CloudBackend {
        let prefix = crate::session::local::prefix_for_workspace(ws).unwrap();
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: "http://192.0.2.1:19000".to_string(),
        };
        let credentials =
            Credentials::new(Some("test-key"), Some("test-secret"), None, None, None).unwrap();
        let bucket = Bucket::new("test-bucket", region, credentials).unwrap();
        CloudBackend::with_parts(
            LocalBackend::with_base_dir(base.to_path_buf()),
            bucket,
            prefix,
        )
    }

    #[test]
    fn the_source_workspace_refuses_the_session_imported_from_it() {
        let tmp = TempDir::new().unwrap();
        let ws_a = tmp.path().join("ws-a");
        fs::create_dir_all(&ws_a).unwrap();
        let ws_a = fs::canonicalize(&ws_a).unwrap();
        let base = tmp.path().join("sessions");
        let log = guard_log("wf", "id-b", Some((ws_a.to_str().unwrap(), "wf", "id-a")));
        let state = write_log(&base, "wf", &log);
        let a = backend_for_workspace(&base, &ws_a);

        for err in [
            a.read_events("wf").unwrap_err(),
            a.read_header("wf").map(|_| ()).unwrap_err(),
            a.check_not_migrated("wf").unwrap_err(),
            SessionBackend::cleanup(&a, "wf").unwrap_err(),
            a.resolve_conflict("wf", "local").unwrap_err(),
            a.append_event(
                "wf",
                &crate::engine::types::EventPayload::IntentUpdated {
                    intent: "x".to_string(),
                },
                "2026-01-01T00:00:00Z",
            )
            .unwrap_err(),
            a.add("wf", "k", b"v").unwrap_err(),
        ] {
            let migrated = err
                .downcast_ref::<SessionMigrated>()
                .unwrap_or_else(|| panic!("a typed SessionMigrated, got {err}"));
            assert_eq!(migrated.workspace, "/srv/ws-b");
        }
        // Nothing touched the imported session's files.
        assert_eq!(fs::read(&state).unwrap(), log);
        assert!(!base.join("wf").join("ctx").exists());
    }

    #[test]
    fn another_workspace_passes_the_local_guard() {
        let tmp = TempDir::new().unwrap();
        let ws_a = tmp.path().join("ws-a");
        let ws_b = tmp.path().join("ws-b");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();
        let ws_a = fs::canonicalize(&ws_a).unwrap();
        let ws_b = fs::canonicalize(&ws_b).unwrap();
        let base = tmp.path().join("sessions");
        // The importing workspace itself, and a log imported under another
        // name, and a plain log: none of them is refused locally.
        write_log(
            &base,
            "wf",
            &guard_log("wf", "id-b", Some((ws_a.to_str().unwrap(), "wf", "id-a"))),
        );
        backend_for_workspace(&base, &ws_b)
            .local_guard("wf")
            .unwrap();
        write_log(
            &base,
            "renamed",
            &guard_log(
                "renamed",
                "id-c",
                Some((ws_a.to_str().unwrap(), "wf", "id-a")),
            ),
        );
        backend_for_workspace(&base, &ws_a)
            .local_guard("renamed")
            .unwrap();
        write_log(&base, "plain", &guard_log("plain", "id-p", None));
        backend_for_workspace(&base, &ws_a)
            .local_guard("plain")
            .unwrap();
    }

    #[test]
    fn a_pending_takeover_refuses_reads_and_writes_of_the_name() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let ws = fs::canonicalize(&ws).unwrap();
        let base = tmp.path().join("sessions");
        let state = write_log(&base, "wf", &guard_log("wf", "id-a", None));
        fs::create_dir_all(takeover_dir(&base, "wf")).unwrap();
        let backend = backend_for_workspace(&base, &ws);
        for err in [
            backend.read_header("wf").map(|_| ()).unwrap_err(),
            backend.add("wf", "k", b"v").unwrap_err(),
            backend.remove("wf", "k").unwrap_err(),
        ] {
            assert!(err.to_string().contains("being imported"), "{err}");
            assert!(err.to_string().contains("koto session import wf"), "{err}");
        }
        assert_eq!(fs::read(&state).unwrap(), guard_log("wf", "id-a", None));
        assert!(!base.join("wf").join("ctx").exists());
        // Another name is untouched by it.
        write_log(&base, "other", &guard_log("other", "id-o", None));
        backend.local_guard("other").unwrap();
    }

    #[test]
    fn a_pull_never_writes_one_side_of_an_import_over_the_other() {
        // The bucket holds the source (id-a); the local copy is the
        // session imported from it (id-b), from a workspace other than
        // this backend's, so only the pull's own check stands in the way.
        let remote = guard_log("wf", "id-a", None);
        let local = guard_log("wf", "id-b", Some(("/srv/elsewhere", "wf", "id-a")));
        for direction in ["local-is-import", "remote-is-import"] {
            let (remote_bytes, local_bytes) = if direction == "local-is-import" {
                (remote.clone(), local.clone())
            } else {
                (local.clone(), remote.clone())
            };
            let endpoint = serve(vec![
                ("/wf/koto-wf.state.jsonl".to_string(), remote_bytes),
                ("/wf/version.json".to_string(), b"{}".to_vec()),
            ])
            .url;
            let tmp = TempDir::new().unwrap();
            let state = write_log(tmp.path(), "wf", &local_bytes);
            let backend = cloud_backend_at(tmp.path(), endpoint);
            for err in [
                backend.read_events("wf").map(|_| ()).unwrap_err(),
                backend.read_header("wf").map(|_| ()).unwrap_err(),
                backend.force_pull_session("wf").unwrap_err(),
            ] {
                assert!(
                    err.to_string().contains("refusing to pull"),
                    "{direction}: {err}"
                );
            }
            assert_eq!(fs::read(&state).unwrap(), local_bytes, "{direction}");
        }
    }

    #[test]
    fn a_context_pull_never_writes_one_side_of_an_import_over_the_other() {
        // The bucket's state is the source (id-a) and holds a key the local
        // copy, the session imported from it (id-b), lacks.
        let remote = guard_log("wf", "id-a", None);
        let local = guard_log("wf", "id-b", Some(("/srv/elsewhere", "wf", "id-a")));
        let content = b"bucket bytes".to_vec();
        let hash = {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(&content))
        };
        let manifest = serde_json::json!({
            "keys": {"k": {"created_at": "2026-01-01T00:00:00Z", "size": content.len(), "hash": hash}}
        });
        let endpoint = serve(vec![
            ("/wf/koto-wf.state.jsonl".to_string(), remote),
            (
                "/wf/ctx/manifest.json".to_string(),
                manifest.to_string().into_bytes(),
            ),
            ("/wf/ctx/k".to_string(), content),
        ])
        .url;
        let tmp = TempDir::new().unwrap();
        let state = write_log(tmp.path(), "wf", &local);
        let backend = cloud_backend_at(tmp.path(), endpoint);
        let err = ContextStore::get(&backend, "wf", "k").unwrap_err();
        assert!(err.to_string().contains("refusing to pull"), "{err}");
        assert_eq!(fs::read(&state).unwrap(), local);
        assert!(!tmp.path().join("wf").join("ctx").join("k").exists());
    }

    #[test]
    fn a_context_pull_of_the_same_session_still_downloads() {
        let log = guard_log("wf", "id-a", None);
        let content = b"bucket bytes".to_vec();
        let hash = {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(&content))
        };
        let manifest = serde_json::json!({
            "keys": {"k": {"created_at": "2026-01-01T00:00:00Z", "size": content.len(), "hash": hash}}
        });
        let endpoint = serve(vec![
            ("/wf/koto-wf.state.jsonl".to_string(), log.clone()),
            (
                "/wf/ctx/manifest.json".to_string(),
                manifest.to_string().into_bytes(),
            ),
            ("/wf/ctx/k".to_string(), content.clone()),
        ])
        .url;
        let tmp = TempDir::new().unwrap();
        write_log(tmp.path(), "wf", &log);
        let backend = cloud_backend_at(tmp.path(), endpoint);
        assert_eq!(ContextStore::get(&backend, "wf", "k").unwrap(), content);
    }

    /// A pull replaces the log under the append lock, so it waits for a
    /// writer holding it instead of dropping that writer's append (koto#239).
    #[cfg(unix)]
    #[test]
    fn a_pull_waits_for_the_append_lock_before_it_replaces_the_log() {
        let remote = guard_log("wf", "id-a", Some(("/srv/x", "old", "id-0")));
        let endpoint = serve(vec![(
            "/wf/koto-wf.state.jsonl".to_string(),
            remote.clone(),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        let state = write_log(tmp.path(), "wf", &guard_log("wf", "id-a", None));
        let backend = cloud_backend_at(tmp.path(), endpoint);
        let hold = std::time::Duration::from_millis(400);
        let holder = crate::engine::persistence::hold_append_lock_for(&state, hold);
        let started = std::time::Instant::now();
        backend.read_header("wf").unwrap();
        assert!(started.elapsed() >= hold / 2, "the pull did not wait");
        holder.join().unwrap();
        assert_eq!(fs::read(&state).unwrap(), remote);
    }

    /// `force_pull_session` replaces the log under the append lock too, so it
    /// waits for a writer holding it (koto#239).
    #[cfg(unix)]
    #[test]
    fn a_force_pull_waits_for_the_append_lock_before_it_replaces_the_log() {
        let remote = guard_log("wf", "id-a", Some(("/srv/x", "old", "id-0")));
        let endpoint = serve(vec![(
            "/wf/koto-wf.state.jsonl".to_string(),
            remote.clone(),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        let state = write_log(tmp.path(), "wf", &guard_log("wf", "id-a", None));
        let backend = cloud_backend_at(tmp.path(), endpoint);
        let hold = std::time::Duration::from_millis(400);
        let holder = crate::engine::persistence::hold_append_lock_for(&state, hold);
        let started = std::time::Instant::now();
        backend.force_pull_session("wf").unwrap();
        assert!(started.elapsed() >= hold / 2, "the force pull did not wait");
        holder.join().unwrap();
        assert_eq!(fs::read(&state).unwrap(), remote);
    }

    /// A force pull of a session whose bucket copy holds a continues relation
    /// and an imported-from record appends their rows to the path index, so
    /// `needed` finds the successor without a rebuild.
    #[cfg(unix)]
    #[test]
    fn a_force_pull_records_the_lineage_keys_it_brings_in_the_path_index() {
        let remote = guard_log("wf", "id-a", None);
        let continues = serde_json::json!({"v": 1, "session": "pred", "session_id": "id-pred"});
        let imported = serde_json::json!({"from_session": "src", "from_session_id": "id-src"});
        let endpoint = serve(vec![
            ("/wf/koto-wf.state.jsonl".to_string(), remote),
            (
                "/wf/ctx/koto/links/continues/pred".to_string(),
                serde_json::to_vec(&continues).unwrap(),
            ),
            (
                "/wf/ctx/koto/imported-from".to_string(),
                serde_json::to_vec(&imported).unwrap(),
            ),
        ])
        .url;
        let tmp = TempDir::new().unwrap();
        write_log(tmp.path(), "wf", &guard_log("wf", "id-a", None));
        let index = tmp.path().join(crate::session::path_index::INDEX_FILE);
        fs::write(
            &index,
            "{\"v\":1,\"t\":\"built\",\"koto\":\"x\",\"at\":\"y\"}\n",
        )
        .unwrap();
        let backend = cloud_backend_at(tmp.path(), endpoint);
        backend.force_pull_session("wf").unwrap();
        let rows: Vec<serde_json::Value> = fs::read_to_string(&index)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let continues: Vec<_> = rows.iter().filter(|r| r["t"] == "continues").collect();
        assert_eq!(continues.len(), 1, "{rows:?}");
        assert_eq!(continues[0]["holder"], "wf");
        assert_eq!(continues[0]["peer"], "pred");
        assert_eq!(continues[0]["peer_id"], "id-pred");
        let imports: Vec<_> = rows.iter().filter(|r| r["t"] == "import").collect();
        assert_eq!(imports.len(), 1, "{rows:?}");
        assert_eq!(imports[0]["copy"], "wf");
        assert_eq!(imports[0]["from"], "src");
        assert_eq!(imports[0]["from_id"], "id-src");
        assert!(tmp.path().join("wf/ctx/koto/imported-from").exists());
    }

    /// `context add` takes the log's append lock once and passes it to its
    /// pull and its append: the pull replaces the log under it rather than
    /// waiting on it and coming back busy, a replacement from elsewhere is
    /// kept out until the event is in, and the event lands in the pulled log
    /// (koto#728).
    #[cfg(unix)]
    #[test]
    fn a_cloud_context_add_pulls_and_appends_under_the_one_lock_it_holds() {
        let remote = guard_log("wf", "id-a", Some(("/srv/x", "old", "id-0")));
        let endpoint = serve(vec![(
            "/wf/koto-wf.state.jsonl".to_string(),
            remote.clone(),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        let state = write_log(tmp.path(), "wf", &guard_log("wf", "id-a", None));
        let backend = cloud_backend_at(tmp.path(), endpoint);
        let event = crate::engine::types::EventPayload::ContextAdded {
            key: "k".to_string(),
            hash: "0".repeat(64),
            size: 1,
            writer: Some("agent".to_string()),
        };
        let wait = std::time::Duration::from_secs(5);
        let mut replacement_busy = None;
        let mut pulled_before_write = false;
        let started = std::time::Instant::now();
        backend
            .add_context_locked_within(
                "wf",
                &mut || {
                    pulled_before_write = fs::read(&state).unwrap() == remote;
                    let replaced = crate::engine::persistence::with_log_replace_lock(
                        &state,
                        std::time::Duration::from_millis(100),
                        || Ok(()),
                    );
                    replacement_busy =
                        Some(replaced.is_err_and(|e| {
                            crate::engine::persistence::state_log_busy(&e).is_some()
                        }));
                    Ok(())
                },
                &event,
                "2026-01-01T00:00:09Z",
                wait,
            )
            .unwrap();
        assert!(started.elapsed() < wait, "the add waited on its own lock");
        assert!(pulled_before_write, "the pull ran before the store write");
        assert_eq!(replacement_busy, Some(true));
        let after = fs::read(&state).unwrap();
        assert!(after.starts_with(&remote), "the event is in the pulled log");
        let (_, events) = backend.local.read_events("wf").unwrap();
        assert_eq!(events.last().unwrap().event_type, "context_added");
    }

    #[test]
    fn a_pull_of_the_same_session_still_overwrites() {
        let remote = guard_log("wf", "id-a", Some(("/srv/x", "old", "id-0")));
        let endpoint = serve(vec![(
            "/wf/koto-wf.state.jsonl".to_string(),
            remote.clone(),
        )])
        .url;
        let tmp = TempDir::new().unwrap();
        let state = write_log(tmp.path(), "wf", &guard_log("wf", "id-a", None));
        let backend = cloud_backend_at(tmp.path(), endpoint);
        backend.read_header("wf").unwrap();
        assert_eq!(fs::read(&state).unwrap(), remote);
    }

    /// `ensure_pushed` pushes an open batch whole, in the flush's order, and
    /// closes it, whichever process asks: a state file pushed on its own
    /// would name keys the bucket doesn't hold (koto#376).
    #[test]
    fn ensure_pushed_flushes_an_open_batch_in_order() {
        let endpoint = serve(Vec::new());
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        // A version past its base, so the flush needs no machine id.
        fs::write(
            tmp.path().join("wf").join("version.json"),
            r#"{"version":1,"last_sync_base":0,"machine_id":"testhost"}"#,
        )
        .unwrap();
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
        let journal = backend.journal("wf");
        {
            let lock = journal.lock().unwrap().unwrap();
            journal.open(&lock).unwrap();
            journal
                .record(
                    &lock,
                    &batch::Op::Add {
                        key: "notes.md".to_string(),
                    },
                )
                .unwrap();
            backend.local.add("wf", "notes.md", b"deferred").unwrap();
            journal
                .record(
                    &lock,
                    &batch::Op::Remove {
                        key: "gone.md".to_string(),
                    },
                )
                .unwrap();
        }

        backend.ensure_pushed("wf").unwrap();

        assert!(!journal.is_open());
        let writes: Vec<String> = endpoint
            .requests()
            .into_iter()
            .filter(|r| r.method == "PUT" || r.method == "DELETE")
            .filter(|r| !r.path.contains("/koto-names/"))
            .map(|r| {
                let rest = r.path.rsplit_once("/wf/").map(|(_, rest)| rest);
                format!("{} {}", r.method, rest.unwrap_or(&r.path))
            })
            .collect();
        assert_eq!(
            writes,
            vec![
                "PUT ctx/notes.md".to_string(),
                "PUT ctx/manifest.json".to_string(),
                format!("PUT {}", state_file_name("wf")),
                "PUT summary.json".to_string(),
                "PUT version.json".to_string(),
                "DELETE ctx/gone.md".to_string(),
                format!("DELETE {}", BATCH_MARKER),
            ]
        );
        assert_eq!(endpoint.last_put("/ctx/notes.md").unwrap(), b"deferred");
    }

    /// The bucket path of each request that wrote to `wf`'s copy.
    fn writes_to_wf(endpoint: &Endpoint) -> Vec<String> {
        endpoint
            .requests()
            .into_iter()
            .filter(|r| r.method == "PUT" || r.method == "DELETE")
            .map(|r| {
                let rest = r.path.rsplit_once("/wf/").map(|(_, rest)| rest);
                format!("{} {}", r.method, rest.unwrap_or(&r.path))
            })
            .collect()
    }

    /// A deferred write reaches the disk before it returns (koto#381):
    /// opening the batch syncs the opening file and its directory, then the
    /// directory again once the journal replaces the opening file, and
    /// recording the write syncs the journal.
    #[test]
    fn a_deferred_write_is_synced_before_it_returns() {
        let endpoint = serve(Vec::new());
        let tmp = TempDir::new().unwrap();
        write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
        fs::write(
            tmp.path().join("wf").join("version.json"),
            r#"{"version":1,"last_sync_base":1,"machine_id":"testhost"}"#,
        )
        .unwrap();
        let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
        let dir = tmp.path().join("wf");

        batch::synced::take();
        let (journal, lock) = backend.open_batch("wf").unwrap().unwrap();
        assert_eq!(
            batch::synced::take(),
            vec![
                dir.join(batch::OPENING_FILE),
                dir.clone(),
                dir.join(batch::JOURNAL_FILE),
                dir.clone()
            ]
        );
        assert_eq!(
            writes_to_wf(&endpoint),
            vec![format!("PUT {}", BATCH_MARKER)]
        );
        assert!(journal.is_open());
        assert!(!dir.join(batch::OPENING_FILE).exists());

        journal
            .record(
                &lock,
                &batch::Op::Add {
                    key: "notes.md".to_string(),
                },
            )
            .unwrap();
        assert_eq!(batch::synced::take(), vec![dir.join(batch::JOURNAL_FILE)]);
    }

    /// A batch a killed process began and never opened (the opening file,
    /// no journal) is cleared by the next flush (koto#381): the marker it
    /// put in the bucket is deleted when it is the one the opening file
    /// holds, then the opening file goes, and nothing else is written. A
    /// marker with other bytes was written since by another writer, and is
    /// left to it.
    #[test]
    fn a_batch_begun_and_never_opened_is_cleared() {
        let ours = br#"{"session":"wf","opened_at":"2026-01-01T00:00:00Z","pid":1}"#;
        let theirs = br#"{"session":"wf","opened_at":"2026-01-01T00:00:01Z","pid":2}"#;
        for (in_bucket, deleted) in [(ours, true), (theirs, false)] {
            let endpoint = serve(vec![(format!("/wf/{}", BATCH_MARKER), in_bucket.to_vec())]);
            let tmp = TempDir::new().unwrap();
            write_state_file(tmp.path(), "wf", "2026-01-01T00:00:00Z");
            let backend = cloud_backend_at(tmp.path(), endpoint.url.clone());
            let journal = backend.journal("wf");
            {
                let lock = journal.lock().unwrap().unwrap();
                journal.begin(&lock, ours).unwrap();
            }

            backend.flush_pending("wf").unwrap();

            assert!(!journal.is_opening());
            assert!(!journal.is_open());
            let want: Vec<String> = if deleted {
                vec![format!("DELETE {}", BATCH_MARKER)]
            } else {
                Vec::new()
            };
            assert_eq!(writes_to_wf(&endpoint), want);

            // With nothing begun, a flush asks nothing of the bucket.
            let before = endpoint.requests().len();
            backend.flush_pending("wf").unwrap();
            assert_eq!(endpoint.requests().len(), before);
        }
    }

    #[test]
    fn each_in_parallel_returns_results_in_item_order() {
        // Later items finish first within each chunk, and there are
        // several chunks.
        let items: Vec<u64> = (0..20).collect();
        let results = each_in_parallel(&items, |&i| {
            std::thread::sleep(std::time::Duration::from_millis(5 * (8 - i % 8)));
            Ok(i * 10)
        });
        let got: Vec<u64> = results.into_iter().map(Result::unwrap).collect();
        assert_eq!(got, items.iter().map(|i| i * 10).collect::<Vec<_>>());
    }

    #[test]
    fn each_in_parallel_runs_every_chunk_and_maps_a_panic_to_an_error() {
        let items: Vec<u32> = (0..12).collect();
        let results = each_in_parallel(&items, |&i| match i {
            2 => panic!("item 2"),
            3 => anyhow::bail!("item 3"),
            _ => Ok(i),
        });
        assert_eq!(results.len(), items.len());
        for (i, result) in results.iter().enumerate() {
            match i {
                2 => assert_eq!(
                    result.as_ref().unwrap_err().to_string(),
                    "a cloud sync request panicked"
                ),
                3 => assert_eq!(result.as_ref().unwrap_err().to_string(), "item 3"),
                _ => assert_eq!(*result.as_ref().unwrap(), i as u32),
            }
        }
    }

    #[test]
    fn in_parallel_finishes_a_failing_chunk_and_starts_no_later_one() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let items: Vec<usize> = (0..FLUSH_PARALLELISM * 3).collect();
        let called = AtomicUsize::new(0);
        let e = in_parallel(&items, |&i| {
            called.fetch_add(1, Ordering::SeqCst);
            match i {
                // Fails in the second chunk, before its slower neighbours.
                9 => anyhow::bail!("item 9"),
                _ => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    Ok(())
                }
            }
        })
        .unwrap_err();
        assert_eq!(e.to_string(), "item 9");
        assert_eq!(called.load(Ordering::SeqCst), FLUSH_PARALLELISM * 2);
    }
}

#[cfg(test)]
mod may_be_home_here_tests {
    use super::test_support::{cloud_backend_under, PREFIX};
    use super::*;
    use tempfile::TempDir;

    const ID: &str = "anchor-x";

    /// A backend for the workspace whose prefix is [`PREFIX`], with no
    /// reachable bucket: the check must answer without asking it.
    fn backend(base: &Path) -> CloudBackend {
        cloud_backend_under(base, "http://127.0.0.1:9".to_string(), PREFIX)
    }

    fn write_header(backend: &CloudBackend, header: serde_json::Value) {
        let dir = backend.local.session_dir(ID);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(state_file_name(ID)), format!("{header}\n")).unwrap();
    }

    fn stamp(backend: &CloudBackend, prefix: &str) {
        let dir = backend.local.session_dir(ID);
        Stamp {
            state_key: format!("{prefix}/{ID}/{}", state_file_name(ID)),
            ..Stamp::default()
        }
        .save(&dir);
    }

    /// A real directory whose prefix isn't [`PREFIX`].
    fn foreign_dir(tmp: &TempDir) -> (String, String) {
        let dir = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&dir).unwrap();
        let prefix = crate::session::local::prefix_for_workspace(&dir).unwrap();
        assert_ne!(prefix, PREFIX);
        (dir.to_string_lossy().into_owned(), prefix)
    }

    #[test]
    fn a_stamp_only_session_stamped_here_is_here() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        write_header(&b, serde_json::json!({"session_id": "s"}));
        stamp(&b, PREFIX);
        assert!(b.may_be_home_here(ID));
    }

    #[test]
    fn a_session_with_no_stamp_and_no_directory_is_here() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        write_header(&b, serde_json::json!({"session_id": "s"}));
        assert!(b.may_be_home_here(ID));
    }

    /// An open cut off before its first push, run from another directory:
    /// no copy in the bucket to find, so `home_prefix` falls back to this
    /// workspace and the migration must still take it.
    #[test]
    fn a_never_pushed_session_of_a_foreign_directory_is_here() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (dir, _) = foreign_dir(&tmp);
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "execution_dir": dir}),
        );
        assert!(b.may_be_home_here(ID));
    }

    #[test]
    fn a_pushed_session_of_a_foreign_directory_is_elsewhere() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (dir, prefix) = foreign_dir(&tmp);
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "execution_dir": dir}),
        );
        stamp(&b, &prefix);
        assert!(!b.may_be_home_here(ID));
    }

    /// A foreign directory but a stamp naming this workspace: a listing
    /// could find the copy here.
    #[test]
    fn a_foreign_directory_stamped_here_is_here() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (dir, _) = foreign_dir(&tmp);
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "execution_dir": dir}),
        );
        stamp(&b, PREFIX);
        assert!(b.may_be_home_here(ID));
    }

    /// A recorded directory that doesn't hash is taken for this one, as
    /// `home_prefix` takes it, whatever the stamp says.
    #[test]
    fn a_relative_directory_is_here() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (_, prefix) = foreign_dir(&tmp);
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "execution_dir": "relative/dir"}),
        );
        stamp(&b, &prefix);
        assert!(b.may_be_home_here(ID));
    }

    /// `local_home_candidates` names the prefix `home_prefix` takes without
    /// a request, and otherwise the ones it lists.
    #[test]
    fn the_local_candidates_follow_the_rule_of_home_prefix() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (dir, prefix) = foreign_dir(&tmp);
        let third = "00000000000000cc";
        assert!(b.local_home_candidates(ID).is_empty());

        for (header, expected) in [
            (serde_json::json!({"session_id": "s"}), PREFIX),
            (
                serde_json::json!({"session_id": "s", "execution_dir": "relative/dir"}),
                PREFIX,
            ),
            (
                serde_json::json!({"session_id": "s", "execution_dir": dir,
                    "origin": {"store": {"prefix": third}}}),
                third,
            ),
        ] {
            write_header(&b, header.clone());
            assert_eq!(b.local_home_candidates(ID), [expected], "{header}");
            assert_eq!(b.home_prefix(ID).unwrap().prefix, expected, "{header}");
        }

        // The directory the session records comes before the stamp's prefix.
        for recorded in [
            serde_json::json!({"session_id": "s", "execution_dir": dir}),
            serde_json::json!({"session_id": "s", "origin": {"anchor": dir}}),
        ] {
            std::fs::remove_dir_all(b.local.session_dir(ID)).unwrap();
            write_header(&b, recorded);
            assert_eq!(b.local_home_candidates(ID), [prefix.as_str()]);
            stamp(&b, &prefix);
            assert_eq!(b.local_home_candidates(ID), [prefix.as_str()]);
            stamp(&b, third);
            assert_eq!(b.local_home_candidates(ID), [prefix.as_str(), third]);
        }
    }

    #[test]
    fn a_recorded_prefix_decides() {
        let tmp = TempDir::new().unwrap();
        let b = backend(&tmp.path().join("store"));
        let (_, prefix) = foreign_dir(&tmp);
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "origin": {"store": {"prefix": prefix}}}),
        );
        assert!(!b.may_be_home_here(ID));
        write_header(
            &b,
            serde_json::json!({"session_id": "s", "origin": {"store": {"prefix": PREFIX}}}),
        );
        assert!(b.may_be_home_here(ID));
    }
}
