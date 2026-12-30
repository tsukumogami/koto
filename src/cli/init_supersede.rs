//! `koto init SUCC --template T --continues PRED --supersede [--carry
//! PREFIX]... [--expect-state STATE]`: open SUCC as the session that takes
//! PRED's work over, and fence PRED so nothing drives it again.
//!
//! The command runs these steps in order, and the successor's session id is
//! minted before anything is written:
//!
//! 1. **Check.** PRED's log is read. A fence already naming SUCC (same name
//!    and session id, or SUCC's name when SUCC doesn't exist yet: a crash
//!    between the fence and the create) makes this a re-run, which writes
//!    the start-copy's owed record (unless SUCC already holds the
//!    completion marker) and then the supersede marker, each only if it is
//!    missing, and goes on to step 3. A fence
//!    naming another session, a state other than `--expect-state`, SUCC
//!    being PRED (`self`) or a supersede loop (`cycle`) refuse, exit 2,
//!    with nothing written.
//! 2. **Fence.** PRED's `ctx/manifest.lock` is taken, the highest decision
//!    id PRED holds is read under it, and a `session_superseded` event
//!    naming SUCC is appended to PRED's own log under its append lock, both
//!    locks held through the append. Each wait is bounded by
//!    [`FENCE_LOCK_WAIT`]: a lock still held then exits 3
//!    `fence_unavailable`, nothing written. The log is checked again under
//!    the lock, so of two successors the first append wins. Then the
//!    start-copy's owed record, `koto/start-copy-owed`
//!    ([`crate::decisions::children::start_copy::OwedRecord`]), is written
//!    create-only in PRED naming SUCC by name and id, and after it the
//!    supersede marker, `koto/superseded-by` ([`crate::decisions::marker`]),
//!    naming SUCC the same way with the fence's actor and time and that
//!    decision id. The order rule: the owed record lands no later than the
//!    marker, so nothing that sees PRED superseded can miss that its copies
//!    are owed, and `koto session needed` keeps PRED from then until SUCC's
//!    completion marker lands. A record or marker that can't be written
//!    exits 3 `persistence_error` before SUCC is created, and a re-run
//!    writes it.
//! 3. **Create.** SUCC is created with the minted id and its continues
//!    relation, unless an earlier run of this command already created it.
//!    Then the start-copy is queued: the owed signal
//!    `koto/children-start-owed/<PRED session id>` in SUCC, then the owed
//!    mark `<koto root>/fleet/owed-start-copy/SUCC`, which SUCC's tick and
//!    `koto session ensure` finish the copy of step 6 from.
//! 4. **Carry.** Every key under each `--carry` prefix is copied from PRED
//!    into SUCC, skipping keys SUCC already holds with the same value, and
//!    then `koto/superseded-carry-complete` is written in SUCC. A re-run
//!    that finds the marker carries nothing.
//! 5. **Ring.** PRED's wake file is rung once, best-effort, so a waiter on
//!    PRED looks again and finds the fence.
//! 6. **Start-copy.** Every accepted entry of PRED's reserved decision-copy
//!    area is put in SUCC, nested under PRED's name, then
//!    `koto/children-start-complete/<PRED session id>` is written in SUCC
//!    and the owed mark removed ([`crate::decisions::children::start_copy`]).
//!    A re-run puts only what is missing; one that finds the completion
//!    marker already there reports `"already_complete": true`. A line whose
//!    area would pass 100,000 entries refuses `start_copy_over_cap`, exit 3,
//!    with the mark left. A copy that didn't finish while the owed mark
//!    couldn't be written on this host (whether or not the signal was)
//!    refuses `start_copy_unrecorded`, exit 1: the mark is what SUCC's tick
//!    and `koto session ensure` act on, so nothing else would finish it,
//!    and running the same command again does. Any other failure is a
//!    warning, the
//!    output's `start_copy` is `"owed"`, and SUCC's next tick or `koto
//!    session ensure` finishes it.
//!
//! Nothing is created before the fence, so every refusal writes nothing.
//!
//! Under the cloud backend the predecessor usually lives under another
//! workspace's prefix, and steps 1 and 2 work on the bucket's copy there,
//! not on this host's: its state is pulled with its ETag (from the
//! prefix its local copy records), checked,
//! its decision areas are listed for the marker's decision id, and it is
//! pushed back with the fence appended, conditional on that ETag. A failed
//! listing, a refused or failed conditional push, or a bucket that can't
//! write conditionally, exits 3 `fence_unavailable` with nothing written;
//! there is no unconditional fallback. The owed record and then the marker
//! are PUT beside PRED's state object with `If-None-Match: *`, and copied
//! into this host's copy of PRED when it has one. Of two successors the first push wins; the
//! other's push is refused, it reads the fence, and it refuses as it would
//! at step 1. Step 4 reads the predecessor's manifest from the same prefix,
//! skips the keys this host's copy of the successor already holds with the
//! manifest's hash, reads the rest eight at a time, each checked against
//! that hash, and writes them into the successor, under this directory's
//! prefix, as one push with the marker last. A carry that stops pushes what
//! it wrote, without the marker, so a re-run reads only what is left, and
//! refuses `carry_incomplete` with the failure's class and the counts: exit
//! 1 when running it again can finish the carry, else 3.
//!
//! Names read from a log or the bucket (a fence's successor and session id,
//! a home prefix, a carried key) are validated before anything is built
//! from them.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use anyhow::Result;

use crate::decisions::children::start_copy::{self, StartCopyError};
use crate::decisions::marker::{self, SupersedeMarker};
use crate::decisions::route::{Place, StoreReads};
use crate::decisions::store;
use crate::engine::persistence::{
    append_supersede_fence, derive_state_from_log, read_fence, superseded_by, FenceOutcome,
    SupersedeFence, FENCE_LOCK_WAIT,
};
use crate::engine::types::{generate_session_id, now_iso8601, Event, EventPayload, SupersedeActor};
use crate::session::cloud::{
    check_fence_names, BucketReadFailed, CarryEntry, CarrySourceError, CloudBackend, CloudFence,
    PulledState, FLUSH_PARALLELISM,
};
use crate::session::context::{is_host_local_key, ContextStore};
use crate::session::context_log::{added_event, WRITER_KOTO};
use crate::session::links::{self, is_reserved_key, supersede_fence, MAX_SUPERSEDE_HOPS};
use crate::session::remote_feed::FailureClass;
use crate::session::{state_file_name, Backend, SessionBackend};

pub use crate::session::CARRY_COMPLETE_KEY;

/// A cloud carry that stopped after the fence and the create, before its
/// marker reached the bucket: how far it got and what stopped it. It renders
/// as fixed wording and has no [`std::error::Error::source`], so neither
/// `{e}` nor `{e:#}` prints the cause, which may hold the bucket's own text.
/// [`run`] refuses it as `carry_incomplete`, classed by [`CarryFailure`].
#[derive(Debug)]
pub(crate) struct CarryIncomplete {
    /// How many keys the predecessor's manifest names for the carry; `None`
    /// when the manifest itself couldn't be read or trusted.
    pub keys: Option<usize>,
    /// How many of those this host's copy of the successor holds with the
    /// predecessor's value: the ones it already held, plus `carried`.
    pub held: usize,
    /// How many this run wrote.
    pub carried: usize,
    /// The key whose read or write stopped the carry: a plan entry's key,
    /// so it has passed `validate_context_key`, or [`CARRY_COMPLETE_KEY`]
    /// when the marker's write stopped it; `None` when the manifest read or
    /// the push stopped it. It is the only name from the bucket the refusal
    /// shows.
    pub key: Option<String>,
    /// What stopped it: the cloud backend's `BucketReadFailed` or
    /// `CarrySourceError`, or an error marked [`CarryWriteFailed`] or
    /// [`CarryPushFailed`]. It is never rendered.
    pub cause: anyhow::Error,
}

