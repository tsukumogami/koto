//! `koto session replace` on the local backend (DESIGN-session-replace.md,
//! Decisions 1 to 4).
//!
//! The order, and why each step sits where it does:
//!
//! 1. Read N's log (the cut), then take the per-name lock
//!    `<sessions>/.replace-<N>.lock`, waiting up to `--wait`. Reading the cut
//!    first lets a second run that lost the race tell, once it holds the
//!    lock, whether the winner replaced the same cut (it exits 0 naming the
//!    winner) or a later one (it refuses).
//! 2. Under the per-name lock, finish or remove every earlier attempt on N
//!    (`.replace-<N>-<sid>/`). An attempt whose seal is in N's log is
//!    finished, since N already refuses every write; one with no seal is
//!    dead and removed.
//! 3. Refuse the states (sealed, superseded, `--expect-state`, a taken
//!    `--as` name) and every tie the command finds, all before anything is
//!    written.
//! 4. Build the successor in `.replace-<N>-<sid>/<target>/`: carried keys,
//!    decision areas, copies of other sessions' entries aimed at N's ids, a
//!    manifest, and its log last, at the pending schema version. Then check
//!    every placed part against the package index.
//! 5. Take N's tick lock (waiting up to `--wait`), its state lock and its
//!    manifest lock; under them check the log still holds exactly the cut's
//!    bytes and the same session id, that an `--as` name is still free, and
//!    that no decision copy has landed in the areas a replace doesn't carry
//!    (one arrives with no log line), then seal it with a `replaced` fence.
//!    The packs marker follows, written by the finishing step so a re-run
//!    after a kill between the fence and the marker writes it.
//! 6. Swap the successor into N's directory with one exchange, so the name
//!    is never empty; move the sealed source aside to `N_r<k>`; carry
//!    entries recorded aimed at N since the cut; release the successor's
//!    header to the current schema version; remove the staging directory.
//!    A name another session took meanwhile refuses and is left as it is:
//!    from the seal until the successor is at its name, the staging
//!    directory holds its only copy.
//!
//! The package is built without N's locks and checked byte for byte under
//! them, so a large copy never holds up N's ticks. A kill before the seal
//! leaves N as it was; a kill after it leaves an attempt the next run
//! finishes, reporting `resumed: true`.
//!
//! What step 5 leaves open: a child puts its decision copy into N under none
//! of N's locks. The child checks after its put whether N was sealed
//! (`recheck` in `src/decisions/children/start_copy.rs`), and then keeps the
//! copy owed until it reaches the successor. A copy whose put and check both
//! fall between step 5's last read and the seal is missed by both, and stays
//! in the sealed source. So does any copy put into a source sealed under
//! `--as`, where a retry would only come back to it (koto#1167).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::children::Gone;
use super::copies::{self, Filed, Note, Notes, Recorder};
use super::package::{self, Contents, Cut};
use super::{
    fault, mint_session_id, pause, progress, ReplaceError, ReplaceErrorCode, ReplaceOutcome,
    ReplaceRequest,
};
use crate::engine::persistence::SupersedeFence;
use crate::engine::types::{
    AbsorbedSession, SessionAbsorbedEvent, SessionPlace, SessionStoreIdentity, SupersedeActor,
    CURRENT_SCHEMA_VERSION, PENDING_SCHEMA_VERSION,
};
use crate::session::local::LocalBackend;
use crate::session::{state_file_name, SessionBackend, SessionError};

/// The place prefix a local session's place carries.
pub const LOCAL_PREFIX: &str = "local";

/// The attempt record in a staging directory's root.
const ATTEMPT_FILE: &str = "attempt.json";

/// The package index in a staging directory's root.
const PACKAGE_FILE: &str = "package.json";

/// Written in a staging directory's root just before the seal: the source
/// may carry this attempt's seal from here on. It answers for a source that
/// was removed afterwards, whose log can't say.
const SEALING_FILE: &str = "sealing";

/// The highest `k` tried for the sealed source's `N_r<k>`.
const MAX_SUFFIX: u32 = 10_000;

/// Everything a replace takes from the command beyond the request: who runs
/// it, and the checks only the command can make (ties held by other
/// sessions, migration).
pub struct Context<'a> {
    pub actor: SupersedeActor,
    /// Called under the per-name lock once the source's own states pass,
    /// with the workspace prefix the source was read from under the cloud
    /// backend; refuses with every tie it finds, and returns the missing
    /// children the caller said have stopped.
    pub check: &'a Check<'a>,
}

/// See [`Context::check`].
pub type Check<'a> = dyn Fn(&Cut, Option<&str>) -> Result<Gone, ReplaceError> + 'a;

pub(super) fn staging_name(name: &str, sid: &str) -> String {
    format!(".replace-{name}-{sid}")
}

fn place(name: &str) -> SessionPlace {
    SessionPlace {
        prefix: LOCAL_PREFIX.to_string(),
        name: name.to_string(),
    }
}

fn place_json(name: &str) -> Value {
    json!({"prefix": LOCAL_PREFIX, "name": name})
}

fn log_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(state_file_name(name))
}

/// The header of the log at `path`, as JSON, or `None` when it can't be
/// read.
fn header_of(path: &Path) -> Option<Value> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// The fence in the log at `path`, when it holds one.
fn fence_of(path: &Path) -> Option<SupersedeFence> {
    let (_, events) = crate::engine::persistence::read_events(path).ok()?;
    crate::engine::persistence::superseded_by(&events)
}

pub(super) fn now() -> String {
    koto_session_reader::engine::types::now_iso8601()
}

pub(super) fn io_failed(
    stage: &'static str,
    sealed: bool,
    what: &str,
    e: impl std::fmt::Display,
) -> ReplaceError {
    ReplaceError::failed(stage, sealed, format!("{what}: {e}"))
}

/// The per-name lock, held for the whole run.
pub(super) struct NameLock {
    _file: std::fs::File,
}

