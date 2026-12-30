//! The session store this process resolved, and the store guard that
//! compares it with the store a session's header records
//! (DESIGN-koto-cloud-write-integrity, Decision 1).
//!
//! The local backend and the cloud backend's local copy share one sessions
//! directory, so a process that resolved the local backend (a hook whose
//! environment lacks the `KOTO_SESSION_*` settings, a `KOTO_HOME` that forces
//! the local backend) finds a cloud session there and could change it without
//! anything reaching the bucket. The guard refuses that write before anything
//! is written or sent.
//!
//! `build_backend()` records the resolved store once per process with
//! [`set_resolved`]. The storage layer asks [`check_header_line`] before every
//! append (`append_under_lock`) and [`check_session_dir`] before the backend's
//! mutating methods that don't append; the CLI asks the same question at
//! dispatch, so the refusal comes before a verb does anything else. A process
//! that never recorded a store (library use, a unit test that calls the
//! append path directly) is not checked.
//!
//! | Header says                  | Process resolved   | Result          |
//! |------------------------------|--------------------|-----------------|
//! | `local`, or no origin        | anything           | allowed         |
//! | `cloud`, bucket B            | `cloud`, bucket B  | allowed         |
//! | `cloud`, no bucket recorded  | `cloud`, any       | allowed         |
//! | `cloud`, bucket B            | `local`            | `StoreMismatch` |
//! | `cloud`, bucket B            | `cloud`, bucket C  | `StoreMismatch` |
//!
//! Only the backend kind and the bucket name are compared and reported: never
//! an endpoint, a credential or a query string.

use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// A session store as the guard compares it: the backend kind and, for the
/// cloud backend, the bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreRef {
    /// `"local"` or `"cloud"`.
    pub kind: String,
    /// The bucket, for a cloud store that names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
}

impl StoreRef {
    /// The local store.
    pub fn local() -> Self {
        StoreRef {
            kind: "local".to_string(),
            bucket: None,
        }
    }

    /// A cloud store on `bucket`.
    pub fn cloud(bucket: Option<String>) -> Self {
        StoreRef {
            kind: "cloud".to_string(),
            bucket,
        }
    }

    /// The store a loaded configuration resolves: its backend and, for the
    /// cloud backend, its bucket.
    pub fn of_config(config: &crate::config::KotoConfig) -> Self {
        if config.session.backend == "cloud" {
            StoreRef::cloud(
                config
                    .session
                    .cloud
                    .bucket
                    .clone()
                    .filter(|b| !b.trim().is_empty()),
            )
        } else {
            StoreRef::local()
        }
    }

    /// The store a header's origin records.
    pub fn of_identity(identity: &crate::engine::types::SessionStoreIdentity) -> Self {
        StoreRef {
            kind: identity.kind.clone(),
            bucket: identity.bucket.clone(),
        }
    }

    /// As the JSON object a refusal and `koto status` print.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

impl fmt::Display for StoreRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.bucket {
            Some(bucket) => write!(f, "the {} store on bucket {bucket}", self.kind),
            None => write!(f, "the {} store", self.kind),
        }
    }
}

/// A write refused because the session's header records a store other than
/// the one this process resolved. Nothing was written or sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreMismatch {
    /// The session written.
    pub session: String,
    /// The store the session's header records.
    pub recorded: StoreRef,
    /// The store this process resolved.
    pub resolved: StoreRef,
}

impl StoreMismatch {
    /// The `code` the refusal prints.
    pub const CODE: &'static str = "store_mismatch";

    /// The one JSON object the refusal prints on stdout, exit 3.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "error": self.to_string(),
            "code": Self::CODE,
            "applied": false,
            "session": self.session,
            "recorded": self.recorded.to_json(),
            "resolved": self.resolved.to_json(),
        })
    }
}