/// The `failure` class of a [`CarryIncomplete`], from its cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CarryFailure {
    /// A bucket read failed with no usable answer: a refused connection, a
    /// host that didn't resolve, a 5xx other than 503.
    Unreachable,
    /// A bucket read timed out, or ran the full request timeout.
    Timeout,
    /// A bucket read was answered 429 or 503 through every retry.
    Throttled,
    /// A bucket read was answered 401 or 403.
    Denied,
    /// What the bucket holds for the predecessor doesn't check out.
    InvalidSource,
    /// A write into the successor's local store failed.
    WriteFailed,
    /// Every key and the marker were written, and the push failed.
    PushFailed,
}

impl CarryFailure {
    /// The class of `cause`. The markers [`carry_from_bucket`] attaches are
    /// looked for first. A cause that is none of the known ones can only be
    /// the predecessor's prefix or id failing its check before a key is
    /// built, so it is `invalid_source`, which a retry can't fix.
    fn of(cause: &anyhow::Error) -> Self {
        if cause.downcast_ref::<CarryPushFailed>().is_some() {
            return Self::PushFailed;
        }
        if cause.downcast_ref::<CarryWriteFailed>().is_some() {
            return Self::WriteFailed;
        }
        match cause.downcast_ref::<BucketReadFailed>().map(|r| r.class()) {
            Some(FailureClass::Unreachable) => Self::Unreachable,
            Some(FailureClass::Timeout) => Self::Timeout,
            Some(FailureClass::Throttled) => Self::Throttled,
            Some(FailureClass::Denied) => Self::Denied,
            None => Self::InvalidSource,
        }
    }

    /// The class as the refusal's `failure` names it.
    fn name(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::Throttled => "throttled",
            Self::Denied => "denied",
            Self::InvalidSource => "invalid_source",
            Self::WriteFailed => "write_failed",
            Self::PushFailed => "push_failed",
        }
    }

    /// Whether running the command again after a backoff can finish it.
    fn retryable(self) -> bool {
        matches!(
            self,
            Self::Unreachable | Self::Timeout | Self::Throttled | Self::PushFailed
        )
    }
}

/// The exit of a refusal a retry after a backoff can clear, as koto's exit
/// classes define it.
const EXIT_RETRYABLE: i32 = 1;

/// Refuse `incomplete` as `carry_incomplete`, as [`carry_incomplete`]
/// words it.
fn refuse_carry_incomplete(pred: &str, name: &str, incomplete: &CarryIncomplete) -> ! {
    let (message, exit, extra) = carry_incomplete(pred, name, incomplete);
    // This refusal carries its own recovery: `retryable` says whether
    // running the same `init` again finishes the carry, and a rerun pushes
    // the batch a failed final push left open. A push object in its place
    // would drop the counts and the class the caller retries on.
    super::write_contract::abandon();
    refuse("carry_incomplete", message, exit, extra)
}

/// The `carry_incomplete` refusal of `incomplete`: its `error` text, its
/// exit (1 when its class is retryable, else 3) and the body's other
/// fields. The text is fixed wording, the two session names, the counts and
/// at most the validated key; the cause is used only to pick the class.
fn carry_incomplete(
    pred: &str,
    name: &str,
    incomplete: &CarryIncomplete,
) -> (String, i32, serde_json::Value) {
    let class = CarryFailure::of(&incomplete.cause);
    let read_of = match &incomplete.key {
        Some(key) => format!("a bucket read of '{key}'"),
        None => "the bucket read of the predecessor's context manifest".to_string(),
    };
    let what = match class {
        CarryFailure::Unreachable => format!("{read_of} failed"),
        CarryFailure::Timeout => format!("{read_of} timed out"),
        CarryFailure::Throttled => format!("{read_of} was throttled"),
        CarryFailure::Denied => format!("{read_of} was denied"),
        CarryFailure::InvalidSource => {
            let why = match incomplete.cause.downcast_ref::<CarrySourceError>() {
                Some(e) => e.to_string(),
                None => {
                    "the predecessor's workspace prefix or session id can't be trusted".to_string()
                }
            };
            match &incomplete.key {
                Some(key) => format!("{why}, for key '{key}'"),
                None => why,
            }
        }
        CarryFailure::WriteFailed => match &incomplete.key {
            Some(key) => format!("'{key}' couldn't be written into this host's copy of '{name}'"),
            None => format!("a key couldn't be written into this host's copy of '{name}'"),
        },
        CarryFailure::PushFailed => {
            "every key and the marker are written on this host, but the push to the bucket failed"
                .to_string()
        }
    };
    let counts = match incomplete.keys {
        Some(keys) => format!(
            "{} of {keys} keys carried, {} remain",
            incomplete.held,
            keys.saturating_sub(incomplete.held)
        ),
        None => "no key was carried".to_string(),
    };
    let next = match class {
        CarryFailure::Denied => format!(
            "Check that this host's bucket credentials can read '{pred}''s workspace prefix, then \
             run the same command again"
        ),
        CarryFailure::InvalidSource => format!(
            "Retrying at once reads the same data; run the same command again once nothing else \
             writes '{pred}'"
        ),
        CarryFailure::WriteFailed => {
            "Run the same command again once this host's koto store can be written".to_string()
        }
        _ => "Run the same command again to finish it".to_string(),
    };
    let mut extra = serde_json::json!({
        "superseded": pred,
        "name": name,
        "failure": class.name(),
        "retryable": class.retryable(),
    });
    if let (Some(obj), Some(keys)) = (extra.as_object_mut(), incomplete.keys) {
        obj.insert("keys".into(), keys.into());
        obj.insert("held".into(), incomplete.held.into());
        obj.insert(
            "remaining".into(),
            keys.saturating_sub(incomplete.held).into(),
        );
    }
    if let Some(obj) = extra.as_object_mut() {
        obj.insert("carried".into(), incomplete.carried.into());
    }
    let exit = if class.retryable() {
        EXIT_RETRYABLE
    } else {
        super::EXIT_INFRASTRUCTURE
    };
    (
        format!(
            "--supersede: '{pred}' is fenced and '{name}' exists, but the carry stopped: {what}; \
             {counts}. {next}"
        ),
        exit,
        extra,
    )
}

impl std::fmt::Display for CarryIncomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the carry stopped before it finished")
    }
}

impl std::error::Error for CarryIncomplete {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        None
    }
}

/// Marks a [`CarryIncomplete`] cause as a write into the successor's local
/// store that failed.
#[derive(Debug)]
pub(crate) struct CarryWriteFailed;

impl std::fmt::Display for CarryWriteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a carried key couldn't be written into the successor")
    }
}

/// Marks a [`CarryIncomplete`] cause as the push that failed after every
/// key and the marker were written.
#[derive(Debug)]
pub(crate) struct CarryPushFailed;

impl std::fmt::Display for CarryPushFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the successor's carried keys couldn't be pushed to the bucket")
    }
}

/// The arguments of one `koto init --supersede`.
pub(crate) struct SupersedeArgs<'a> {
    pub name: &'a str,
    pub template: &'a str,
    pub vars: &'a [String],
    pub intent: Option<&'a str>,
    pub dispatched_by: Option<&'a str>,
    pub pred: &'a str,
    pub execution_dir: Option<&'a Path>,
    pub legacy_environment: bool,
    pub carry: &'a [String],
    pub expect_state: Option<&'a str>,
}

/// Print a refusal, `{"error", "command": "init", "code", ...extra}`, and
/// exit with `exit`.
fn refuse(code: &str, message: String, exit: i32, extra: serde_json::Value) -> ! {
    let mut body = serde_json::json!({
        "error": message,
        "command": "init",
        "code": code,
    });
    if let (Some(obj), Some(more)) = (body.as_object_mut(), extra.as_object()) {
        obj.extend(more.clone());
    }
    super::exit_with_error_code(body, exit)
}