pub(super) fn lock_name(base: &Path, name: &str, wait: Duration) -> Result<NameLock, ReplaceError> {
    let path = base.join(format!(".replace-{name}.lock"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| io_failed("checking", false, "the replace lock can't be opened", e))?;
    match crate::session::tick_lock::flock_within(&file, wait, Instant::now()) {
        Ok(Some(_)) => Ok(NameLock { _file: file }),
        Ok(None) => Err(busy(format!(
            "another replace of '{name}' is still running after {} seconds; nothing was \
                 written",
            wait.as_secs()
        ))),
        Err(e) => Err(io_failed(
            "checking",
            false,
            "the replace lock can't be taken",
            e,
        )),
    }
}

pub(super) fn busy(message: String) -> ReplaceError {
    ReplaceError::new(ReplaceErrorCode::SessionBusy, message).run_again()
}

/// The source's locks, held from the re-check through the swap. Each lock
/// belongs to an open file inside N's directory, so it moves with the
/// directory and a writer waiting on it wakes to find another session at
/// the path (step 1's session-id check refuses it).
struct SourceLocks {
    _tick: Option<std::fs::File>,
    _state: crate::session::SessionLock,
}

fn lock_source(
    local: &LocalBackend,
    name: &str,
    wait: Duration,
) -> Result<SourceLocks, ReplaceError> {
    let dir = local.base_dir().join(name);
    let tick = crate::session::tick_lock::open(&dir)
        .map_err(|e| io_failed("sealing", false, "the tick lock can't be opened", e))?;
    if let Some(file) = &tick {
        match crate::session::tick_lock::flock_within(file, wait, Instant::now()) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(busy(format!(
                    "'{name}' is mid-tick: its tick lock stayed held for {} seconds; \
                         nothing was written. Run the replace again once the tick ends",
                    wait.as_secs()
                ))
                .stage("sealing"))
            }
            Err(e) => {
                return Err(io_failed(
                    "sealing",
                    false,
                    "the tick lock can't be taken",
                    e,
                ))
            }
        }
    }
    let state = match local.lock_state_file(name) {
        Ok(lock) => lock,
        Err(SessionError::Locked { .. }) => {
            return Err(busy(format!(
                "'{name}''s state log is locked by another command; nothing was written"
            ))
            .stage("sealing"))
        }
        Err(e) => {
            return Err(io_failed(
                "sealing",
                false,
                "the state log can't be locked",
                e,
            ))
        }
    };
    Ok(SourceLocks {
        _tick: tick,
        _state: state,
    })
}