impl fmt::Display for StoreMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "store_mismatch: session '{}' belongs to {}, but this process resolved {}; \
             nothing was written. Run the command with the session's backend settings \
             (the KOTO_SESSION_* variables or the session.backend configuration it was \
             created with)",
            self.session, self.recorded, self.resolved
        )
    }
}

impl std::error::Error for StoreMismatch {}

/// The [`StoreMismatch`] `e` failed with, whatever context was added since.
pub fn store_mismatch(e: &anyhow::Error) -> Option<&StoreMismatch> {
    e.chain().find_map(|c| c.downcast_ref::<StoreMismatch>())
}

fn cell() -> &'static OnceLock<StoreRef> {
    static RESOLVED: OnceLock<StoreRef> = OnceLock::new();
    &RESOLVED
}

/// Record the store this process resolved. The first call wins: a process
/// resolves its backend once.
pub fn set_resolved(store: StoreRef) {
    let _ = cell().set(store);
}

/// The store this process resolved, `None` when nothing recorded one.
pub fn resolved() -> Option<&'static StoreRef> {
    #[cfg(test)]
    if let Some(store) = TEST_RESOLVED.with(|c| c.borrow().clone()) {
        return Some(Box::leak(Box::new(store)));
    }
    cell().get()
}

#[cfg(test)]
thread_local! {
    static TEST_RESOLVED: std::cell::RefCell<Option<StoreRef>> =
        const { std::cell::RefCell::new(None) };
}

/// For a unit test: make this thread's process store `store` until the guard
/// it returns is dropped.
#[cfg(test)]
pub(crate) fn set_resolved_for_test(store: StoreRef) -> TestStoreGuard {
    TEST_RESOLVED.with(|c| *c.borrow_mut() = Some(store));
    TestStoreGuard
}

#[cfg(test)]
pub(crate) struct TestStoreGuard;

#[cfg(test)]
impl Drop for TestStoreGuard {
    fn drop(&mut self) {
        TEST_RESOLVED.with(|c| *c.borrow_mut() = None);
    }
}

/// A push failure this process noted for a session
/// (DESIGN-koto-cloud-write-integrity, Decision 3): what the command that
/// made the write reports once it reaches its print, in place of its own
/// answer. Only the kind travels here, never an error's text, so nothing a
/// bucket said can reach stdout through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotedPush {
    /// The bucket couldn't be reached or refused the credentials.
    Owed(crate::session::cloud::PushReason),
    /// Another host wrote the session first.
    Conflict,
}

type NotedMap = std::collections::HashMap<String, NotedPush>;

#[cfg(not(test))]
fn with_noted<R>(f: impl FnOnce(&mut NotedMap) -> R) -> R {
    // Process-wide: a push can run on a worker thread of the write.
    static NOTED: std::sync::Mutex<Option<NotedMap>> = std::sync::Mutex::new(None);
    let mut guard = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(NotedMap::new))
}

// Per thread under test, so unit tests running side by side in one process
// never read each other's failures.
#[cfg(test)]
thread_local! {
    static TEST_NOTED: std::cell::RefCell<NotedMap> = std::cell::RefCell::new(NotedMap::new());
}

#[cfg(test)]
fn with_noted<R>(f: impl FnOnce(&mut NotedMap) -> R) -> R {
    TEST_NOTED.with(|c| f(&mut c.borrow_mut()))
}

/// Note that a push of `session` failed with `failure`. A conflict wins over
/// an owed failure, since resolving it is what the caller must do first;
/// otherwise the first failure noted stands.
pub fn note_push_failure(session: &str, failure: &crate::session::cloud::PushFailure) {
    use crate::session::cloud::PushFailure;
    let noted = match failure {
        PushFailure::Owed { reason, .. } => NotedPush::Owed(*reason),
        PushFailure::Conflict { .. } => NotedPush::Conflict,
    };
    with_noted(|map| match map.get(session) {
        Some(NotedPush::Conflict) => {}
        Some(NotedPush::Owed(_)) if noted != NotedPush::Conflict => {}
        _ => {
            map.insert(session.to_string(), noted);
        }
    });
}