/// The refusal when another command created `name` after this one fenced
/// `pred` for it. The fence stands and the message names it, so the answer
/// says nothing more of what this command wrote.
pub(super) fn refuse_name_taken(name: &str, pred: &str) -> ! {
    crate::session::store_context::error_names_own_writes();
    refuse(
        "session_exists",
        format!(
            "--supersede: session '{name}' already exists: another command created it while \
             this one ran. '{pred}' was fenced before that, and its log names '{name}' as the \
             session that supersedes it"
        ),
        super::EXIT_CALLER_ERROR,
        serde_json::json!({"fenced": pred}),
    )
}

/// Refuse unless the session `name`, which only the look after the fence
/// found, is the successor `fence` names, by its session id. Another home can
/// have created that one from the same fence. Nothing has gone into the
/// session yet. An id that can't be read settles neither, so it's refused as
/// such.
fn check_found_late(backend: &Backend, name: &str, pred: &str, fence: &SupersedeFence) {
    let (code, message, exit) = match backend.read_header(name) {
        Ok(header) if header.session_id == fence.by_session_id => return,
        Ok(_) => (
            "session_exists",
            format!(
                "--supersede: session '{name}' already exists, and it isn't the one that \
                 supersedes '{pred}'. '{pred}' is fenced, and its log names '{name}' as the \
                 session that supersedes it, under another session id"
            ),
            super::EXIT_CALLER_ERROR,
        ),
        Err(e) => (
            "persistence_error",
            format!(
                "--supersede: '{pred}' is fenced for '{name}', and a session '{name}' exists, but \
                 its session id couldn't be read, so koto can't tell whether it is the one that \
                 supersedes '{pred}': {e:#}. Run the same command again"
            ),
            super::EXIT_INFRASTRUCTURE,
        ),
    };
    crate::session::store_context::error_names_own_writes();
    refuse(code, message, exit, serde_json::json!({"fenced": pred}))
}

/// The refusal for a predecessor another session already superseded.
fn refuse_superseded_by(backend: &Backend, pred: &str, fence: &SupersedeFence) -> ! {
    // The loser of a race to fence PRED meets the winner's fence here: a
    // replace's is reported as the replace it is.
    if fence.replaced {
        refuse_replaced_by(backend, pred, fence);
    }
    let newest = links::newest_member(backend, pred)
        .map(|s| s.newest)
        .unwrap_or_else(|| fence.by.clone());
    refuse(
        "superseded_by",
        format!(
            "session '{pred}' is already superseded: superseded_by={}; nothing was written. \
             Continue in '{newest}'",
            fence.by
        ),
        super::EXIT_CALLER_ERROR,
        serde_json::json!({
            "superseded_by": fence.by,
            "newest": newest,
            "actor": fence.actor,
        }),
    )
}

/// The refusal for a predecessor another run replaced (its fence is marked
/// `replaced`): code `session_replaced`, exit 2, nothing written.
fn refuse_replaced_by(backend: &Backend, pred: &str, fence: &SupersedeFence) -> ! {
    let newest = links::newest_member(backend, pred)
        .map(|s| s.newest)
        .unwrap_or_else(|| fence.by.clone());
    refuse(
        "session_replaced",
        format!(
            "--supersede: session '{pred}' was replaced by '{}'{}, which closed it, so it can't \
             be superseded; nothing was written. Continue in '{newest}'",
            fence.by,
            if fence.is_replace_seal() {
                format!(" (session {})", fence.by_session_id)
            } else {
                String::new()
            }
        ),
        super::EXIT_CALLER_ERROR,
        serde_json::json!({
            "replaced_by": fence.by,
            "replaced_by_session_id": (!fence.by_session_id.is_empty()).then_some(&fence.by_session_id),
            "newest": newest,
            "actor": fence.actor,
        }),
    )
}

/// Who is running this command, from the environment.
pub(crate) fn actor() -> SupersedeActor {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    SupersedeActor {
        claude_session: var("CLAUDE_CODE_SESSION_ID"),
        host: Some(crate::session::version::get_hostname()).filter(|h| h != "unknown"),
        user: var("USER").or_else(|| var("LOGNAME")),
    }
}

/// Whether making `succ` supersede `pred` would close a loop: `pred`
/// continues `succ` (directly or through its predecessors), or `succ`'s own
/// supersede chain leads to `pred`. Only an existing `succ` can be in
/// either.
fn closes_a_loop(backend: &Backend, succ: &str, pred: &str) -> bool {
    // Backward, through the continues relations PRED's chain records.
    let mut visited = HashSet::from([pred.to_string()]);
    let mut at = pred.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let Some(before) = links::continues_of(backend, &at)
            .ok()
            .and_then(|p| p.into_iter().next())
        else {
            break;
        };
        if before == succ {
            return true;
        }
        if !visited.insert(before.clone()) {
            break;
        }
        at = before;
    }
    // Forward, through the fences SUCC's chain holds.
    let mut visited = HashSet::from([succ.to_string()]);
    let mut at = succ.to_string();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        let Some(fence) = supersede_fence(backend, &at) else {
            break;
        };
        if fence.by == pred {
            return true;
        }
        if !visited.insert(fence.by.clone()) {
            break;
        }
        at = fence.by;
    }
    false
}