/// Replace `req.name` on `local`.
pub fn replace(
    local: &LocalBackend,
    req: &ReplaceRequest,
    ctx: &Context<'_>,
) -> Result<ReplaceOutcome, ReplaceError> {
    let base = local.base_dir().to_path_buf();
    let name = req.name.as_str();
    let target = req.target().to_string();
    progress("checking");

    if name.starts_with(crate::session::anchor::ANCHOR_PREFIX) {
        return Err(ReplaceError::new(
            ReplaceErrorCode::SourceIsAnchor,
            format!("'{name}' is an anchor, which records an agent session and is never replaced"),
        ));
    }
    if req.as_name.is_none() && !crate::engine::atomic_fs::exchange_supported(&base) {
        return Err(ReplaceError::new(
            ReplaceErrorCode::Unsupported,
            format!(
                "the filesystem holding {} can't swap two directories in one step, which \
                 replacing a session under its own name needs; replace it under another name \
                 with --as",
                base.display()
            ),
        ));
    }

    // The cut, read before the per-name lock (see the module doc). A name
    // whose header is still pending holds an earlier run's successor: the
    // sweep below finishes it.
    let dir = base.join(name);
    let log = log_of(&dir, name);
    let early = match header_of(&log) {
        Some(h) if h["schema_version"].as_u64() == Some(PENDING_SCHEMA_VERSION as u64) => None,
        Some(_) => Some(package::read_cut(&log)?),
        None if dir.is_dir() => Some(package::read_cut(&log)?),
        None => None,
    };
    pause("cut");

    let _name_lock = lock_name(&base, name, req.wait)?;

    progress("sweeping");
    let mut swept = 0;
    for (staging, attempt) in attempts(&base, name) {
        match finish_attempt(local, &staging, &attempt)? {
            Some(outcome) => {
                return Ok(ReplaceOutcome { swept, ..outcome });
            }
            None => {
                std::fs::remove_dir_all(&staging).map_err(|e| {
                    io_failed("sweeping", false, "a dead attempt can't be removed", e)
                })?;
                swept += 1;
            }
        }
    }

    if !dir.is_dir() {
        return Err(ReplaceError::new(
            ReplaceErrorCode::NotFound,
            format!("no session named '{name}'"),
        ));
    }
    let cut = package::read_cut(&log)?;

    // Another run replaced N while this one waited for the lock.
    if let Some(early) = &early {
        if early.session_id() != cut.session_id() {
            let absorbed = cut.header["absorbed"].as_array();
            let same_cut = absorbed.and_then(|a| a.last()).is_some_and(|e| {
                e["session_id"] == early.session_id()
                    && e["through_seq"].as_u64() == Some(early.through_seq)
            });
            if same_cut && req.as_name.is_none() {
                return Ok(ReplaceOutcome {
                    successor_name: name.to_string(),
                    successor_id: cut.session_id().to_string(),
                    place: place_json(name),
                    source_name: name.to_string(),
                    source_id: early.session_id().to_string(),
                    sealed_at: String::new(),
                    restart: req.restart,
                    template: "unchanged".to_string(),
                    resumed: false,
                    swept,
                    winner: true,
                    children_gone: Vec::new(),
                });
            }
            return Err(ReplaceError::new(
                ReplaceErrorCode::SourceSealed,
                format!(
                    "'{name}' was replaced by another run while this one waited, from a later \
                     point of its log; the session at '{name}' is now its successor"
                ),
            )
            .successor(name));
        }
    }

    refuse_states(&base, name, req, &cut)?;
    (ctx.check)(&cut, None)?;

    // ---- the package ----
    progress("copying");
    let sid = mint_session_id()?;
    let staging = base.join(staging_name(name, &sid));
    std::fs::create_dir(&staging)
        .map_err(|e| io_failed("copying", false, "the staging directory can't be made", e))?;
    let attempt = Attempt {
        source: name.to_string(),
        target: target.clone(),
        sid: sid.clone(),
        source_id: cut.session_id().to_string(),
        restart: req.restart,
    };
    write(
        &staging.join(ATTEMPT_FILE),
        &serde_json::to_vec(&attempt.to_json()).unwrap(),
        "copying",
    )?;

    let from = local_from(local, name, &target);
    let built = match build(req, &cut, &attempt, &staging, ctx, &from) {
        Ok(built) => built,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    // ---- the seal, under N's locks ----
    progress("sealing");
    let locks = match lock_source(local, name, req.wait) {
        Ok(locks) => locks,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    // Everything from the re-check through the release runs under N's
    // manifest lock (and the tick and state locks taken above), so a
    // writer queued on any of them wakes to a released successor at the
    // path and is refused by session id.
    use crate::engine::persistence::FenceOutcome;
    let done = local.with_manifest_lock_within(name, req.wait, || {
        pause("locked");
        // The log must still be the cut: the package was built from it.
        let now_bytes = std::fs::read(&log)?;
        if now_bytes != cut.log_bytes {
            return Ok(Err(busy(format!(
                "'{name}' moved on while it was being copied (its log changed after the \
                     cut); nothing was sealed. Run the replace again"
            ))
            .stage("sealing")));
        }
        if let Err(e) = crate::session::id_check::check_id_log(name, &log) {
            return Ok(Err(busy(e.to_string()).stage("sealing")));
        }
        // Another session may have taken the `--as` name while the package
        // was built. After the seal the source can't turn back, so this is
        // the last point where nothing is lost by refusing.
        if req.as_name.is_some() && base.join(&target).exists() {
            return Ok(Err(name_in_use(&target).stage("sealing")));
        }
        // A decision copy arrives with no log line, so the byte check above
        // can't see one that landed since the ties were checked. This is the
        // last read before the seal, so it misses as little as it can.
        let held = package::uncarried_local(&local.ctx_path(name));
        let ties = package::uncarried_ties(name, held.iter().map(String::as_str));
        if !ties.is_empty() {
            return Ok(Err(
                package::not_alone(name, ties, "sealed").stage("sealing")
            ));
        }
        if let Err(e) = write(&staging.join(SEALING_FILE), b"", "sealing") {
            return Ok(Err(e));
        }
        let outcome = crate::engine::persistence::append_supersede_fence(
            &log,
            &built.fence,
            &built.fence.at,
            req.wait,
        )?;
        match outcome {
            FenceOutcome::Fenced { .. } | FenceOutcome::AlreadyOurs => {}
            FenceOutcome::SupersededByOther(other) => return Ok(Err(sealed_refusal(name, &other))),
            FenceOutcome::Unavailable => {
                return Ok(Err(busy(format!(
                    "'{name}''s log stayed locked for {} seconds; nothing was sealed",
                    req.wait.as_secs()
                ))
                .stage("sealing")))
            }
        }
        // finish_sealed writes the packs marker first, so a kill between
        // the fence and the marker is repaired by the re-run.
        fault("after-fence");
        Ok(finish_sealed(
            local,
            &staging,
            &attempt,
            built.notes.clone(),
        ))
    });
    drop(locks);
    let outcome = match done {
        Ok(Some(Ok(outcome))) => outcome,
        Ok(Some(Err(e))) => {
            if !attempt_sealed(local.base_dir(), &staging, &attempt) {
                let _ = std::fs::remove_dir_all(&staging);
            }
            return Err(e);
        }
        Ok(None) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(busy(format!(
                "'{name}''s context manifest stayed locked for {} seconds; nothing was \
                     sealed",
                req.wait.as_secs()
            ))
            .stage("sealing"));
        }
        Err(e) => {
            // An error before the seal leaves N as it was; one after it
            // leaves an attempt the next run finishes.
            let sealed = attempt_sealed(local.base_dir(), &staging, &attempt);
            if !sealed {
                let _ = std::fs::remove_dir_all(&staging);
            }
            return Err(io_failed(
                "sealing",
                sealed,
                "the replace failed",
                format!("{e:#}"),
            ));
        }
    };
    Ok(ReplaceOutcome {
        resumed: false,
        swept,
        restart: req.restart,
        template: built.template,
        ..outcome
    })
}

/// The states that refuse a replace, each under its own code.
fn refuse_states(
    base: &Path,
    name: &str,
    req: &ReplaceRequest,
    cut: &Cut,
) -> Result<(), ReplaceError> {
    if let Some(fence) = crate::engine::persistence::superseded_by(&cut.events) {
        return Err(sealed_refusal(name, &fence));
    }
    if let Some(expected) = &req.expect_state {
        let current = crate::engine::persistence::derive_state_from_log(&cut.events);
        if current.as_deref() != Some(expected.as_str()) {
            return Err(ReplaceError::new(
                ReplaceErrorCode::StaleState,
                format!(
                    "'{name}' is at state '{}', not '{expected}'; nothing was written",
                    current.unwrap_or_default()
                ),
            ));
        }
    }
    if let Some(new) = &req.as_name {
        if base.join(new).exists() {
            return Err(name_in_use(new));
        }
    }
    Ok(())
}

/// The `--as` name is in use and nothing is sealed.
fn name_in_use(new: &str) -> ReplaceError {
    ReplaceError::new(
        ReplaceErrorCode::NameTaken,
        format!("a session named '{new}' already exists; pick another name for --as"),
    )
}

/// The source is sealed and another session holds the name its successor
/// was to take. The seal names that name, so the successor can't go
/// elsewhere; it waits in staging until the name is free.
fn name_taken_after_seal(attempt: &Attempt, staging: &Path) -> ReplaceError {
    let (name, target) = (&attempt.source, &attempt.target);
    ReplaceError::new(
        ReplaceErrorCode::NameTaken,
        format!(
            "'{name}' is sealed, but another session holds the name '{target}' its successor \
             takes; that session was left as it is, and the successor is kept in {}. Free the \
             name, then run the replace again to finish. `koto session cleanup {target}` frees \
             it by deleting the session there, so finish or save that one first",
            staging.display()
        ),
    )
    .stage("carrying")
    .sealed()
    .run_again()
}

pub(super) fn sealed_refusal(name: &str, fence: &SupersedeFence) -> ReplaceError {
    if fence.is_replace_seal() {
        ReplaceError::new(
            ReplaceErrorCode::SourceSealed,
            format!(
                "'{name}' was already replaced; its successor is '{}' (session id {})",
                fence.by, fence.by_session_id
            ),
        )
        .successor(fence.by.clone())
        .sealed()
    } else {
        ReplaceError::new(
            ReplaceErrorCode::SourceSuperseded,
            format!(
                "'{name}' was superseded by '{}'; replace that session instead",
                fence.by
            ),
        )
        .successor(fence.by.clone())
        .sealed()
    }
}

pub(super) fn write(path: &Path, bytes: &[u8], stage: &'static str) -> Result<(), ReplaceError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            io_failed(
                stage,
                false,
                &format!("{} can't be made", parent.display()),
                e,
            )
        })?;
    }
    crate::engine::atomic_fs::write_file_synced(path, bytes).map_err(|e| {
        io_failed(
            stage,
            false,
            &format!("{} can't be written", path.display()),
            e,
        )
    })
}

/// The attempt record a staging directory carries in its root.
#[derive(Debug, Clone)]
pub(super) struct Attempt {
    pub(super) source: String,
    pub(super) target: String,
    pub(super) sid: String,
    pub(super) source_id: String,
    pub(super) restart: bool,
}

impl Attempt {
    fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "target": self.target,
            "sid": self.sid,
            "source_id": self.source_id,
            "restart": self.restart,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            source: v["source"].as_str()?.to_string(),
            target: v["target"].as_str()?.to_string(),
            sid: v["sid"].as_str()?.to_string(),
            source_id: v["source_id"].as_str().unwrap_or_default().to_string(),
            restart: v["restart"].as_bool().unwrap_or(false),
        })
    }
}