/// The push failure this process noted for `session`, if any.
pub fn noted_push_failure(session: &str) -> Option<NotedPush> {
    with_noted(|map| map.get(session).copied())
}

/// Each session directory whose log this process pushed without its
/// unfinished last line, with the mark that keeps the log owed for that line.
type LeftOutMap = std::collections::HashMap<std::path::PathBuf, u64>;

#[cfg(not(test))]
fn with_left_out<R>(f: impl FnOnce(&mut LeftOutMap) -> R) -> R {
    // Process-wide: a push can run on a worker thread of the write.
    static LEFT_OUT: std::sync::Mutex<Option<LeftOutMap>> = std::sync::Mutex::new(None);
    let mut guard = LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(LeftOutMap::new))
}

#[cfg(test)]
thread_local! {
    static TEST_LEFT_OUT: std::cell::RefCell<LeftOutMap> =
        std::cell::RefCell::new(LeftOutMap::new());
}

#[cfg(test)]
fn with_left_out<R>(f: impl FnOnce(&mut LeftOutMap) -> R) -> R {
    TEST_LEFT_OUT.with(|c| f(&mut c.borrow_mut()))
}

/// Note that a push of the log in `dir` sent all but its unfinished last line,
/// for which the log stays owed under `mark`.
pub fn note_line_left_out(dir: &std::path::Path, mark: u64) {
    with_left_out(|map| map.insert(dir.to_path_buf(), mark));
}

/// The mark this process noted last for `dir` ([`note_line_left_out`]).
pub fn line_left_out(dir: &std::path::Path) -> Option<u64> {
    with_left_out(|map| map.get(dir).copied())
}

/// What this process wrote on its own account, for the check on a command's
/// error path (`cli::write_contract`): what a session owes the bucket says
/// that somebody's write isn't pushed, and only this says whether the
/// command that failed made one.
///
/// A local write is noted before it is made, so one that fails half way
/// counts. A write that certainly didn't happen is taken back
/// ([`take_back_own_write`]). A write to the bucket is noted by its answer
/// ([`note_bucket_write`]).
#[derive(Default)]
struct OwnWrites {
    /// Writes to each session's local directory.
    sessions: std::collections::HashMap<std::path::PathBuf, usize>,
    /// Whether a command of the workflow was started: what it did can't be
    /// told from here.
    ran_command: bool,
    /// Whether the bucket took, or may have taken, a PUT or DELETE that
    /// isn't the push of an older write.
    wrote_bucket: bool,
    /// How many pushes of older writes are running ([`push_older_writes`]).
    older_pushes: usize,
    /// Whether the command's error says itself what it wrote
    /// ([`error_names_own_writes`]).
    named_in_error: bool,
}

#[cfg(not(test))]
fn with_own_writes<R>(f: impl FnOnce(&mut OwnWrites) -> R) -> R {
    // Process-wide: an upload runs on a worker thread of the write.
    static OWN: std::sync::Mutex<Option<OwnWrites>> = std::sync::Mutex::new(None);
    let mut guard = OWN.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(OwnWrites::default))
}

#[cfg(test)]
thread_local! {
    static TEST_OWN: std::cell::RefCell<OwnWrites> =
        std::cell::RefCell::new(OwnWrites::default());
}

#[cfg(test)]
fn with_own_writes<R>(f: impl FnOnce(&mut OwnWrites) -> R) -> R {
    TEST_OWN.with(|c| f(&mut c.borrow_mut()))
}

/// For a unit test: forget what this thread wrote so far.
#[cfg(test)]
pub(crate) fn forget_own_writes_for_test() {
    with_own_writes(|own| *own = OwnWrites::default());
}

/// For a unit test: how many writes to `dir` this thread noted, and whether
/// it noted a write to the bucket.
#[cfg(test)]
pub(crate) fn own_writes_for_test(dir: &std::path::Path) -> (usize, bool) {
    with_own_writes(|own| {
        (
            own.sessions.get(dir).copied().unwrap_or_default(),
            own.wrote_bucket,
        )
    })
}