/// Run `koto init --supersede`. Prints one JSON object on success; every
/// refusal prints its error and exits. Returns whether the successor was
/// there already, so that this run didn't create it: another home may be
/// working on it, so the caller holds it as one it attached to
/// ([`super::session_anchor::hold_after_attach`]), and the answer names no
/// pointer.
pub(crate) fn run(backend: &Backend, args: &SupersedeArgs<'_>) -> Result<bool> {
    let SupersedeArgs { name, pred, .. } = *args;
    if let Err(msg) = crate::discover::validate_workflow_name(name) {
        refuse(
            "invalid_usage",
            msg,
            super::EXIT_CALLER_ERROR,
            serde_json::Value::Null,
        );
    }
    if name == pred {
        refuse(
            "self",
            format!("--supersede: session '{name}' can't supersede itself; nothing was written"),
            super::EXIT_CALLER_ERROR,
            serde_json::Value::Null,
        );
    }
    if let Some(prefix) = args.carry.iter().find(|p| is_reserved_key(p)) {
        refuse(
            "invalid_usage",
            format!(
                "--carry {prefix}: keys under '{}' are koto's own and are never carried",
                links::RESERVED_PREFIX
            ),
            super::EXIT_CALLER_ERROR,
            serde_json::Value::Null,
        );
    }
    // The predecessor's name, existence and kind, checked before anything
    // is written, as plain `--continues` checks them.
    let target = super::session::resolve_continues(backend, name, pred).unwrap_or_else(|e| {
        super::exit_with_error_code(
            serde_json::json!({"error": e.message, "command": "init"}),
            e.exit,
        )
    });

    // 1. Check: the bucket's copy under the cloud backend, else the log.
    let pred_log = backend.session_dir(pred).join(state_file_name(pred));
    let pulled = backend
        .as_cloud()
        .map(|cloud| pull_pred(cloud, pred, &target));
    let pred_events = match &pulled {
        Some(pulled) => pulled.events.clone(),
        None => {
            backend
                .read_events_local(pred)
                .unwrap_or_else(|e| {
                    refuse(
                        "persistence_error",
                        format!(
                            "--supersede: could not read '{pred}''s log: {e:#}; nothing was \
                             written"
                        ),
                        super::EXIT_INFRASTRUCTURE,
                        serde_json::Value::Null,
                    )
                })
                .1
        }
    };
    let succ_exists = backend.exists(name);
    // The successor's log carries none of the predecessor's events, so this
    // command is the one that names a piece the old log was missing.
    let unseen = |here: &[Event]| match &pulled {
        Some(pulled) => crate::session::lost_piece::unseen_beside(
            &pulled.events,
            &pred_log,
            pulled.session_id().as_deref(),
        ),
        None => crate::session::lost_piece::unseen_in_any(here),
    };
    let lost_before = unseen(&pred_events);
    let succ_session_id = || {
        backend
            .read_header(name)
            .ok()
            .map(|h| h.session_id)
            .unwrap_or_default()
    };
    // `Some(fence)` when an earlier run of this command already fenced
    // PRED for this successor: its session id is the one the successor
    // has, or is created with.
    let rerun = match superseded_by(&pred_events).map(|f| trusted(pred, f)) {
        // A fence a replace wrote is no earlier run of this command, even
        // when it names this successor: the run was closed, not continued.
        Some(fence) if fence.replaced => refuse_replaced_by(backend, pred, &fence),
        Some(fence) if fence.by == name => {
            if succ_exists && succ_session_id() != fence.by_session_id {
                // A session of the same name, but not the one the fence
                // names: another session, not this command's earlier run.
                refuse_superseded_by(backend, pred, &fence);
            }
            Some(fence)
        }
        Some(fence) => refuse_superseded_by(backend, pred, &fence),
        None => None,
    };

    let fenced_now = rerun.is_none();
    let (fence, marker) = match rerun {
        // A re-run writes the owed record and the marker an earlier run was
        // stopped before, in that order.
        Some(fence) => {
            owe_record_on_rerun(backend, pred, name, pulled.as_ref(), &fence);
            let marker = mark_on_rerun(backend, pred, name, pulled.as_ref(), &fence);
            (fence, marker)
        }
        None => {
            if let Some(expected) = args.expect_state {
                let actual = derive_state_from_log(&pred_events).unwrap_or_default();
                if actual != expected {
                    refuse(
                        "stale_state",
                        format!(
                            "--expect-state: session '{pred}' is in state '{actual}', not \
                             '{expected}'; nothing was written"
                        ),
                        super::EXIT_CALLER_ERROR,
                        serde_json::json!({"expected": expected, "actual": actual}),
                    );
                }
            }
            if succ_exists {
                if closes_a_loop(backend, name, pred) {
                    refuse(
                        "cycle",
                        format!(
                            "--supersede: '{name}' superseding '{pred}' would close a loop: \
                             '{pred}' already descends from '{name}'; nothing was written"
                        ),
                        super::EXIT_CALLER_ERROR,
                        serde_json::Value::Null,
                    );
                }
                refuse(
                    "session_exists",
                    format!(
                        "--supersede: session '{name}' already exists, and no earlier run of \
                         this command opened it; pick a new name. Nothing was written"
                    ),
                    super::EXIT_CALLER_ERROR,
                    serde_json::Value::Null,
                );
            }
            // 2. Fence, with the successor's id minted first.
            let fence = SupersedeFence {
                by: name.to_string(),
                by_session_id: generate_session_id(),
                actor: actor(),
                at: now_iso8601(),
                replaced: false,
                place: None,
                root: None,
                attempt: None,
                package: None,
            };
            let (fence, through) = match &pulled {
                Some(pulled) => fence_in_bucket(backend, pred, pulled, &fence),
                None => fence_locally(backend, pred, &pred_log, &fence),
            };
            // 2a. The start-copy's owed record, after the fence and before
            // the marker. The owed record lands no later than the marker:
            // `koto session needed` releases a superseded predecessor once
            // nothing records its copies as owed, so a marker seen before
            // the record (between here and the signal of step 3b) would
            // let it clear the predecessor while its copies are only here.
            // A stop between the fence and the record leaves the fence
            // alone, which `needed` reads as undecided and names this
            // command to run again.
            owe_record(backend, pred, name, pulled.as_ref(), &fence);
            // 2b. The marker, after the record and before the create.
            let marker = SupersedeMarker::new(&fence, through);
            let written = write_marker(backend, pred, name, pulled.as_ref(), &marker);
            (fence, written)
        }
    };
    let session_id = fence.by_session_id.clone();

    // 3. Create, unless an earlier run already did.
    let mut environment_report = None;
    // Asked again, and this answer decides the order of the holds below:
    // `succ_exists` can be a lookup that failed, or another home has made the
    // successor since.
    let was_there = backend.exists(name);
    if !was_there {
        let (_, report) = super::create_session(
            backend,
            name,
            args.template,
            args.vars,
            None,
            args.intent,
            args.execution_dir,
            args.legacy_environment,
            args.dispatched_by,
            Some(&target),
            Some(&session_id),
        )?;
        environment_report = report;
    } else {
        // The first look compared the session it found.
        if !succ_exists {
            check_found_late(backend, name, pred, &fence);
        }
        // A crash between the create and the relation leaves it owed; a
        // relation already held changes nothing.
        super::session::record_continues_at_init(backend, name, &target);
        if let Some(dispatcher) = args.dispatched_by {
            super::session::record_dispatched_by(backend, name, dispatcher);
        }
    }

    // 3b. The start-copy's owed mark, before the carry can stop the
    // command: from here on the copy is owed, and the successor's next tick
    // or `koto session ensure` finishes it if this run doesn't.
    let line = start_copy_line(backend, pred, name, &session_id, pulled.as_ref());
    // Whether the copy is queued for retry: this line's mark is on this
    // host. Tracked here, from what the writes answered, because step 6
    // must refuse when the copy didn't finish and it isn't queued. The
    // successor's tick and `koto session ensure` act on the mark alone, so
    // without it P's owed record (step 2a) would keep P under `needed`
    // while nothing ever finished the copy.
    let mut owed_queued = false;
    if let Ok(line) = &line {
        match start_copy::owe(backend, line) {
            Ok(()) => owed_queued = true,
            Err(e) => {
                eprintln!(
                    "koto: warning: init: the start-copy's owed signal for '{name}' couldn't be \
                     written: {e}"
                );
            }
        }
    }

    // 4. Carry.
    let from_bucket = pulled.as_ref().map(|p| BucketSource {
        prefix: &p.prefix,
        log_names_carried: logs_a_carried_key(&p.events, args.carry),
    });
    let carried = carry(backend, pred, name, args.carry, from_bucket).unwrap_or_else(|e| {
        if let Some(incomplete) = e.downcast_ref::<CarryIncomplete>() {
            refuse_carry_incomplete(pred, name, incomplete);
        }
        refuse(
            "persistence_error",
            format!(
                "--supersede: '{pred}' is fenced and '{name}' exists, but the carry failed: \
                 {e:#}. Run the same command again to finish it"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        )
    });

    // 5. Ring, once, when this run wrote the fence.
    if fenced_now {
        if let Some(root) = crate::koto_home::koto_home() {
            let _ = crate::engine::wake_signal::ring(&root, pred);
        }
    }

    // 6. Start-copy, after the ring so a refusal here never skips it. The
    // cap refuses, and so does a copy that didn't finish with nothing
    // recording it as owed. The successor exists and works, and any other
    // failure is finished by its next tick or `koto session ensure`, so it
    // is reported and the command succeeds.
    let line_read = line.is_ok();
    let start_copy = match line
        .map_err(StartCopyError::Failed)
        .and_then(|line| start_copy::run(backend, &line))
    {
        Ok(done) if done.already_complete => serde_json::json!({
            "entries": done.entries,
            "written": done.written,
            "already_complete": true,
        }),
        Ok(done) => serde_json::json!({"entries": done.entries, "written": done.written}),
        Err(StartCopyError::OverCap { entries, cap }) => refuse(
            "start_copy_over_cap",
            format!(
                "--supersede: '{pred}' is fenced and '{name}' exists, but the start-copy was \
                 refused: '{name}''s decision-copy area would hold {entries} entries across its \
                 line, more than the cap of {cap}. No completion marker was written, and the \
                 owed mark stays"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::json!({"cap": cap, "entries": entries}),
        ),
        Err(e) => {
            // `run` writes the signal and the mark first, so any failure
            // past that step leaves the mark on this host; only
            // `Unrecorded` (or a line that couldn't be built, so `run`
            // never ran) says it didn't get that far.
            let run_queued = line_read && !matches!(e, StartCopyError::Unrecorded(_));
            if !owed_queued && !run_queued {
                refuse_start_copy_unrecorded(pred, name, &e);
            }
            start_copy::warn_owed("init", name, &e);
            serde_json::json!("owed")
        }
    };

    let (_, events) = backend
        .read_events(name)
        .map_err(|e| anyhow::anyhow!("failed to read '{name}': {e}"))?;
    let mut out = serde_json::json!({
        "name": name,
        "state": derive_state_from_log(&events).unwrap_or_default(),
        "outcome": if fenced_now { "superseded" } else { "unchanged" },
        "superseded": pred,
        "carried": carried,
        "forward": name,
        "marker": marker.as_str(),
        "start_copy": start_copy,
    });
    super::add_environment_report(&mut out, environment_report.as_ref());
    // A line the fence itself cut off has been said by the cut, and is in
    // this host's log only now.
    crate::session::lost_piece::warn(pred, &lost_before, None);
    let lost = match backend.read_events_local(pred) {
        Ok((_, events)) => unseen(&events),
        Err(_) => lost_before,
    };
    if let Some(answer) = out.as_object_mut() {
        crate::session::lost_piece::attach(answer, &lost);
    }
    if !was_there {
        super::session_anchor::point_from_env(backend, name, &mut out, true);
    }
    println!("{}", serde_json::to_string(&out)?);
    Ok(was_there)
}

/// Step 2 on the local backend: take `pred`'s `ctx/manifest.lock`, read
/// the highest decision id it holds, and append the fence to its own log
/// under its append lock, both locks held through the append. Returns the
/// fence as the log records it and that id, or refuses.
///
/// The manifest lock comes first and the append lock inside it, the order a
/// decision writer takes them in too (it allocates under the manifest lock
/// in [`crate::decisions::store`] and appends a gate-passing event inside
/// it), so the two can't deadlock and a decision can't land between the
/// count and the fence. Each wait is bounded by [`FENCE_LOCK_WAIT`].
///
/// A predecessor whose decision areas can't be listed is refused rather
/// than fenced: the marker would have to record a `decisions_through` koto
/// can't vouch for, and a reader would take a later decision for one the
/// fence saw.
fn fence_locally(
    backend: &Backend,
    pred: &str,
    pred_log: &Path,
    fence: &SupersedeFence,
) -> (SupersedeFence, Option<String>) {
    let local = local_of(backend);
    let locked = local.with_manifest_lock_within(pred, FENCE_LOCK_WAIT, || {
        // The predecessor this command read must still be the one under
        // the lock: a replace in between leaves another session's log at
        // this path, and the fence would land in it.
        crate::session::id_check::check_id_log(pred, pred_log)?;
        let through = match marker::decisions_through(&store::list_local(&local.ctx_path(pred))) {
            Ok(through) => through,
            Err(problem) => return Ok(Err(problem)),
        };
        let outcome = append_supersede_fence(pred_log, fence, &fence.at, FENCE_LOCK_WAIT)?;
        Ok(Ok((outcome, through)))
    });
    let unavailable = |what: &str| -> ! {
        refuse(
            "fence_unavailable",
            format!(
                "--supersede: '{pred}''s {what} stayed locked by another writer for {} \
                 seconds; nothing was written. Run the command again",
                FENCE_LOCK_WAIT.as_secs()
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        )
    };
    let failed = |e: String| -> ! {
        refuse(
            "persistence_error",
            format!("--supersede: could not fence '{pred}': {e}; nothing was written"),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        )
    };
    match locked {
        Ok(None) => unavailable("context manifest"),
        Err(e) => failed(format!("{e:#}")),
        Ok(Some(Err(problem))) => failed(format!(
            "it holds decision files koto can't read ({problem}), so the fence can't record \
             which decisions came before it"
        )),
        Ok(Some(Ok((outcome, through)))) => match outcome {
            FenceOutcome::Fenced { .. } => (fence.clone(), through),
            // The log's own fence names the same successor and id; its
            // actor and time are the ones the marker records.
            FenceOutcome::AlreadyOurs => {
                let recorded = read_fence(pred_log)
                    .ok()
                    .flatten()
                    .filter(|f| f.by == fence.by && f.by_session_id == fence.by_session_id)
                    .unwrap_or_else(|| fence.clone());
                (recorded, through)
            }
            FenceOutcome::SupersededByOther(other) => refuse_superseded_by(backend, pred, &other),
            FenceOutcome::Unavailable => unavailable("log"),
        },
    }
}

/// Step 2 on the cloud backend: list the predecessor's decisions in the
/// bucket, then push the fence into the pulled copy, conditional on its
/// ETag. Returns the fence the bucket holds and the highest decision id
/// listed, or refuses: a rival's fence as `superseded_by`, and a failed
/// listing or anything that isn't a confirmed conditional push exits 3
/// `fence_unavailable`, nothing written.
///
/// No lock spans this host and the predecessor's, so the listing comes
/// before the push; a decision written between the two reads as written
/// after the fence, which errs toward the fence.
fn fence_in_bucket(
    backend: &Backend,
    pred: &str,
    pulled: &PulledState,
    fence: &SupersedeFence,
) -> (SupersedeFence, Option<String>) {
    // `pulled` is only ever set under the cloud backend.
    let Some(cloud) = backend.as_cloud() else {
        unreachable!("a pulled copy is the cloud backend's");
    };
    let unavailable = |reason: String| -> ! {
        refuse(
            "fence_unavailable",
            format!(
                "--supersede: '{pred}' couldn't be fenced in the bucket: {reason}; nothing was \
                 written. Run the command again"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        )
    };
    let through = cloud
        .decisions_through_at(&pulled.prefix, pred)
        .unwrap_or_else(|e| unavailable(format!("its decisions can't be listed: {e:#}")));
    match cloud.push_fence(pulled, fence) {
        CloudFence::Fenced => (fence.clone(), through),
        CloudFence::Taken(other)
            if other.by == fence.by && other.by_session_id == fence.by_session_id =>
        {
            (trusted(pred, *other), through)
        }
        CloudFence::Taken(other) => refuse_superseded_by(backend, pred, &trusted(pred, *other)),
        CloudFence::Unavailable(reason) => unavailable(reason),
    }
}

/// What a run found or did about the predecessor's supersede marker, as
/// the success output's `marker` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerOutcome {
    /// This run wrote it.
    Written,
    /// One was already there, and was left as it is.
    Present,
    /// One was already there that doesn't parse; it was left as it is,
    /// and every reader treats the predecessor as unreadable.
    Unreadable,
}

impl MarkerOutcome {
    fn as_str(self) -> &'static str {
        match self {
            MarkerOutcome::Written => "written",
            MarkerOutcome::Present => "present",
            MarkerOutcome::Unreadable => "unreadable",
        }
    }
}

/// The local backend under `backend`: itself, or the cloud backend's
/// local store.
fn local_of(backend: &Backend) -> &crate::session::local::LocalBackend {
    match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    }
}

/// The start-copy's line: `pred` where routing places it (the prefix it was
/// pulled from under the cloud backend) with the session id its log's
/// header carries, and the successor `name` with the id the fence minted.
/// `Err` when the predecessor's session id can't be read.
fn start_copy_line(
    backend: &Backend,
    pred: &str,
    name: &str,
    session_id: &str,
    pulled: Option<&PulledState>,
) -> Result<start_copy::Line, String> {
    let (place, sid) = match pulled {
        Some(pulled) => (Place::new(pulled.prefix.clone(), pred), pulled.session_id()),
        None => (
            Place::new("", pred),
            backend.read_header(pred).ok().map(|h| h.session_id),
        ),
    };
    let pred_sid = sid
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("'{pred}''s session id can't be read"))?;
    Ok(start_copy::Line {
        pred: place,
        pred_sid,
        succ: StoreReads::new(backend).local_place(name),
        succ_sid: session_id.to_string(),
    })
}