/// Every earlier attempt on `name`: its staging directory and its record.
/// A directory with no readable record holds nothing a run can finish and
/// reads as dead.
fn attempts(base: &Path, name: &str) -> Vec<(PathBuf, Attempt)> {
    let prefix = format!(".replace-{name}-");
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(sid) = file_name.strip_prefix(&prefix) else {
            continue;
        };
        // `.replace-a-<sid>` must not be taken for an attempt on `a-b`.
        if sid.len() != 36 || !entry.path().is_dir() {
            continue;
        }
        let attempt = std::fs::read(entry.path().join(ATTEMPT_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| Attempt::from_json(&v))
            .filter(|a| a.source == name && a.sid == sid)
            .unwrap_or(Attempt {
                source: name.to_string(),
                target: String::new(),
                sid: sid.to_string(),
                source_id: String::new(),
                restart: false,
            });
        out.push((entry.path(), attempt));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// What [`sweep_dead_attempts`] did with the staging left beside a name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StagingSweep {
    /// The target of an unfinished attempt whose seal is in the session now
    /// at the name: that session is half of a pending pair.
    pub pairs_with: Option<String>,
    /// A replace of the name holds its lock, so nothing was looked at.
    pub busy: bool,
}

/// Remove the staging of every attempt on `name` that can never finish, as
/// replace's own sweep does: an attempt whose run ended unsealed, or one
/// sealed with nothing left to place. A sealed attempt with its successor
/// still to place stays, and is named. Nothing is touched while a replace
/// of the name holds its lock, and a staging directory a cloud replace
/// keeps (with its swap note or its record copy) is never touched here.
/// Costs one read of the sessions directory when no staging exists, and
/// takes no lock then.
pub fn sweep_dead_attempts(local: &LocalBackend, name: &str) -> StagingSweep {
    let base = local.base_dir();
    let mut out = StagingSweep::default();
    let found: Vec<_> = attempts(base, name)
        .into_iter()
        .filter(|(staging, _)| {
            !staging.join(crate::session::cloud::SWAP_NOTE).exists()
                && !staging.join(super::cloud::RECORD_COPY).exists()
        })
        .collect();
    if found.is_empty() {
        return out;
    }
    let Ok(_lock) = lock_name(base, name, Duration::ZERO) else {
        out.busy = true;
        return out;
    };
    for (staging, attempt) in found {
        if attempt_dead(base, &staging, &attempt) {
            // A staging directory that won't go is tried again next time.
            let _ = std::fs::remove_dir_all(&staging);
        } else {
            let at_name = log_of(&base.join(name), name);
            if fence_of(&at_name).is_some_and(|f| f.by_session_id == attempt.sid) {
                out.pairs_with.get_or_insert_with(|| attempt.target.clone());
            }
        }
    }
    out
}

/// Whether `attempt` can never finish: [`finish_attempt`]'s `None`, without
/// finishing anything.
fn attempt_dead(base: &Path, staging: &Path, attempt: &Attempt) -> bool {
    let target = attempt.target.as_str();
    target.is_empty()
        || !attempt_sealed(base, staging, attempt)
        || (!staging.join(target).exists() && !holds_id(&base.join(target), target, &attempt.sid))
}

/// Whether `attempt`'s seal is in place: in N's log, in the sealed source
/// the swap moved into staging, or past the swap with the successor at its
/// name. Before that, the attempt is dead and N is as it was.
///
/// A source that is gone, or whose name holds another session, can't say.
/// The attempt then counts as sealed when it got as far as sealing, so its
/// successor is finished rather than swept.
fn attempt_sealed(base: &Path, staging: &Path, attempt: &Attempt) -> bool {
    let ours = |path: &Path| fence_of(path).is_some_and(|f| f.by_session_id == attempt.sid);
    ours(&log_of(&base.join(&attempt.source), &attempt.source))
        || ours(&log_of(&staging.join(&attempt.source), &attempt.source))
        || holds_id(&base.join(&attempt.target), &attempt.target, &attempt.sid)
        || (staging.join(SEALING_FILE).exists()
            && !holds_id(
                &base.join(&attempt.source),
                &attempt.source,
                &attempt.source_id,
            ))
}

/// Whether the session `name` in `dir` has the id `id`.
fn holds_id(dir: &Path, name: &str, id: &str) -> bool {
    header_of(&log_of(dir, name)).is_some_and(|h| h["session_id"] == id)
}

/// Finish an earlier attempt whose seal is in place, or `None` when it
/// holds none (a dead attempt the caller removes).
fn finish_attempt(
    local: &LocalBackend,
    staging: &Path,
    attempt: &Attempt,
) -> Result<Option<ReplaceOutcome>, ReplaceError> {
    // An unsealed attempt, or one with nothing left to place and its
    // successor not at its name either (an earlier run placed it, and it was
    // removed or replaced since): the directory holds no session, so it can
    // go.
    if attempt_dead(local.base_dir(), staging, attempt) {
        return Ok(None);
    }
    eprintln!(
        "koto session replace: finishing the replace of '{}' an earlier run sealed",
        attempt.source
    );
    let outcome = finish_sealed(local, staging, attempt, Notes::default())?;
    Ok(Some(ReplaceOutcome {
        resumed: true,
        restart: attempt.restart,
        template: "unchanged".to_string(),
        ..outcome
    }))
}

/// Everything after the seal: swap the successor in (or move it to the
/// `--as` name), move the sealed source aside, carry late entries, release
/// the successor and remove the staging directory. Each step checks what is
/// already done, so a re-run after a kill at any point finishes the rest.
/// `notes` is what the build has to say once the successor is at its name.
fn finish_sealed(
    local: &LocalBackend,
    staging: &Path,
    attempt: &Attempt,
    notes: Notes,
) -> Result<ReplaceOutcome, ReplaceError> {
    let base = local.base_dir().to_path_buf();
    let name = attempt.source.as_str();
    let target = attempt.target.as_str();
    let staged = staging.join(target);
    let at_target = base.join(target);
    let is_successor = |dir: &Path| holds_id(dir, target, &attempt.sid);
    // The source this attempt sealed, and no other session that may sit at
    // its name now.
    let is_sealed_source =
        |dir: &Path| fence_of(&log_of(dir, name)).is_some_and(|f| f.by_session_id == attempt.sid);

    // The successor still waits in staging and its name is another
    // session's: refuse before writing anything.
    let name_is_free = || {
        !at_target.exists() || is_successor(&at_target) || {
            target == name && is_sealed_source(&at_target)
        }
    };
    if is_successor(&staged) && !name_is_free() {
        return Err(name_taken_after_seal(attempt, staging));
    }

    // The packs marker, in the sealed source wherever it is now: decision
    // verbs meet it through the listing they already make. It travels with
    // the directory, so writing it before any move covers every later step,
    // and a re-run after a kill between the fence and the marker writes it.
    let source_dir = if target == name {
        [&at_target, &staged]
            .into_iter()
            .find(|d| is_sealed_source(d))
            .cloned()
    } else {
        Some(base.join(name)).filter(|d| is_sealed_source(d))
    };
    if let Some(dir) = source_dir {
        let marker = dir
            .join("ctx")
            .join(koto_session_reader::decisions::REPLACED_MARKER);
        if !marker.exists() {
            if let Some(parent) = marker.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    io_failed("sealing", true, "the packs marker can't be written", e)
                })?;
            }
            write(&marker, b"{}", "sealing").map_err(|e| e.sealed())?;
        }
    }
    fault("after-seal");
    pause("sealed");

    // Put the successor at its name, which must hold nothing: the rename
    // refuses an existing target, so a session that took the name since the
    // check above is never written over.
    let place_successor = || {
        use crate::engine::atomic_fs::AtomicCreateError;
        crate::engine::atomic_fs::atomic_rename_dir(&staged, &at_target).map_err(|e| match e {
            AtomicCreateError::Collision => name_taken_after_seal(attempt, staging),
            AtomicCreateError::Io(e) => io_failed(
                "carrying",
                true,
                "the successor can't be moved to its name",
                e,
            ),
        })
    };

    let mut sealed_at = name.to_string();
    if target == name {
        // The swap: the successor takes N's directory and the sealed
        // source lands in staging, in one step.
        if is_successor(&staged) && !is_successor(&at_target) {
            if is_sealed_source(&at_target) {
                crate::engine::atomic_fs::exchange_dirs(&staged, &at_target).map_err(|e| {
                    io_failed("carrying", true, "the successor can't be swapped in", e)
                })?;
                fault("after-exchange");
            } else {
                // The sealed source was removed: the name is free, or taken.
                place_successor()?;
            }
        }
        // The sealed source, now in staging, moves aside to N_r<k>.
        if staged.is_dir() && !is_successor(&staged) {
            let k = (1..=MAX_SUFFIX)
                .find(|k| !base.join(format!("{name}_r{k}")).exists())
                .ok_or_else(|| {
                    ReplaceError::failed(
                        "carrying",
                        true,
                        format!("no free name {name}_r<k> below {MAX_SUFFIX}"),
                    )
                })?;
            let aside = format!("{name}_r{k}");
            if log_of(&staged, name).exists() {
                crate::session::local::rename_state_file(&staged, name, &aside).map_err(|e| {
                    io_failed(
                        "carrying",
                        true,
                        "the sealed source can't be renamed",
                        format!("{e:#}"),
                    )
                })?;
            }
            crate::session::local::rewrite_header_identity(&staged, &aside).map_err(|e| {
                io_failed(
                    "carrying",
                    true,
                    "the sealed source can't be renamed",
                    format!("{e:#}"),
                )
            })?;
            crate::engine::atomic_fs::atomic_rename_dir(&staged, &base.join(&aside)).map_err(
                |e| {
                    io_failed(
                        "carrying",
                        true,
                        "the sealed source can't be moved aside",
                        e,
                    )
                },
            )?;
            sealed_at = aside;
        } else if let Some(found) = sealed_source_name(&base, name, &attempt.sid) {
            sealed_at = found;
        }
    } else if is_successor(&staged) {
        place_successor()?;
    }

    // Everything below writes to the session at the name and then removes
    // the staging directory, so that session must be this successor.
    if !is_successor(&at_target) {
        return Err(ReplaceError::failed(
            "carrying",
            true,
            format!(
                "the session at '{target}' isn't the successor {} this replace made, so \
                 nothing was written to it and {} was kept",
                attempt.sid,
                staging.display()
            ),
        ));
    }

    for note in &notes.earlier {
        note.say(&at_target.display().to_string());
    }

    // Late entries: anything recorded aimed at N's ids since the cut.
    progress("carrying");
    carry_late(
        local,
        name,
        target,
        &attempt.source_id,
        &sealed_at,
        notes.present,
    )
    .map_err(|e| e.sealed().successor(target))?;

    progress("releasing");
    release(&log_of(&at_target, target))?;
    std::fs::remove_dir_all(staging).map_err(|e| {
        io_failed(
            "releasing",
            true,
            "the staging directory can't be removed",
            e,
        )
    })?;

    eprintln!(
        "koto session replace: successor {target} {} at local:{target}",
        attempt.sid
    );
    Ok(ReplaceOutcome {
        successor_name: target.to_string(),
        successor_id: attempt.sid.clone(),
        place: place_json(target),
        source_name: name.to_string(),
        source_id: attempt.source_id.clone(),
        sealed_at,
        restart: attempt.restart,
        template: "unchanged".to_string(),
        resumed: false,
        swept: 0,
        winner: false,
        children_gone: Vec::new(),
    })
}