/// Note that this process is about to write to the session whose local
/// directory is `dir`. [`crate::session::owed::mark`] and
/// [`crate::session::sync_stamp::mark_owed`] do it for the write they
/// precede. A write that marks nothing owed, or marks it with their
/// `_for_push` forms, calls this itself. Only the version record's count
/// goes up without a note: it counts a write that has its own.
pub fn note_own_write(dir: &std::path::Path) {
    with_own_writes(|own| *own.sessions.entry(dir.to_path_buf()).or_default() += 1);
}

/// Take back one [`note_own_write`] of `dir`, for a write that failed and
/// changed nothing: a refusal that says so by its type, or a file seen to be
/// as it was. A write that may have landed, or part of one, keeps its note.
pub fn take_back_own_write(dir: &std::path::Path) {
    with_own_writes(|own| {
        if let Some(count) = own.sessions.get_mut(dir) {
            *count = count.saturating_sub(1);
        }
    });
}

/// Note that this process started a command of the workflow.
pub fn note_command_started() {
    with_own_writes(|own| own.ran_command = true);
}

/// Note that the bucket took a PUT or DELETE of this command, or may have:
/// one whose answer was lost counts, one the bucket refused doesn't. The
/// bucket handle ([`crate::session::gated::GatedBucket`]) calls it, except
/// for a request sent while [`pushing_older_writes`] holds.
pub fn note_bucket_write() {
    with_own_writes(|own| own.wrote_bucket = true);
}

/// Whether a request sent now isn't a write of this command
/// ([`push_older_writes`]).
pub fn pushing_older_writes() -> bool {
    with_own_writes(|own| own.older_pushes > 0)
}

/// Until the guard is dropped, the requests this process sends say nothing
/// about whether this command wrote ([`note_bucket_write`]). They push
/// writes that were noted when they were made, or that an earlier command
/// made, or they write what no answer of the command speaks of: a probe of
/// the bucket, a pointer that means nothing without its record, or the
/// anchor's note of which sessions its agent works on.
#[must_use = "the exception ends when the guard is dropped"]
pub fn push_older_writes() -> OlderPush {
    with_own_writes(|own| own.older_pushes += 1);
    OlderPush(())
}

/// The guard of [`push_older_writes`].
pub struct OlderPush(());

impl Drop for OlderPush {
    fn drop(&mut self) {
        with_own_writes(|own| own.older_pushes = own.older_pushes.saturating_sub(1));
    }
}

/// Note that the error about to be printed names every write this command
/// made, so [`wrote`] has nothing to add to it. For a command that did part
/// of its work, such as one that wrote to one session before another one
/// refused it, or stored a context key and couldn't log it: only its own
/// error can say which part is there.
pub fn error_names_own_writes() {
    with_own_writes(|own| own.named_in_error = true);
}

/// Whether this process may have written something that a failed command
/// has to answer for: to the session whose local directory is `dir`, to the
/// bucket, or through a command of the workflow. Not when its error already
/// does ([`error_names_own_writes`]).
pub fn wrote(dir: &std::path::Path) -> bool {
    with_own_writes(|own| {
        !own.named_in_error
            && (own.ran_command
                || own.wrote_bucket
                || own.sessions.get(dir).is_some_and(|n| *n > 0))
    })
}