/// The refusal for a start-copy that didn't finish and couldn't be queued
/// for retry on this host: the owed mark, which the successor's tick and
/// `koto session ensure` act on, wasn't written, whether or not the owed
/// signal was. Left as a warning, nothing would finish the copy, and the
/// predecessor's owed record would keep it under `koto session needed`
/// indefinitely. A re-run finds the fence naming
/// the successor, skips the create and the finished carry, and writes the
/// mark and the copy again. Exit 1: the same command clears it once the
/// write that failed succeeds. The cause goes to stderr only, since it may
/// hold the bucket's own text.
fn refuse_start_copy_unrecorded(pred: &str, name: &str, e: &StartCopyError) -> ! {
    eprintln!("koto: init: the start-copy of '{name}' couldn't be queued for retry: {e}");
    refuse(
        "start_copy_unrecorded",
        format!(
            "--supersede: '{pred}' is fenced and '{name}' exists, but the start-copy didn't \
             finish and couldn't be queued for retry on this host, so nothing would finish it \
             later. Run the same command again to finish it"
        ),
        EXIT_RETRYABLE,
        serde_json::json!({"superseded": pred, "name": name, "retryable": true}),
    )
}

/// `pred` where its owed record and marker go: the prefix it was pulled
/// from under the cloud backend, else this host's store.
fn pred_place(pred: &str, pulled: Option<&PulledState>) -> Place {
    match pulled {
        Some(pulled) => Place::new(pulled.prefix.clone(), pred),
        None => Place::new("", pred),
    }
}