/// The `N_r<k>` holding the source an attempt sealed, when an earlier run
/// already moved it aside.
fn sealed_source_name(base: &Path, name: &str, sid: &str) -> Option<String> {
    (1..=MAX_SUFFIX)
        .map(|k| format!("{name}_r{k}"))
        .take_while(|aside| base.join(aside).exists())
        .find(|aside| {
            fence_of(&log_of(&base.join(aside), aside)).is_some_and(|f| f.by_session_id == sid)
        })
}

/// Copy into the successor's copies area every entry another session
/// recorded aimed at the source's id that it doesn't hold yet, under the
/// session id the entry names ([`copies::place`]). A recorder
/// whose log gives it an id that can't be a folder's name is an error, and
/// the attempt stays for a run after that is settled. `notes` is what the
/// build had to say of the same records.
fn carry_late(
    local: &LocalBackend,
    source: &str,
    target: &str,
    source_id: &str,
    sealed_at: &str,
    mut notes: Vec<Note>,
) -> Result<(), ReplaceError> {
    if source_id.is_empty() {
        return Ok(());
    }
    let recorded = |session: &str, dir: &Path, id: &str| {
        LocalBackend::recorded_path(session, "session id", dir, id).map_err(|e| {
            ReplaceError::new(ReplaceErrorCode::Unreadable, e.to_string()).stage("carrying")
        })
    };
    let base = local.base_dir();
    let succ = base.join(target);
    let copies = succ.join("ctx/koto/copies");
    let shown = succ.display().to_string();
    let held = copies::held_ids(&std::fs::read(log_of(&succ, target)).unwrap_or_default());
    let there = |rel: &str| match std::fs::read(succ.join(rel)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    for recorder in recorders(local, &[source, target, sealed_at]) {
        let aimed = recorded(source, &recorder.dir.join("ctx/koto/aimed"), source_id)?;
        let folder = format!("ctx/koto/aimed/{source_id}");
        let entries = match std::fs::read_dir(&aimed) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                notes.push(Note::unchecked(&recorder.name, &folder));
                continue;
            }
        };
        copies::looked_at(&mut notes, &recorder.name, &folder);
        let mut own = None;
        for entry in entries {
            let Ok(entry) = entry else {
                notes.push(Note::unchecked(&recorder.name, &folder));
                break;
            };
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if file_name.ends_with(".lock") || file_name.starts_with('.') {
                continue;
            }
            recorded(&recorder.name, &copies, &recorder.id)?;
            // Best effort: the source is already sealed and the run can't
            // turn back, and an entry that fails to copy stays in the
            // session that recorded it, so the output names it.
            let at = format!("{folder}/{file_name}");
            let mut carry = || -> Option<(String, Filed, Option<Note>)> {
                if !entry.file_type().ok()?.is_file() {
                    return None;
                }
                let bytes = std::fs::read(entry.path()).ok()?;
                let own = own.get_or_insert_with(|| recorder.own_ids());
                let place = copies::place(&recorder.id, own, source_id, &file_name, &bytes, &held);
                let put = |rel: &str, bytes: &[u8]| write(&succ.join(rel), bytes, "carrying").ok();
                let (filed, note) =
                    copies::file(&recorder.name, &at, &place, &bytes, &held, there).ok()?;
                match &filed {
                    Filed::Held => {}
                    Filed::At(rel) => put(rel, &bytes)?,
                    Filed::Swap(to) => {
                        if let Some(old) = there(&place.rel()).ok()? {
                            put(to, &old)?;
                        }
                        put(&place.rel(), &bytes)?;
                    }
                }
                Some((place.rel(), filed, note))
            };
            let carried = carry();
            copies::looked_at(&mut notes, &recorder.name, &at);
            match carried {
                Some((rel, filed, note)) => {
                    copies::moved(&mut notes, &rel, &filed);
                    notes.extend(note);
                }
                None => notes.push(Note::unchecked(&recorder.name, &at)),
            }
        }
    }
    for note in notes {
        note.say(&shown);
    }
    Ok(())
}