/// Whether this process runs a verb that only reads
/// ([`set_read_only_process`]): a read then never pushes a batch another
/// command left open, so a reader sends no write request.
pub fn read_only_process() -> bool {
    READ_ONLY_PROCESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Record that this process runs a verb that only reads.
pub fn set_read_only_process() {
    READ_ONLY_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

static READ_ONLY_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a push of `session`'s state log or batch marker already failed
/// in this process ([`give_up_pushes`]) and that stops the pushes after it
/// ([`set_one_push_attempt`]): the writes that follow are kept on this
/// host and owed, with no request, so an outage costs a command at most
/// one failed attempt per object. A failed push of an object no other
/// write repeats (the template, the summary) stops nothing.
///
/// A session this process writes with no request ([`offline_for`]) is
/// given up from the start.
pub fn push_given_up(session: &str) -> bool {
    offline_for(session)
        || (ONE_PUSH_ATTEMPT.load(std::sync::atomic::Ordering::Relaxed)
            && lock_given_up().contains(session))
}

/// The two exceptions a writing command accepts on its command line
/// (`koto --offline`, `koto --allow-store-mismatch`), and nowhere else.
///
/// Under either, the process writes this host's copy only and sends no
/// request: the writes are kept here and owed, and the next command without
/// the flag pushes them. `--allow-store-mismatch` also lets the store guard
/// pass a session whose header records another store.
static OFFLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ALLOW_MISMATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lock_offline_sessions() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static SESSIONS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    SESSIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

fn lock_allowed_sessions() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static SESSIONS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    SESSIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Make this process send no request to the bucket for any session.
pub fn set_offline() {
    OFFLINE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this process sends no request to the bucket at all
/// ([`set_offline`]).
pub fn offline() -> bool {
    OFFLINE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Make this process send no request for `session` alone: a session on
/// another store that `koto session prune --allow-store-mismatch` acts on.
pub fn set_offline_session(session: &str) {
    lock_offline_sessions().insert(session.to_string());
}

/// [`set_offline_session`] until the guard is dropped, for writes whose
/// push comes later in the same command.
#[must_use = "requests are sent again when the guard is dropped"]
pub(crate) fn hold_requests_for(session: &str) -> HeldRequests {
    HeldRequests(
        lock_offline_sessions()
            .insert(session.to_string())
            .then(|| session.to_string()),
    )
}

/// The guard of [`hold_requests_for`]: the session, unless this process sent
/// no request for it before either.
pub(crate) struct HeldRequests(Option<String>);

impl Drop for HeldRequests {
    fn drop(&mut self) {
        if let Some(session) = &self.0 {
            lock_offline_sessions().remove(session);
        }
    }
}

/// Whether this process sends no request for `session`.
pub fn offline_for(session: &str) -> bool {
    offline() || lock_offline_sessions().contains(session)
}

/// The sessions this process sends no request for on their own
/// ([`set_offline_session`]), beside the whole-process [`offline`].
pub fn offline_sessions() -> Vec<String> {
    lock_offline_sessions().iter().cloned().collect()
}

/// Let the store guard pass every session whose header records another
/// store (`--allow-store-mismatch` on a writing verb).
pub fn set_allow_store_mismatch() {
    ALLOW_MISMATCH.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Let the store guard pass `session` alone, whatever store its header
/// records (a prune candidate under `--allow-store-mismatch`).
pub fn allow_store_mismatch_for(session: &str) {
    lock_allowed_sessions().insert(session.to_string());
}

/// Whether the store guard lets a mismatch on `session` through.
pub fn mismatch_allowed(session: &str) -> bool {
    ALLOW_MISMATCH.load(std::sync::atomic::Ordering::Relaxed)
        || lock_allowed_sessions().contains(session)
}

/// Record that a push every later write of `session` would repeat failed
/// ([`push_given_up`]).
pub fn give_up_pushes(session: &str) {
    lock_given_up().insert(session.to_string());
}

fn lock_given_up() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static GIVEN_UP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    GIVEN_UP
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// A push the bucket refused outright, as the command reports it: the
/// refusal's code and its own fixed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRefusal {
    /// `session_migrated` or `session_superseded`.
    pub code: &'static str,
    /// The refusal's message, which begins with its code.
    pub message: String,
    /// The fields printed beside the error: for a replace seal, the
    /// successor's id and its place.
    pub fields: serde_json::Value,
}

/// Record that the bucket refused a push of `session` outright: the
/// session was imported elsewhere, rebound or superseded. What it holds
/// can't be pushed from here at all, so the command reports that refusal
/// with its own code rather than as a write that is owed
/// ([`push_refused`]), and never answers as if the write were confirmed.
pub fn note_push_refused(session: &str, refusal: Option<PushRefusal>) {
    lock_refused().insert(session.to_string(), refusal);
}

/// Whether a push of `session` was refused in this process
/// ([`note_push_refused`]).
pub fn push_refused(session: &str) -> bool {
    lock_refused().contains_key(session)
}

/// The refusal a push of `session` met in this process, when it was typed
/// ([`note_push_refused`]).
pub fn noted_refusal(session: &str) -> Option<PushRefusal> {
    lock_refused().get(session).cloned().flatten()
}

type RefusedMap = std::collections::HashMap<String, Option<PushRefusal>>;

fn lock_refused() -> std::sync::MutexGuard<'static, RefusedMap> {
    static REFUSED: std::sync::OnceLock<std::sync::Mutex<RefusedMap>> = std::sync::OnceLock::new();
    REFUSED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Make the first failed push of a session the last one this process
/// tries ([`push_given_up`]). The CLI sets it for a writing command, which
/// reports what is owed once it is done; code that retries in-process (and
/// the unit tests of it) leaves it unset.
pub fn set_one_push_attempt() {
    ONE_PUSH_ATTEMPT.store(true, std::sync::atomic::Ordering::Relaxed);
}

static ONE_PUSH_ATTEMPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a write by a process on `resolved` to a session recorded on
/// `recorded` is allowed, by the table in this module's header.
pub fn allowed(recorded: &StoreRef, resolved: &StoreRef) -> bool {
    if recorded.kind != "cloud" {
        return true;
    }
    if resolved.kind != "cloud" {
        return false;
    }
    match &recorded.bucket {
        None => true,
        Some(bucket) => resolved.bucket.as_deref() == Some(bucket.as_str()),
    }
}

/// Compare `recorded`, a session's header store, with `resolved`.
pub fn compare(
    session: &str,
    recorded: Option<&StoreRef>,
    resolved: &StoreRef,
) -> Result<(), StoreMismatch> {
    match recorded {
        Some(recorded) if !allowed(recorded, resolved) => Err(StoreMismatch {
            session: session.to_string(),
            recorded: recorded.clone(),
            resolved: resolved.clone(),
        }),
        _ => Ok(()),
    }
}

/// The part of a header line the guard reads. Everything else is ignored, so
/// a header of either kind (a workflow session, an anchor) parses.
#[derive(Deserialize)]
struct HeaderStore {
    #[serde(default)]
    origin: Option<OriginStore>,
}

#[derive(Deserialize)]
struct OriginStore {
    store: StoreRef,
}

/// The store a header line records, `None` when the line records no origin
/// or isn't a header.
pub fn recorded_in_header_line(line: &str) -> Option<StoreRef> {
    serde_json::from_str::<HeaderStore>(line)
        .ok()
        .and_then(|h| h.origin)
        .map(|o| o.store)
}

/// Refuse a write to `session`, whose log's first line is `line`, when this
/// process recorded a store and the header's differs from it.
pub fn check_header_line(session: &str, line: &str) -> Result<(), StoreMismatch> {
    let Some(resolved) = resolved() else {
        return Ok(());
    };
    // `--allow-store-mismatch`: the write goes on, on this host's copy only.
    if mismatch_allowed(session) {
        return Ok(());
    }
    compare(session, recorded_in_header_line(line).as_ref(), resolved)
}

/// The first line of the log in `session_dir`, read from this host's copy
/// only; `None` when there is no log here.
pub fn local_header_line(session_dir: &Path, session: &str) -> Option<String> {
    use std::io::BufRead;
    let path = session_dir.join(crate::session::state_file_name(session));
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    Some(line)
}

/// Refuse a write to `session`, kept on this host in `session_dir`, when
/// this process recorded a store and the session's header records another.
/// Reads this host's copy of the header only, and nothing when no store was
/// recorded; a session with no log here passes.
pub fn check_session_dir(session_dir: &Path, session: &str) -> Result<(), StoreMismatch> {
    if resolved().is_none() {
        return Ok(());
    }
    match local_header_line(session_dir, session) {
        Some(line) => check_header_line(session, &line),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud(b: &str) -> StoreRef {
        StoreRef::cloud(Some(b.to_string()))
    }

    #[test]
    fn the_table_allows_and_refuses_as_documented() {
        let local = StoreRef::local();
        let unnamed = StoreRef::cloud(None);
        // A local header is allowed whatever the process resolved.
        assert!(allowed(&local, &local));
        assert!(allowed(&local, &cloud("b")));
        // A matching bucket, and a cloud header with no bucket recorded.
        assert!(allowed(&cloud("b"), &cloud("b")));
        assert!(allowed(&unnamed, &cloud("c")));
        // A local process, or another bucket.
        assert!(!allowed(&cloud("b"), &local));
        assert!(!allowed(&cloud("b"), &cloud("c")));
        assert!(!allowed(&unnamed, &local));
    }

    #[test]
    fn a_header_with_no_origin_is_allowed() {
        let _g = set_resolved_for_test(StoreRef::local());
        assert!(check_header_line("s", r#"{"schema_version":1}"#).is_ok());
    }

    #[test]
    fn a_cloud_header_under_a_local_process_is_refused_with_both_stores() {
        let _g = set_resolved_for_test(StoreRef::local());
        let line = r#"{"origin":{"anchor":"/w","store":{"kind":"cloud","base":"/h","bucket":"b","prefix":"p"}}}"#;
        let refused = check_header_line("s", line).unwrap_err();
        assert_eq!(refused.recorded, cloud("b"));
        assert_eq!(refused.resolved, StoreRef::local());
        let json = refused.to_json();
        assert_eq!(json["code"], "store_mismatch");
        assert_eq!(json["applied"], false);
        assert_eq!(
            json["recorded"],
            serde_json::json!({"kind": "cloud", "bucket": "b"})
        );
        assert_eq!(json["resolved"], serde_json::json!({"kind": "local"}));
    }

    #[test]
    fn a_noted_conflict_wins_over_an_owed_failure_and_the_first_owed_stands() {
        use crate::session::cloud::{PushFailure, PushReason};
        let owed = |reason| PushFailure::Owed {
            reason,
            owed: Vec::new(),
        };
        assert_eq!(noted_push_failure("n1"), None);
        note_push_failure("n1", &owed(PushReason::CredentialsRejected));
        note_push_failure("n1", &owed(PushReason::Unreachable));
        assert_eq!(
            noted_push_failure("n1"),
            Some(NotedPush::Owed(PushReason::CredentialsRejected))
        );
        note_push_failure("n1", &PushFailure::Conflict { owed: Vec::new() });
        note_push_failure("n1", &owed(PushReason::Unreachable));
        assert_eq!(noted_push_failure("n1"), Some(NotedPush::Conflict));
        // Kept per session.
        assert_eq!(noted_push_failure("n2"), None);
    }

    #[test]
    fn no_recorded_store_means_no_check() {
        let line =
            r#"{"origin":{"anchor":"/w","store":{"kind":"cloud","base":"/h","bucket":"b"}}}"#;
        assert!(check_header_line("s", line).is_ok());
    }
    /// A session directory under `base` named `name` whose header records
    /// the cloud store on bucket `b`, with one event after it.
    fn cloud_session(base: &Path, name: &str) -> std::path::PathBuf {
        use crate::engine::types::{EventPayload, StateFileHeader};
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": name,
            "template_hash": "deadbeef",
            "created_at": "2026-01-01T00:00:00Z",
            "origin": {"anchor": "/w", "store": {"kind": "cloud", "base": "/h", "bucket": "b"}},
        }))
        .unwrap();
        let path = dir.join(crate::session::state_file_name(name));
        crate::engine::persistence::append_header(&path, &header).unwrap();
        crate::engine::persistence::append_event(
            &path,
            &EventPayload::Rewound {
                from: "a".into(),
                to: "b".into(),
                rationale: None,
                opens_epoch: None,
            },
            "2026-01-01T00:00:01Z",
        )
        .unwrap();
        path
    }

    /// The append path refuses on its own, with no CLI in front of it: the
    /// log is left as it was.
    #[test]
    fn the_append_path_refuses_a_mismatched_store() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = cloud_session(tmp.path(), "s");
        let before = std::fs::read(&path).unwrap();
        let _g = set_resolved_for_test(StoreRef::local());
        let err = crate::engine::persistence::append_event(
            &path,
            &crate::engine::types::EventPayload::Rewound {
                from: "b".into(),
                to: "a".into(),
                rationale: None,
                opens_epoch: None,
            },
            "2026-01-01T00:00:02Z",
        )
        .unwrap_err();
        let refused = store_mismatch(&err).expect("a store mismatch");
        assert_eq!(refused.session, "s");
        assert_eq!(refused.recorded, cloud("b"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// A backend mutator that doesn't append (cleanup) refuses the same
    /// way, and the session's directory stays.
    #[test]
    fn a_backend_mutator_refuses_a_mismatched_store() {
        use crate::session::{Backend, SessionBackend};
        let tmp = tempfile::TempDir::new().unwrap();
        let path = cloud_session(tmp.path(), "s");
        let backend = Backend::Local(crate::session::local::LocalBackend::with_base_dir(
            tmp.path().to_path_buf(),
        ));
        let _g = set_resolved_for_test(StoreRef::cloud(Some("c".to_string())));
        let err = backend.cleanup("s").unwrap_err();
        let refused = store_mismatch(&err).expect("a store mismatch");
        assert_eq!(refused.resolved, cloud("c"));
        assert!(path.exists());
    }

    #[test]
    fn a_write_is_answered_for_by_its_own_session_until_it_is_taken_back() {
        forget_own_writes_for_test();
        let (a, b) = (std::path::Path::new("/x/a"), std::path::Path::new("/x/b"));
        assert!(!wrote(a));
        note_own_write(a);
        assert!(wrote(a));
        assert!(!wrote(b), "another session's");
        // One taken back of two leaves one.
        note_own_write(a);
        take_back_own_write(a);
        assert!(wrote(a));
        take_back_own_write(a);
        assert!(!wrote(a));
        // More taken back than noted doesn't swallow the next write.
        take_back_own_write(a);
        note_own_write(a);
        assert!(wrote(a));
    }

    #[test]
    fn a_started_command_counts_for_every_session() {
        forget_own_writes_for_test();
        note_command_started();
        assert!(wrote(std::path::Path::new("/x/a")));
    }

    #[test]
    fn older_writes_are_pushed_until_the_last_guard_is_dropped() {
        forget_own_writes_for_test();
        assert!(!pushing_older_writes());
        {
            let _outer = push_older_writes();
            drop(push_older_writes());
            // The outer push is still running.
            assert!(pushing_older_writes());
        }
        assert!(!pushing_older_writes());
    }

    #[test]
    fn a_write_to_the_bucket_counts_for_every_session() {
        forget_own_writes_for_test();
        note_bucket_write();
        assert!(wrote(std::path::Path::new("/x/a")));
    }

    #[test]
    fn an_error_that_names_its_writes_leaves_nothing_to_answer_for() {
        forget_own_writes_for_test();
        let dir = std::path::Path::new("/x/a");
        note_own_write(dir);
        note_bucket_write();
        note_command_started();
        assert!(wrote(dir));
        error_names_own_writes();
        assert!(!wrote(dir));
    }
}