/// Step 2a: write the start-copy's owed record in `pred`, naming the
/// successor the fence names, where the marker goes: in the bucket beside
/// `pred`'s state object under the cloud backend, else in this host's store
/// ([`start_copy::write_record`]). The same record already there is left
/// as it is. A write that fails refuses `persistence_error`, exit 3,
/// before the marker: a re-run finds the fence and writes both.
fn owe_record(
    backend: &Backend,
    pred: &str,
    name: &str,
    pulled: Option<&PulledState>,
    fence: &SupersedeFence,
) {
    let record = start_copy::OwedRecord::new(&fence.by, &fence.by_session_id);
    if let Err(why) = start_copy::write_record(backend, &pred_place(pred, pulled), &record) {
        refuse(
            "persistence_error",
            format!(
                "--supersede: '{pred}' is fenced for '{name}', but the record that its start-copy \
                 is owed couldn't be written: {why}. Run the same command again to write it and \
                 finish"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        );
    }
}

/// Step 2a on a re-run: write the owed record an earlier run didn't, unless
/// the successor already holds the completion marker, so a copy that is
/// done gets no record to keep `pred` on. An earlier run may have stopped
/// between the fence and the record, or been made by a koto that wrote no
/// record, with the marker in place and the copy unfinished; without the
/// record `koto session needed` would judge `pred` by the successor's owed
/// signal alone, which a failed write may have left out. A completion
/// marker that can't be read writes the record anyway: it never keeps
/// `pred` once the marker is found.
///
/// A record already there is left unread: only a run of this command writes
/// one, after the fence, naming the successor that fence names, which is
/// this one. It is asked about with a `stat` or one listing of its key
/// ([`start_copy::has_record`]) rather than read, because a re-run is how a
/// stopped carry finishes, and it should read again only the keys that
/// carry still lacks, not `pred`'s context in the bucket. A check that
/// can't answer goes on to the create-only write, which settles it.
fn owe_record_on_rerun(
    backend: &Backend,
    pred: &str,
    name: &str,
    pulled: Option<&PulledState>,
    fence: &SupersedeFence,
) {
    if start_copy::has_record(backend, &pred_place(pred, pulled)) == Ok(true) {
        return;
    }
    if backend.exists(name) {
        if let Ok(line) = start_copy_line(backend, pred, name, &fence.by_session_id, pulled) {
            if start_copy::complete_in(backend, &line.succ, &line.pred_sid)
                == start_copy::Complete::Present
            {
                return;
            }
        }
    }
    owe_record(backend, pred, name, pulled, fence);
}

/// The refusal for a marker that couldn't be written once the fence is in
/// place. The successor isn't created: a re-run finds the fence, writes the
/// marker and goes on.
fn refuse_marker_failed(pred: &str, name: &str, why: String) -> ! {
    refuse(
        "persistence_error",
        format!(
            "--supersede: '{pred}' is fenced for '{name}', but its supersede marker couldn't be \
             written: {why}. '{name}' wasn't created; run the same command again to write the \
             marker and finish"
        ),
        super::EXIT_INFRASTRUCTURE,
        serde_json::Value::Null,
    )
}

/// Write `marker` in the predecessor, create-only: locally in its context
/// directory, or under the cloud backend in the bucket beside its state
/// object (`If-None-Match: *`), then best-effort in this host's copy. A
/// marker already there is left as it is. A write that fails refuses
/// `persistence_error`, exit 3, before the successor is created.
fn write_marker(
    backend: &Backend,
    pred: &str,
    name: &str,
    pulled: Option<&PulledState>,
    marker: &SupersedeMarker,
) -> MarkerOutcome {
    match (pulled, backend.as_cloud()) {
        (Some(pulled), Some(cloud)) => {
            let written = cloud
                .put_supersede_marker(&pulled.prefix, pred, &marker.to_bytes())
                .unwrap_or_else(|e| refuse_marker_failed(pred, name, format!("{e:#}")));
            if written {
                cloud.copy_supersede_marker_locally(&pulled.prefix, pred, marker);
                MarkerOutcome::Written
            } else {
                MarkerOutcome::Present
            }
        }
        _ => {
            let local = local_of(backend);
            let written =
                marker::write_local(&local.session_dir(pred), &local.ctx_path(pred), marker)
                    .unwrap_or_else(|e| refuse_marker_failed(pred, name, format!("{e:#}")));
            if written {
                MarkerOutcome::Written
            } else {
                existing_marker(&local.ctx_path(pred))
            }
        }
    }
}

/// How a marker found already in place at `ctx_dir` reads.
fn existing_marker(ctx_dir: &Path) -> MarkerOutcome {
    match marker::read(ctx_dir) {
        Ok(_) => MarkerOutcome::Present,
        Err(_) => MarkerOutcome::Unreadable,
    }
}

/// On a re-run (the fence already names this successor), write the marker
/// when an earlier run stopped between the fence and the marker, with
/// `decisions_through` read again: under the predecessor's manifest lock,
/// waited for at most [`FENCE_LOCK_WAIT`], or from the bucket's listing.
/// A marker already there is left as it is, a malformed one included: it is
/// never replaced, and every reader treats the predecessor as unreadable.
fn mark_on_rerun(
    backend: &Backend,
    pred: &str,
    name: &str,
    pulled: Option<&PulledState>,
    fence: &SupersedeFence,
) -> MarkerOutcome {
    match (pulled, backend.as_cloud()) {
        (Some(pulled), Some(cloud)) => {
            match cloud.supersede_marker_at(&pulled.prefix, pred) {
                Ok(Some(bytes)) => {
                    return match SupersedeMarker::parse(&bytes) {
                        Ok(_) => MarkerOutcome::Present,
                        Err(_) => MarkerOutcome::Unreadable,
                    }
                }
                Ok(None) => {}
                Err(e) => refuse_marker_failed(pred, name, format!("{e:#}")),
            }
            let through = cloud
                .decisions_through_at(&pulled.prefix, pred)
                .unwrap_or_else(|e| {
                    refuse_marker_failed(
                        pred,
                        name,
                        format!("its decisions can't be listed: {e:#}"),
                    )
                });
            write_marker(
                backend,
                pred,
                name,
                Some(pulled),
                &SupersedeMarker::new(fence, through),
            )
        }
        _ => {
            let local = local_of(backend);
            let ctx = local.ctx_path(pred);
            match marker::read(&ctx) {
                Ok(Some(_)) => return MarkerOutcome::Present,
                Err(_) => return MarkerOutcome::Unreadable,
                Ok(None) => {}
            }
            let locked = local.with_manifest_lock_within(pred, FENCE_LOCK_WAIT, || {
                let through = marker::decisions_through(&store::list_local(&ctx));
                Ok(through.map(|through| {
                    write_marker(
                        backend,
                        pred,
                        name,
                        None,
                        &SupersedeMarker::new(fence, through),
                    )
                }))
            });
            match locked {
                Ok(Some(Ok(outcome))) => outcome,
                Ok(Some(Err(problem))) => refuse_marker_failed(
                    pred,
                    name,
                    format!(
                        "it holds decision files koto can't read ({problem}), so the marker \
                         can't record which decisions came before the fence"
                    ),
                ),
                Ok(None) => refuse_marker_failed(
                    pred,
                    name,
                    format!(
                        "its context manifest stayed locked by another writer for {} seconds",
                        FENCE_LOCK_WAIT.as_secs()
                    ),
                ),
                Err(e) => refuse_marker_failed(pred, name, format!("{e:#}")),
            }
        }
    }
}

/// Where a cloud carry reads the predecessor.
#[derive(Clone, Copy)]
struct BucketSource<'a> {
    /// The workspace prefix of the predecessor's fenced copy.
    prefix: &'a str,
    /// Whether the predecessor's pulled log records a key the carry takes.
    log_names_carried: bool,
}