/// Every session in the store but `except`: its directory and its header's
/// session id.
pub fn other_sessions(local: &LocalBackend, except: &[&str]) -> Vec<(PathBuf, String)> {
    let base = local.base_dir();
    local
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !except.contains(&s.id.as_str()))
        .filter_map(|s| Some((base.join(&s.id), s.session_id?)))
        .collect()
}

/// [`other_sessions`], as sessions that may hold records aimed at the
/// source.
fn recorders(local: &LocalBackend, except: &[&str]) -> Vec<Recorder> {
    other_sessions(local, except)
        .into_iter()
        .map(|(dir, id)| Recorder {
            name: dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            dir,
            id,
            own: None,
            missed: Vec::new(),
        })
        .collect()
}

/// Set the successor's header from the pending schema version to the
/// current one: from here on every command reads it.
fn release(log: &Path) -> Result<(), ReplaceError> {
    let failed = |e: String| io_failed("releasing", true, "the successor can't be released", e);
    crate::engine::persistence::with_log_replace_lock(
        log,
        crate::engine::persistence::LOG_REPLACE_LOCK_WAIT,
        || {
            let bytes = std::fs::read(log)?;
            let newline = bytes
                .iter()
                .position(|b| *b == b'\n')
                .ok_or_else(|| anyhow::anyhow!("the successor's log has no header line"))?;
            let mut header: Value = serde_json::from_slice(&bytes[..newline])?;
            if header["schema_version"].as_u64() != Some(PENDING_SCHEMA_VERSION as u64) {
                return Ok(());
            }
            header["schema_version"] = json!(CURRENT_SCHEMA_VERSION);
            let mut out = serde_json::to_vec(&header)?;
            out.extend_from_slice(&bytes[newline..]);
            crate::engine::atomic_fs::write_file_synced(log, &out)?;
            Ok(())
        },
    )
    .map_err(|e| failed(format!("{e:#}")))
}

/// What [`build`] made.
pub(super) struct Built {
    pub(super) fence: SupersedeFence,
    pub(super) template: String,
    /// The successor's log as written, pending.
    pub(super) log_bytes: Vec<u8>,
    /// What to say of the records it filed, once they are at the
    /// successor's place.
    pub(super) notes: Notes,
}

/// Where [`build`] reads the source from and what it records about the
/// successor's place: the local store's own for a local replace, a scratch
/// copy pulled from the bucket for a cloud one.
pub(super) struct BuildFrom {
    /// The directory holding the source's log and `ctx/`.
    pub(super) source_dir: PathBuf,
    /// Every other session, for the copies of entries aimed at the source.
    pub(super) others: Vec<Recorder>,
    /// The compiled template, already checked against the header's
    /// `template_hash`; `None` reads it from the path the log names.
    pub(super) template: Option<(PathBuf, Vec<u8>)>,
    /// The source's context manifest.
    pub(super) manifest: crate::session::context::Manifest,
    /// The store the source lives in, which its absorbed entry records.
    pub(super) source_store: Option<SessionStoreIdentity>,
    /// The store the successor records as its origin.
    pub(super) store: Option<SessionStoreIdentity>,
    /// Where the successor lives.
    pub(super) place: SessionPlace,
    /// The name's first place, when the source's header names none.
    pub(super) root: Value,
    /// Whether the `during-copy` fault point fires inside the build. A
    /// cloud replace fires it during its upload instead.
    pub(super) copy_fault: bool,
    /// The missing children the caller said have stopped, for the
    /// successor's record of the replace.
    pub(super) children_gone: Vec<String>,
}

/// The [`BuildFrom`] of a local replace of `name` into `target`.
fn local_from(local: &LocalBackend, name: &str, target: &str) -> BuildFrom {
    BuildFrom {
        source_dir: local.base_dir().join(name),
        others: recorders(local, &[name]),
        template: None,
        manifest: local.read_manifest(name).unwrap_or_default(),
        source_store: local.store_identity(),
        store: local.store_identity(),
        place: place(target),
        root: place_json(name),
        copy_fault: true,
        children_gone: Vec::new(),
    }
}