/// Whether `events` record a `context_added` for a key the carry would
/// take: one under a `--carry` prefix that is neither koto's own nor
/// host-local. A predecessor whose bucket holds no manifest is refused when
/// its log records one, since its manifest can't have been empty.
fn logs_a_carried_key(events: &[Event], prefixes: &[String]) -> bool {
    events.iter().any(|e| match &e.payload {
        EventPayload::ContextAdded { key, .. } => {
            !is_reserved_key(key)
                && !is_host_local_key(key)
                && prefixes.iter().any(|p| key.starts_with(p.as_str()))
        }
        _ => false,
    })
}

/// Copy every key under each of `prefixes` from `pred` into `succ`, then
/// write [`CARRY_COMPLETE_KEY`] in `succ`. Returns how many keys were
/// written. Skips everything when the marker is already there, reserved
/// keys always, and a key `succ` already holds with the same value. Reads
/// `pred` through the store directly, so the carry logs no read in it;
/// each write in `succ` is logged as a `context_added` by writer `koto`.
///
/// Under the cloud backend `pred` is read from the bucket under its fenced
/// copy's prefix, as [`carry_from_bucket`] describes.
fn carry(
    backend: &Backend,
    pred: &str,
    succ: &str,
    prefixes: &[String],
    from_bucket: Option<BucketSource<'_>>,
) -> Result<usize> {
    if let (Some(cloud), Some(source)) = (backend.as_cloud(), from_bucket) {
        return carry_from_bucket(backend, cloud, pred, succ, prefixes, source);
    }
    let store: &dyn ContextStore = backend;
    if store.ctx_exists(succ, CARRY_COMPLETE_KEY) {
        return Ok(0);
    }
    let mut keys = BTreeSet::new();
    for prefix in prefixes {
        keys.extend(
            store
                .list_keys(pred, Some(prefix))?
                .into_iter()
                .filter(|k| !is_reserved_key(k)),
        );
    }
    let source = keys
        .into_iter()
        .map(|key| store.get(pred, &key).map(|value| (key, value)))
        .collect::<Result<Vec<_>>>()?;
    let mut carried = 0;
    for (key, value) in &source {
        if store.ctx_exists(succ, key) && store.get(succ, key).ok().as_ref() == Some(value) {
            continue;
        }
        write_koto_key(backend, succ, key, value)?;
        carried += 1;
    }
    write_koto_key(
        backend,
        succ,
        CARRY_COMPLETE_KEY,
        &carry_marker(pred, prefixes, source.len())?,
    )?;
    Ok(carried)
}

/// [`carry`] under the cloud backend. A batch an interrupted carry left
/// open is pushed first, so a re-run starts from what the bucket holds, and
/// a marker already there carries nothing. Then `succ`'s writes are held
/// for one push while the predecessor's manifest is read
/// ([`CloudBackend::carry_plan`]); a key this host's copy of `succ` already
/// holds with the manifest's hash is counted as held with no GET, and the
/// rest are read [`FLUSH_PARALLELISM`] at a time and written, in key order,
/// as each chunk lands.
///
/// A read that fails stops the carry after the chunk's other values are
/// written; a write that fails stops it at once. Either way the writes so
/// far are pushed once, best-effort, without the marker, and the error is a
/// [`CarryIncomplete`]. On success
/// the marker is written last and everything goes up in one push; a push
/// that fails is a [`CarryIncomplete`] too, its cause marked
/// [`CarryPushFailed`], and a re-run pushes the open batch first.
fn carry_from_bucket(
    backend: &Backend,
    cloud: &CloudBackend,
    pred: &str,
    succ: &str,
    prefixes: &[String],
    source: BucketSource<'_>,
) -> Result<usize> {
    let store: &dyn ContextStore = backend;
    cloud.flush_interrupted_batch(succ)?;
    if store.ctx_exists(succ, CARRY_COMPLETE_KEY) {
        return Ok(0);
    }
    let guard = cloud.defer_writes_to(succ);
    let plan = match cloud.carry_plan(source.prefix, pred, prefixes, source.log_names_carried) {
        Ok(plan) => plan,
        Err(cause) => {
            drop(guard);
            return Err(CarryIncomplete {
                keys: None,
                held: 0,
                carried: 0,
                key: None,
                cause,
            }
            .into());
        }
    };
    let held = cloud.held_locally(succ, &plan);
    let wanted: Vec<CarryEntry> = plan
        .iter()
        .filter(|e| !held.contains(e.key()))
        .cloned()
        .collect();
    let skipped = plan.len() - wanted.len();

    let mut carried = 0;
    // The key that stopped the carry, when one did, and why.
    let mut stopped: Option<(Option<String>, anyhow::Error)> = None;
    'chunks: for chunk in wanted.chunks(FLUSH_PARALLELISM) {
        let mut failed = None;
        for (entry, fetched) in chunk
            .iter()
            .zip(cloud.fetch_carried(source.prefix, pred, chunk))
        {
            match fetched {
                Ok(value) => {
                    if let Err(e) = write_koto_key(backend, succ, entry.key(), &value) {
                        stopped =
                            Some((Some(entry.key().to_string()), e.context(CarryWriteFailed)));
                        break 'chunks;
                    }
                    carried += 1;
                }
                Err(e) => {
                    failed.get_or_insert((Some(entry.key().to_string()), e));
                }
            }
        }
        if failed.is_some() {
            stopped = failed;
            break;
        }
    }
    if stopped.is_none() {
        let marker = carry_marker(pred, prefixes, plan.len())?;
        if let Err(e) = write_koto_key(backend, succ, CARRY_COMPLETE_KEY, &marker) {
            stopped = Some((
                Some(CARRY_COMPLETE_KEY.to_string()),
                e.context(CarryWriteFailed),
            ));
        }
    }
    // End the deferral here, so the batch `flush_window` pushes holds only
    // the carry's writes. `flush_window` pushes whether or not the guard is
    // held; this is the order, not a dependency.
    drop(guard);
    let incomplete = |key, cause| CarryIncomplete {
        keys: Some(plan.len()),
        held: skipped + carried,
        carried,
        key,
        cause,
    };
    if let Some((key, cause)) = stopped {
        // The same failing network is likely to fail this push too, and a
        // batch it leaves open goes up with the next command on this host.
        // Its failure is dropped, so the class stays the one that stopped
        // the carry.
        let _ = cloud.flush_window(succ);
        return Err(incomplete(key, cause).into());
    }
    if let Err(e) = cloud.flush_window(succ) {
        return Err(incomplete(None, e.context(CarryPushFailed)).into());
    }
    Ok(carried)
}

/// The value of [`CARRY_COMPLETE_KEY`]: where the carry read from, under
/// which prefixes, and how many keys it covered.
fn carry_marker(pred: &str, prefixes: &[String], keys: usize) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&serde_json::json!({
        "from": pred,
        "prefixes": prefixes,
        "keys": keys,
        "at": now_iso8601(),
    }))?)
}