/// Build the successor in `staging/<target>/` and check it against the
/// package index.
pub(super) fn build(
    req: &ReplaceRequest,
    cut: &Cut,
    attempt: &Attempt,
    staging: &Path,
    ctx: &Context<'_>,
    from: &BuildFrom,
) -> Result<Built, ReplaceError> {
    let name = attempt.source.as_str();
    let target = attempt.target.as_str();
    let source_dir = from.source_dir.as_path();
    let succ = staging.join(target);

    // The source's own ids: the header's, then every absorbed one.
    let absorbed: Vec<AbsorbedSession> = cut
        .header
        .get("absorbed")
        .and_then(|a| serde_json::from_value(a.clone()).ok())
        .unwrap_or_default();
    let mut own_ids = vec![cut.session_id().to_string()];
    own_ids.extend(absorbed.iter().map(|a| a.session_id.clone()));

    let (template_path, template_bytes) = match &from.template {
        Some(t) => t.clone(),
        None => package::checked_template(cut)?,
    };
    let contents = package::gather(source_dir, cut, &own_ids, &from.others)?;

    let index = package::index(name, cut, &contents, req.restart);
    let index_bytes = serde_json::to_vec_pretty(&index).unwrap();
    let digest = format!(
        "sha256:{}",
        crate::session::sync_stamp::sha256_hex(&index_bytes)
    );
    let unusable = |e: crate::session::object_names::UnusableObjectName| {
        ReplaceError::new(ReplaceErrorCode::Unreadable, e.to_string()).stage("copying")
    };
    let to = contents
        .parts
        .iter()
        .map(|part| crate::session::object_names::object_path(name, &succ, &part.rel))
        .collect::<Result<Vec<_>, _>>()
        .map_err(unusable)?;
    write(&staging.join(PACKAGE_FILE), &index_bytes, "copying")?;

    // The parts, each through a temp file, fsync and rename.
    let half = contents.parts.len() / 2;
    for (i, (part, path)) in contents.parts.iter().zip(&to).enumerate() {
        if i == half && from.copy_fault {
            fault("during-copy");
        }
        let bytes = std::fs::read(&part.from).map_err(|e| {
            ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!("{} can't be read: {e}", part.rel),
            )
            .stage("copying")
        })?;
        write(path, &bytes, "copying")?;
    }
    if contents.parts.is_empty() && from.copy_fault {
        fault("during-copy");
    }
    write_manifest(&from.manifest, &succ, &contents)?;

    // The absorbed entry, the header and the log.
    let at = now();
    let root = cut
        .header
        .get("root")
        .filter(|r| r.is_object())
        .cloned()
        .unwrap_or_else(|| from.root.clone());
    let held_by = contents.keys.keys().find_map(|k| {
        k.strip_prefix(&crate::session::links::link_key(
            crate::session::links::LinkKind::HeldBy,
            "",
        ))
        .map(str::to_string)
    });
    let entry = AbsorbedSession {
        name: name.to_string(),
        session_id: cut.session_id().to_string(),
        kind: crate::engine::types::ABSORBED_KIND_REPLACED.to_string(),
        store: from.source_store.clone(),
        from: cut.typed.created_at.clone(),
        until: at.clone(),
        through_seq: cut.through_seq,
        held_by,
        replaced_by: Some(ctx.actor.clone()),
        package: Some(digest.clone()),
    };
    let mut absorbed_out = absorbed.clone();
    if let Some((from_session, from_id)) = &contents.imported_from {
        if !absorbed_out.iter().any(|a| &a.session_id == from_id) {
            absorbed_out.push(AbsorbedSession {
                name: from_session.clone(),
                session_id: from_id.clone(),
                kind: "imported".to_string(),
                store: None,
                from: String::new(),
                until: cut.typed.created_at.clone(),
                through_seq: 0,
                held_by: None,
                replaced_by: None,
                package: None,
            });
        }
    }
    absorbed_out.push(entry.clone());

    let mut header = cut.header.clone();
    header["schema_version"] = json!(PENDING_SCHEMA_VERSION);
    header["workflow"] = json!(target);
    // The successor's own stretch starts at the cut, so the next replace's
    // absorbed entry runs from here.
    header["created_at"] = json!(at);
    header["session_id"] = json!(attempt.sid);
    header["absorbed"] = serde_json::to_value(&absorbed_out).unwrap();
    header["root"] = root.clone();
    match target.rsplit_once('.') {
        Some((parent, _)) => header["parent_workflow"] = json!(parent),
        None => {
            if let Some(h) = header.as_object_mut() {
                h.remove("parent_workflow");
            }
        }
    }
    let exec_dir = std::fs::canonicalize(&req.execution_dir).unwrap_or(req.execution_dir.clone());
    header["execution_dir"] = json!(exec_dir);
    if let Some(store) = &from.store {
        header["origin"] = json!({"anchor": exec_dir, "store": store});
    }
    let (env, _) = crate::engine::command_env::record_from_process(false);
    header["command_environment"] = serde_json::to_value(&env).unwrap_or(Value::Null);

    let mut absorbed_event = SessionAbsorbedEvent {
        entry,
        from_workspace: Some(String::new()),
        from_execution_dir: cut.typed.execution_dir.clone(),
        command_environment: cut
            .header
            .get("command_environment")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        restart: req.restart,
        archived_log: None,
        archived_log_sha256: None,
        children_gone: from.children_gone.clone(),
    };

    let (log_bytes, template) = if req.restart {
        restart_log(
            req,
            cut,
            &contents,
            &succ,
            &template_path,
            &template_bytes,
            &mut header,
            &mut absorbed_event,
        )?
    } else {
        let mut bytes = serde_json::to_vec(&header).unwrap();
        bytes.push(b'\n');
        bytes.extend_from_slice(&cut.event_bytes);
        bytes.extend_from_slice(&event_line(
            cut.through_seq + 1,
            &at,
            "session_absorbed",
            serde_json::to_value(&absorbed_event).unwrap(),
        ));
        (bytes, "unchanged".to_string())
    };
    write(&log_of(&succ, target), &log_bytes, "copying")?;

    // ---- the check ----
    progress("verifying");
    verify(&succ, target, &contents, &log_bytes)?;

    let fence = SupersedeFence {
        by: target.to_string(),
        by_session_id: attempt.sid.clone(),
        actor: ctx.actor.clone(),
        at,
        replaced: true,
        place: Some(from.place.clone()),
        root: serde_json::from_value(root).ok(),
        attempt: Some(attempt.sid.clone()),
        package: Some(digest),
    };
    Ok(Built {
        fence,
        template,
        log_bytes,
        notes: contents.notes,
    })
}

fn event_line(seq: u64, at: &str, kind: &str, payload: Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({
        "seq": seq,
        "timestamp": at,
        "type": kind,
        "payload": payload,
    }))
    .unwrap();
    line.push(b'\n');
    line
}