/// `fence`, read from `pred`'s log or its bucket copy, once its names check
/// out. One naming an invalid successor or session id is refused, exit 2
/// `invalid_fence`, with nothing written, before any path or key is built
/// from it.
fn trusted(pred: &str, fence: SupersedeFence) -> SupersedeFence {
    if let Err(e) = check_fence_names(&fence) {
        refuse(
            "invalid_fence",
            format!("--supersede: '{pred}''s log can't be trusted: {e:#}; nothing was written"),
            super::EXIT_CALLER_ERROR,
            serde_json::Value::Null,
        );
    }
    fence
}

/// Pull `pred`'s state from the bucket for the fence: from the prefix this
/// host's copy records as its home, else from the prefix it was looked up
/// under. A copy that can't be read exits 3, and a prefix holding none
/// exits 3 `fence_unavailable`; either way nothing is written.
fn pull_pred(
    cloud: &CloudBackend,
    pred: &str,
    target: &super::session::ContinuesTarget,
) -> PulledState {
    let prefix = cloud
        .home_prefix(pred)
        .map(|home| home.prefix)
        .ok()
        .or_else(|| target.prefix().map(str::to_string))
        .unwrap_or_else(|| cloud.workspace_prefix().to_string());
    match cloud.pull_for_fence(&prefix, pred) {
        Ok(Some(pulled)) => pulled,
        Ok(None) => refuse(
            "fence_unavailable",
            format!(
                "--supersede: the bucket holds no state of '{pred}' under its workspace prefix, \
                 so it can't be fenced there; nothing was written"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        ),
        Err(e) => refuse(
            "persistence_error",
            format!(
                "--supersede: could not pull '{pred}''s state from the bucket: {e:#}; nothing \
                 was written"
            ),
            super::EXIT_INFRASTRUCTURE,
            serde_json::Value::Null,
        ),
    }
}

/// Write `key` in `session` with writer `koto` and log it there.
pub(super) fn write_koto_key(
    backend: &Backend,
    session: &str,
    key: &str,
    value: &[u8],
) -> Result<()> {
    let store: &dyn ContextStore = backend;
    store.add_with_writer(session, key, value, WRITER_KOTO)?;
    backend.append_event(
        session,
        &added_event(key, value, WRITER_KOTO),
        &now_iso8601(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(key: &str) -> Event {
        let payload = added_event(key, b"v", WRITER_KOTO);
        Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    #[test]
    fn a_log_names_a_carried_key_only_under_a_carry_prefix_and_outside_koto_s_own() {
        let prefixes = vec!["record/".to_string(), "koto".to_string()];
        assert!(logs_a_carried_key(&[added("record/a")], &prefixes));
        assert!(!logs_a_carried_key(&[added("coord/x")], &prefixes));
        assert!(!logs_a_carried_key(
            &[added("koto/superseded-carry-complete")],
            &prefixes
        ));
        assert!(!logs_a_carried_key(&[], &prefixes));
    }

    #[test]
    fn an_incomplete_carry_never_renders_its_cause() {
        let e: anyhow::Error = CarryIncomplete {
            keys: Some(3),
            held: 1,
            carried: 1,
            key: None,
            cause: anyhow::anyhow!("endpoint http://secret.example request id 42")
                .context(CarryPushFailed),
        }
        .into();
        // anyhow's `{:?}` prints the message and the source chain.
        for shown in [format!("{e}"), format!("{e:#}"), format!("{e:?}")] {
            assert!(!shown.contains("secret"), "{shown}");
        }
        assert_eq!(format!("{e:#}"), "the carry stopped before it finished");
        let incomplete = e.downcast_ref::<CarryIncomplete>().unwrap();
        assert!(incomplete.cause.downcast_ref::<CarryPushFailed>().is_some());
    }

    const SECRET: &str = "endpoint http://secret.example request id 42";

    fn read_failed(status: u16) -> anyhow::Error {
        BucketReadFailed {
            key: "7e57000000000000/p/ctx/record/a".to_string(),
            source: s3::error::S3Error::HttpFailWithBody(status, SECRET.to_string()),
            took: std::time::Duration::ZERO,
        }
        .into()
    }

    fn stopped(keys: Option<usize>, key: Option<&str>, cause: anyhow::Error) -> CarryIncomplete {
        CarryIncomplete {
            keys,
            held: if keys.is_some() { 4 } else { 0 },
            carried: if keys.is_some() { 3 } else { 0 },
            key: key.map(str::to_string),
            cause,
        }
    }

    #[test]
    fn an_incomplete_carry_is_classed_by_its_cause() {
        let cases: Vec<(anyhow::Error, CarryFailure)> = vec![
            (read_failed(500), CarryFailure::Unreachable),
            (read_failed(503), CarryFailure::Throttled),
            (read_failed(429), CarryFailure::Throttled),
            (read_failed(403), CarryFailure::Denied),
            (read_failed(401), CarryFailure::Denied),
            (
                CarrySourceError::HashMismatch.into(),
                CarryFailure::InvalidSource,
            ),
            (
                anyhow::anyhow!("'x' isn't a workspace prefix"),
                CarryFailure::InvalidSource,
            ),
            (
                anyhow::anyhow!("disk full").context(CarryWriteFailed),
                CarryFailure::WriteFailed,
            ),
            // A push's cause may hold anything; the marker decides.
            (
                read_failed(503).context(CarryPushFailed),
                CarryFailure::PushFailed,
            ),
        ];
        for (cause, class) in cases {
            assert_eq!(CarryFailure::of(&cause), class, "{cause:#}");
        }
        let retryable: Vec<&str> = [
            CarryFailure::Unreachable,
            CarryFailure::Timeout,
            CarryFailure::Throttled,
            CarryFailure::Denied,
            CarryFailure::InvalidSource,
            CarryFailure::WriteFailed,
            CarryFailure::PushFailed,
        ]
        .into_iter()
        .filter(|c| c.retryable())
        .map(CarryFailure::name)
        .collect();
        assert_eq!(
            retryable,
            ["unreachable", "timeout", "throttled", "push_failed"]
        );
    }

    #[test]
    fn a_retryable_carry_failure_exits_1_with_its_counts() {
        let (message, exit, body) = carry_incomplete(
            "p",
            "s",
            &stopped(Some(5), Some("record/a"), read_failed(503)),
        );
        assert_eq!(exit, 1);
        assert_eq!(
            body,
            serde_json::json!({
                "superseded": "p", "name": "s", "failure": "throttled", "retryable": true,
                "keys": 5, "held": 4, "remaining": 1, "carried": 3,
            })
        );
        assert_eq!(
            message,
            "--supersede: 'p' is fenced and 's' exists, but the carry stopped: a bucket read of \
             'record/a' was throttled; 4 of 5 keys carried, 1 remain. Run the same command \
             again to finish it"
        );
    }

    #[test]
    fn a_carry_whose_plan_failed_leaves_its_counts_out_and_exits_3() {
        let (message, exit, body) = carry_incomplete(
            "p",
            "s",
            &stopped(None, None, CarrySourceError::BadKey.into()),
        );
        assert_eq!(exit, 3);
        assert_eq!(
            body,
            serde_json::json!({
                "superseded": "p", "name": "s", "failure": "invalid_source",
                "retryable": false, "carried": 0,
            })
        );
        assert!(
            message.contains(&CarrySourceError::BadKey.to_string()),
            "{message}"
        );
        assert!(message.contains("no key was carried"), "{message}");
    }

    /// Whatever the class, the text holds none of the cause's own text.
    #[test]
    fn a_carry_incomplete_refusal_never_shows_its_cause() {
        for keys in [None, Some(5)] {
            let causes = [
                read_failed(500),
                read_failed(403),
                anyhow::anyhow!(SECRET),
                anyhow::anyhow!(SECRET).context(CarryWriteFailed),
                anyhow::anyhow!(SECRET).context(CarryPushFailed),
            ];
            for cause in causes {
                let key = keys.map(|_| "record/a");
                let (message, _, body) = carry_incomplete("p", "s", &stopped(keys, key, cause));
                assert!(!message.contains("secret"), "{message}");
                assert!(!body.to_string().contains("secret"), "{body}");
            }
        }
    }
}