/// The successor's manifest: the source's entry for each carried key, or
/// one built from the key's last add when the source's manifest lacks it.
fn write_manifest(
    source: &crate::session::context::Manifest,
    succ: &Path,
    contents: &Contents,
) -> Result<(), ReplaceError> {
    let mut manifest = crate::session::context::Manifest::default();
    for (key, last) in &contents.keys {
        let meta = source
            .keys
            .get(key)
            .filter(|m| m.hash == last.hash && m.size == last.size)
            .cloned()
            .unwrap_or(crate::session::context::KeyMeta {
                created_at: last.at.clone(),
                size: last.size,
                hash: last.hash.clone(),
                writer: last.writer.clone(),
            });
        manifest.keys.insert(key.clone(), meta);
    }
    let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    write(&succ.join("ctx/manifest.json"), &bytes, "copying")
}

/// A `--restart` log: a fresh header and initial events at the template's
/// first state (or `--template`'s), the replace event naming the archived
/// log, and an add for each carried key so the successor's own fold lists
/// them. The source's log and compiled template are kept whole under
/// `archive/<old id>/`.
#[allow(clippy::too_many_arguments)]
fn restart_log(
    req: &ReplaceRequest,
    cut: &Cut,
    contents: &Contents,
    succ: &Path,
    old_template_path: &Path,
    old_template_bytes: &[u8],
    header: &mut Value,
    absorbed_event: &mut SessionAbsorbedEvent,
) -> Result<(Vec<u8>, String), ReplaceError> {
    let old_id = cut.session_id();
    let archive = format!("archive/{old_id}");
    let archived_log = format!("{archive}/{}", state_file_name(&cut.typed.workflow));
    let archived_template = format!("{archive}/template.json");
    let at = |rel: &str| {
        crate::session::object_names::object_path(&cut.typed.workflow, succ, rel).map_err(|e| {
            ReplaceError::new(ReplaceErrorCode::Unreadable, e.to_string()).stage("copying")
        })
    };
    let (log_path, template_at) = (at(&archived_log)?, at(&archived_template)?);
    write(&log_path, &cut.log_bytes, "copying")?;
    write(&template_at, old_template_bytes, "copying")?;
    absorbed_event.archived_log = Some(archived_log);
    absorbed_event.archived_log_sha256 =
        Some(crate::session::sync_stamp::sha256_hex(&cut.log_bytes));

    let (template_path, template_bytes, template) = match &req.template {
        Some(path) => {
            let (cache_path, hash) = crate::cache::compile_cached(path, false).map_err(|e| {
                ReplaceError::new(
                    ReplaceErrorCode::Unreadable,
                    format!("the template {} doesn't compile: {e:#}", path.display()),
                )
                .stage("copying")
            })?;
            let bytes = std::fs::read(&cache_path).map_err(|e| {
                io_failed("copying", false, "the compiled template can't be read", e)
            })?;
            header["template_hash"] = json!(hash);
            let canon = std::fs::canonicalize(path).unwrap_or(path.clone());
            if let Some(dir) = canon.parent() {
                header["template_source_dir"] = json!(dir);
            }
            if let Some(file) = canon.file_name() {
                header["template_source_file"] = json!(file.to_string_lossy());
            }
            (cache_path.clone(), bytes, cache_path.display().to_string())
        }
        None => (
            old_template_path.to_path_buf(),
            old_template_bytes.to_vec(),
            "unchanged".to_string(),
        ),
    };
    let compiled: Value = serde_json::from_slice(&template_bytes).map_err(|e| {
        ReplaceError::new(
            ReplaceErrorCode::Unreadable,
            format!(
                "the compiled template {} isn't JSON: {e}",
                template_path.display()
            ),
        )
        .stage("copying")
    })?;
    if let Some(n) = compiled["name"].as_str() {
        header["template_name"] = json!(n);
    }
    let initial = compiled["initial_state"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let variables = cut
        .events
        .iter()
        .find_map(|e| match &e.payload {
            crate::engine::types::EventPayload::WorkflowInitialized { variables, .. } => {
                Some(variables.clone())
            }
            _ => None,
        })
        .unwrap_or_default();

    let at = now();
    header["created_at"] = json!(at);
    let mut bytes = serde_json::to_vec(&*header).unwrap();
    bytes.push(b'\n');
    let mut seq = 1;
    bytes.extend_from_slice(&event_line(
        seq,
        &at,
        "workflow_initialized",
        json!({"template_path": template_path, "variables": variables}),
    ));
    seq += 1;
    bytes.extend_from_slice(&event_line(
        seq,
        &at,
        "transitioned",
        json!({"from": null, "to": initial, "condition_type": "auto"}),
    ));
    seq += 1;
    bytes.extend_from_slice(&event_line(
        seq,
        &at,
        "session_absorbed",
        serde_json::to_value(&*absorbed_event).unwrap(),
    ));
    for (key, last) in &contents.keys {
        seq += 1;
        let mut payload = json!({"key": key, "hash": last.hash, "size": last.size});
        if let Some(w) = &last.writer {
            payload["writer"] = json!(w);
        }
        bytes.extend_from_slice(&event_line(seq, &at, "context_added", payload));
    }
    Ok((bytes, template))
}

/// Check the placed successor against the package: every part hashes to
/// the index, nothing else is there but the manifest, the log and (under
/// `--restart`) the archive, and the log is what was written.
fn verify(
    succ: &Path,
    target: &str,
    contents: &Contents,
    log_bytes: &[u8],
) -> Result<(), ReplaceError> {
    let mismatch = |what: String| {
        ReplaceError::new(
            ReplaceErrorCode::Unreadable,
            format!("the copy doesn't match the package: {what}; nothing was sealed"),
        )
        .stage("verifying")
    };
    for part in &contents.parts {
        let bytes = std::fs::read(succ.join(&part.rel))
            .map_err(|e| mismatch(format!("{} can't be read back ({e})", part.rel)))?;
        if crate::session::sync_stamp::sha256_hex(&bytes) != part.sha256 {
            return Err(mismatch(format!("{} reads back different", part.rel)));
        }
    }
    let expected: std::collections::BTreeSet<String> = contents
        .parts
        .iter()
        .map(|p| p.rel.clone())
        .chain(["ctx/manifest.json".to_string(), state_file_name(target)])
        .collect();
    let mut found = Vec::new();
    list_rel(succ, succ, &mut found);
    for rel in found {
        if !expected.contains(&rel) && !rel.starts_with("archive/") {
            return Err(mismatch(format!("{rel} is there but not in the package")));
        }
    }
    let back = std::fs::read(log_of(succ, target))
        .map_err(|e| mismatch(format!("the log can't be read back ({e})")))?;
    if back != log_bytes {
        return Err(mismatch("the log reads back different".to_string()));
    }
    Ok(())
}

pub(super) fn list_rel(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            list_rel(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}
