//! The output check a writing command passes before it answers
//! (DESIGN-koto-cloud-write-integrity, Decision 3).
//!
//! Under the cloud backend a write lands on this host first and is pushed
//! after. The push used to be best effort: a failure printed a warning, the
//! command printed its answer and exited 0, and a caller took a write the
//! bucket never saw as done. Here a writing command's answer waits on the
//! push instead:
//!
//! - **Settle first.** Before the command writes, whatever an earlier
//!   command left owed of the session is pushed ([`begin_write`]). If that
//!   still fails, nothing is applied and the command exits 3 with
//!   `applied: false`.
//! - **Push before print.** Where the command prints its answer ([`emit`]),
//!   the writes a tick deferred are pushed, the owed record is read again,
//!   and if a required class is still owed the answer is replaced by one
//!   `push_owed` or `session_conflict` object, exit 3, `applied: true`.
//! - **A failed command answers for its own write.** The same check runs in
//!   the error path ([`before_print`], [`on_failure`]), but the owed record
//!   is the session's: another command may have marked what it lists. So
//!   the object replaces the error only when this process may have written
//!   something ([`crate::session::store_context::wrote`]). Otherwise the
//!   command reports its own error, and one stderr line says that the
//!   session still owes a push ([`print_owed_line`]).
//!
//! The push failures themselves don't travel back as errors: the writes that
//! push sit deep in the storage layer, whose callers read an error as "the
//! write failed" when here it was applied. They are noted per session
//! instead ([`crate::session::store_context::note_push_failure`]), and the
//! owed list is always read from the record ([`crate::session::owed::owed`]),
//! so what the object lists is exactly what is still owed. Optional classes
//! (the summary, the name index, pin records) never fail a command.
//!
//! A process whose writes another process pushes (a command a tick runs, or
//! one inside a write window) has no contract: the tick or the window's
//! flush answers for them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::session::cloud::{FailedPush, PushFailure, PushReason};
use crate::session::owed::{self, OwedObject};
use crate::session::store_context::{self, noted_push_failure, NotedPush, StoreRef};
use crate::session::{Backend, LookupFailed, RemovalUnconfirmed};

use super::{store_guard, Command, EXIT_INFRASTRUCTURE};

/// The session a writing command answers for, and how far it got.
struct Contract {
    session: String,
    /// This host's directory of the session, where the owed record is.
    dir: PathBuf,
    /// The backend that pushes what a tick deferred, for `koto next`.
    flusher: Option<&'static Backend>,
    /// Whether the push-before-print check has run. It runs once: the
    /// answer it lets through, or the object it prints instead, is the
    /// command's only output.
    finished: bool,
    /// The length of this host's log when the contract was taken, `None`
    /// when there was none: under an exception flag, a log that changed
    /// since is a write the exception let through.
    log_len: Option<u64>,
}

/// The session `run()` named as the one the command writes, before a
/// backend is built.
static TARGET: Mutex<Option<String>> = Mutex::new(None);
/// The contract, once [`begin_write`] took one on.
static CONTRACT: Mutex<Option<Contract>> = Mutex::new(None);
/// Whether [`begin_write`] already ran: `build_backend` may be called more
/// than once in a command, and only the first settles.
static BEGUN: AtomicBool = AtomicBool::new(false);
/// Whether the target is a session the command creates ([`set_new_target`]).
static NEW_TARGET: AtomicBool = AtomicBool::new(false);
/// The exception flag this command runs under, once [`take_exceptions`]
/// granted one for its target.
static EXCEPTION: Mutex<Option<Exception>> = Mutex::new(None);
/// The fields a writing command's answer gains under an exception flag,
/// once the check let the answer through ([`emit`]).
static EXCEPTION_FIELDS: Mutex<Option<serde_json::Value>> = Mutex::new(None);
/// The session's writers lock, held until the command exits
/// ([`owed::hold_writer`]).
static WRITER: Mutex<Option<owed::WriterHold>> = Mutex::new(None);
/// Whether `--allow-store-mismatch` was given to `koto session prune`.
static PRUNE_ALLOWS_MISMATCH: AtomicBool = AtomicBool::new(false);
/// A refusal the check found in place of a confirmed push (the session
/// imported elsewhere, superseded or rebound), with whether the command is
/// `koto next`, for the answer to give way to ([`report_refusal`]).
static REFUSAL: Mutex<Option<(store_context::PushRefusal, bool)>> = Mutex::new(None);

/// A write let through without the bucket's confirmation, by one of the two
/// flags a command line alone can give.
#[derive(Debug, Clone)]
struct Exception {
    /// `offline` or `store_mismatch`.
    kind: &'static str,
    /// The store the session's header records.
    recorded: StoreRef,
    /// The store this process resolved.
    resolved: StoreRef,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Name `session` as the one this command writes. `run()` calls it from the
/// store guard's classification, before any backend is built.
pub(super) fn set_target(session: &str) {
    *lock(&TARGET) = Some(session.to_string());
}

/// Name `session` as one this command creates (`koto init`). The output
/// check still applies, but nothing is settled first: a new name owes
/// nothing, and a name that already exists makes `init` refuse with its own
/// "already exists" answer before it writes, which a push object in its
/// place would hide.
pub(super) fn set_new_target(session: &str) {
    set_target(session);
    NEW_TARGET.store(true, Ordering::SeqCst);
}

/// Grant the exception flags given on the command line for `command`, which
/// accepts them (`store_guard::exception_flags_usage` checked that): returns
/// true when `--allow-store-mismatch` let a write through to a session whose
/// header records another store, so the store guard's refusal is skipped.
///
/// - `--offline`: the process sends no request; the write is kept on this
///   host and owed.
/// - `--allow-store-mismatch` on a session whose header records another
///   store: the same, with the store guard letting it through. On a session
///   of this process's own store it changes nothing. `--offline` alone on
///   such a session is still refused with `store_mismatch`.
/// - `koto session prune --allow-store-mismatch`: noted for the prune, which
///   judges each candidate on another store itself.
///
/// Either flag is read from the command line only.
pub(super) fn take_exceptions(command: &Command, offline: bool, allow_mismatch: bool) -> bool {
    if !offline && !allow_mismatch {
        return false;
    }
    if matches!(
        store_guard::exception_flags(command),
        store_guard::ExceptionFlags::AllowMismatchOnly
    ) {
        PRUNE_ALLOWS_MISMATCH.store(allow_mismatch, Ordering::SeqCst);
        return false;
    }
    let Some(resolved) = store_guard::resolved_store() else {
        return false;
    };
    let target = match command {
        Command::Init { name, .. } => Some((name.clone(), true)),
        other => match store_guard::classify(other) {
            store_guard::Guard::Writes(name) => Some((name, false)),
            _ => None,
        },
    };
    let Some((session, new)) = target else {
        return false;
    };
    if allow_mismatch && !new {
        if let Some(mismatch) = store_guard::mismatch_for(&resolved, &session) {
            store_context::set_allow_store_mismatch();
            store_context::set_offline();
            *lock(&EXCEPTION) = Some(Exception {
                kind: "store_mismatch",
                recorded: mismatch.recorded,
                resolved: mismatch.resolved,
            });
            return true;
        }
    }
    if offline {
        store_context::set_offline();
        let recorded = if new {
            None
        } else {
            store_guard::recorded_store(&resolved, &session)
        };
        *lock(&EXCEPTION) = Some(Exception {
            kind: "offline",
            recorded: recorded.unwrap_or_else(|| resolved.clone()),
            resolved,
        });
    }
    false
}

/// Whether `koto session prune` was given `--allow-store-mismatch`.
pub(super) fn prune_allows_mismatch() -> bool {
    PRUNE_ALLOWS_MISMATCH.load(Ordering::SeqCst)
}

/// The `store_exception_recorded` event for a write `kind` let through on
/// a session recorded on `recorded`, from a process on `resolved`.
pub(super) fn exception_event(
    kind: &str,
    recorded: &StoreRef,
    resolved: &StoreRef,
) -> crate::engine::types::EventPayload {
    use crate::engine::types::{EventPayload, StoreExceptionRecorded, StoreExceptionStore};
    let store = |s: &StoreRef| StoreExceptionStore {
        kind: s.kind.clone(),
        bucket: s.bucket.clone(),
    };
    EventPayload::StoreExceptionRecorded(StoreExceptionRecorded {
        kind: kind.to_string(),
        recorded: store(recorded),
        resolved: store(resolved),
    })
}

/// Append the `store_exception_recorded` event to the log of `session` in
/// `dir`, and mark the log owed: the event, like the write it records, is
/// on this host only until a command without the flag pushes it.
pub(super) fn record_exception(
    dir: &std::path::Path,
    session: &str,
    kind: &str,
    recorded: &StoreRef,
    resolved: &StoreRef,
) -> anyhow::Result<()> {
    owed::mark(dir, crate::session::owed::OwedClass::StateLog)?;
    crate::engine::persistence::append_event(
        &dir.join(crate::session::state_file_name(session)),
        &exception_event(kind, recorded, resolved),
        &crate::engine::types::now_iso8601(),
    )?;
    Ok(())
}

fn log_len(dir: &std::path::Path, session: &str) -> Option<u64> {
    std::fs::metadata(dir.join(crate::session::state_file_name(session)))
        .ok()
        .map(|m| m.len())
}

/// Take on the contract for the target session once the cloud backend is
/// built, and push what an earlier command left owed of it before this one
/// writes. Nothing owed reads this host's files only and sends no request.
///
/// A settle the bucket still refuses exits 3 here, `applied: false`, before
/// the command changes anything. A refusal that isn't a failed push (the
/// session imported elsewhere, say) is returned for the command to report.
pub(super) fn begin_write(backend: &Backend) -> anyhow::Result<()> {
    if BEGUN.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let Some(session) = lock(&TARGET).clone() else {
        return Ok(());
    };
    let excepted = lock(&EXCEPTION).is_some();
    if !excepted && !matches!(backend, Backend::Cloud(_)) {
        return Ok(());
    }
    // A command a tick or a write window runs leaves its writes for that
    // tick or window to push and answer for.
    if backend.defers_to_another(&session) {
        return Ok(());
    }
    let base = backend.local_base_dir().to_path_buf();
    let dir = base.join(&session);
    let new_target = NEW_TARGET.load(Ordering::SeqCst);
    if new_target && dir.join(crate::session::state_file_name(&session)).exists() {
        // `init` on a name this host already holds refuses before it
        // writes; that refusal is the answer, not what the old copy owes.
        return Ok(());
    }
    // This command answers for its push: its first failed push of the
    // session is the last it tries.
    crate::session::store_context::set_one_push_attempt();
    *lock(&CONTRACT) = Some(Contract {
        session: session.clone(),
        dir: dir.clone(),
        flusher: None,
        finished: false,
        log_len: log_len(&dir, &session),
    });
    // Held for the command's life. A writer of the session still running on
    // this host has marked what it is about to push, and pushes it itself:
    // settling those marks on its behalf races its push, so only a command
    // that is the session's one writer settles.
    let (alone, hold) = match owed::hold_writer(&dir) {
        Some((hold, alone)) => (alone, Some(hold)),
        None => (true, None),
    };
    let settled = settle_on_begin(backend, &session, &dir, excepted || new_target || !alone);
    if let Some(hold) = hold {
        hold.share();
        *lock(&WRITER) = Some(hold);
    }
    settled
}

/// The settle [`begin_write`] makes, unless `skip`.
fn settle_on_begin(
    backend: &Backend,
    session: &str,
    dir: &std::path::Path,
    skip: bool,
) -> anyhow::Result<()> {
    let base = backend.local_base_dir().to_path_buf();
    // Under an exception flag nothing is sent: what is owed stays owed for
    // the next command without it.
    if skip || !owed::any_required(&owed::owed(dir)) {
        return Ok(());
    }
    if let Err(e) = backend.settle_owed(session) {
        if let Some(failure) = failure_in(&e) {
            // The push's own error on stderr, as a failed push has always
            // said it there; the object on stdout is fixed text.
            eprintln!("koto: {e:#}");
            let owed = owed::owed(dir);
            let object = push_object(session, &base, Done::Nothing, Some(failure), &owed);
            finish_with(object);
        }
        return Err(e);
    }
    Ok(())
}

/// Give the contract the backend that pushes what a tick deferred
/// (`koto next`, whose writes go into a batch pushed on the way out).
pub(super) fn set_flusher(backend: &'static Backend) {
    if let Some(contract) = lock(&CONTRACT).as_mut() {
        contract.flusher = Some(backend);
    }
}

/// How the command [`check`] runs for ended.
#[derive(Clone, Copy)]
enum Outcome {
    /// It has an answer to print.
    Succeeded,
    /// It has an error to report.
    Failed,
}

/// The line [`print_owed_line`] prints, left by [`check_push`] for a failed
/// command that reports its own error although its session owes a push.
static OWED_LINE: Mutex<Option<String>> = Mutex::new(None);

/// Say on stderr, after a failed command's own error, that its session still
/// owes the bucket a push, if [`check_push`] found so. The command that owed
/// it may be gone, and nobody else would hear of it.
pub(super) fn print_owed_line() {
    if let Some(line) = lock(&OWED_LINE).take() {
        eprintln!("{line}");
    }
}

/// The text of [`print_owed_line`]. A push koto refused to send
/// ([`PushReason::Refused`]) is refused on a flush too, so the line then
/// names no command to run, as `push_command` is null.
fn owed_line(session: &str, refused: bool) -> String {
    if refused {
        return format!(
            "koto: session '{session}' still owes its bucket a push that a flush can't send"
        );
    }
    format!(
        "koto: session '{session}' still owes its bucket a push; run koto session flush {session}"
    )
}

/// What the push object says in `applied` when it replaces a command's
/// answer or error, or `None` when that answer or error stands. `owed` is
/// whether the session owes a required class, `wrote` whether this process
/// may have written, and `conflict` whether a push met a session conflict.
fn applied_in_object(owed: bool, outcome: Outcome, wrote: bool, conflict: bool) -> Option<bool> {
    let answers = match outcome {
        Outcome::Succeeded => true,
        Outcome::Failed => wrote,
    };
    if owed && answers {
        return Some(true);
    }
    // A conflict met with nothing written, or before the write landed (the
    // version check runs first): nothing was applied.
    conflict.then_some(false)
}

/// Whether the push-before-print check already ran, so the tick's exit
/// hook has nothing left to push.
pub(super) fn finished() -> bool {
    lock(&CONTRACT).as_ref().is_some_and(|c| c.finished)
}

/// Print a writing command's answer, `json`, once what it wrote is
/// confirmed in the bucket; if a required class is still owed, print the
/// `push_owed` or `session_conflict` object in its place and exit 3. With no
/// contract (the local backend, a read, a deferred process) it prints
/// `json` as it is.
pub(super) fn emit(json: &str) {
    if let Some(object) = check(Outcome::Succeeded) {
        finish_with(object);
    }
    if let Some(code) = report_refusal() {
        crate::read_deadline::settle();
        crate::exit::exit(code);
    }
    match lock(&EXCEPTION_FIELDS).take() {
        Some(fields) => println!("{}", with_fields(json, &fields)),
        None => println!("{json}"),
    }
}

/// `json`, a serialized object, with the members of `fields` (an object)
/// added at its end. The object's own members keep their order, which a
/// serialized struct (`koto next`'s answer) relies on. Anything that isn't
/// an object is returned as it is.
fn with_fields(json: &str, fields: &serde_json::Value) -> String {
    let trimmed = json.trim_end();
    let (Some(body), Some(extra)) = (trimmed.strip_suffix('}'), fields.as_object()) else {
        return json.to_string();
    };
    if !trimmed.starts_with('{') || extra.is_empty() {
        return json.to_string();
    }
    let mut out = body.trim_end().to_string();
    let mut first = out.ends_with('{');
    for (key, value) in extra {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&serde_json::to_string(key).unwrap_or_default());
        out.push(':');
        out.push_str(&serde_json::to_string(value).unwrap_or_default());
    }
    out.push('}');
    out
}

/// [`emit`] for a value.
pub(super) fn emit_value(value: &serde_json::Value) {
    emit(&serde_json::to_string(value).unwrap_or_default());
}

/// The check for a writing command that prints nothing on success: exit 3
/// with the push object if a required class is still owed, return
/// otherwise.
pub(super) fn finish_quiet() {
    if let Some(object) = check(Outcome::Succeeded) {
        finish_with(object);
    }
    if let Some(code) = report_refusal() {
        crate::read_deadline::settle();
        crate::exit::exit(code);
    }
}

/// The refusal [`check`] found in place of a confirmed push, reported as the
/// command reports it when it meets the refusal itself: `koto next` prints
/// its error envelope on stdout, exit 2; any other command prints the
/// refusal's message on stderr, exit 2. `Some(code)`
/// when one was reported. A write the bucket refused outright is never
/// answered as if it were confirmed.
fn report_refusal() -> Option<i32> {
    let (refusal, next) = lock(&REFUSAL).take()?;
    if next {
        let mut body = serde_json::json!({"error": {
            "code": refusal.code,
            "message": refusal.message,
            "details": [],
        }});
        if let (Some(out), Some(fields)) = (body.as_object_mut(), refusal.fields.as_object()) {
            out.extend(fields.clone());
        }
        crate::session::lost_piece::attach_recorded(&mut body);
        println!("{}", serde_json::to_string(&body).unwrap_or_default());
        return Some(2);
    }
    eprintln!("{}", refusal.message);
    Some(2)
}

/// Skip the check for a command whose own refusal says the write it was
/// making didn't happen; the next command on the session settles what is
/// owed before it writes.
pub(super) fn abandon() {
    if let Some(contract) = lock(&CONTRACT).as_mut() {
        contract.finished = true;
    }
}

/// The check on the error path, before `exit_with_error_code` prints: a
/// command that applied a write and then failed for another reason still
/// owes what it wrote, and the push object, exit 3, says so in place of
/// the error. One that wrote nothing returns to print its own error,
/// whatever the session owes for others.
pub(super) fn before_print(error: &serde_json::Value) {
    if let Some(object) = check(Outcome::Failed) {
        // The command's own error goes to stderr, so the reason it gave
        // isn't lost behind the push object.
        match error.get("error").and_then(|m| m.as_str()) {
            Some(message) => eprintln!("koto: {message}"),
            None => eprintln!("koto: {error}"),
        }
        finish_with(object);
    }
}

/// The check after a command returned, for one that printed its answer
/// without [`emit`]: its stdout is already written, so the push object goes
/// to stderr, and the exit is 3. `Some(code)` when the command must exit
/// with it.
pub(super) fn after_run() -> Option<i32> {
    let Some(object) = check(Outcome::Succeeded) else {
        return report_refusal();
    };
    eprintln!("{}", serde_json::to_string(&object).unwrap_or_default());
    Some(EXIT_INFRASTRUCTURE)
}

/// The check for a command that returned an error: the push object on
/// stdout, in place of the error, when a required class is still owed and
/// this process may have written, or when a push met a conflict.
/// `Some(code)` when it printed; `None` leaves the error to the caller.
pub(super) fn on_failure(e: &anyhow::Error) -> Option<i32> {
    if is_refusal(e) {
        // The push was refused, not lost: the session was imported
        // elsewhere, rebound or superseded. Flushing again here would only
        // meet the same refusal, and the command's own error report names
        // it with its code; a push object would hide that code behind
        // `push_owed`.
        abandon();
        return None;
    }
    let mut object = check(Outcome::Failed)?;
    // The cause goes to stderr; stdout carries the push object alone.
    eprintln!("koto: {e:#}");
    // A conflict the command met carries more than the cell may have.
    if let Some(PushFailure::Conflict { .. }) = failure_in(e) {
        if object["code"] != "session_conflict" {
            let done = Done::of(object["applied"] == true);
            object = conflict_from(object, done);
        }
    }
    println!("{}", serde_json::to_string(&object).unwrap_or_default());
    Some(EXIT_INFRASTRUCTURE)
}

/// Run the push-before-print check once: push what the tick deferred, read
/// the owed record, and give the object to print in place of the answer, or
/// of the error, if a required class is still owed ([`applied_in_object`]).
///
/// Every object that takes an answer's place comes from here, or from
/// [`report_refusal`]. Both name the missing pieces of the log that the
/// answer would have shown, since a tick has recorded them as seen by now.
fn check(outcome: Outcome) -> Option<serde_json::Value> {
    let mut object = object_in_place(outcome)?;
    crate::session::lost_piece::attach_recorded(&mut object);
    Some(object)
}

/// [`check`]'s object, without what the answer would have shown.
fn object_in_place(outcome: Outcome) -> Option<serde_json::Value> {
    let object = check_push(outcome);
    // A write the bucket's version floor refused is the command's answer,
    // not an owed push: the same build retrying would only be refused
    // again. `applied` says whether this host kept writes of this command
    // that the bucket never got.
    if let Some(refusal) = crate::session::floor::take_refusal_for_command() {
        if let Some(contract) = lock(&CONTRACT).as_mut() {
            contract.finished = true;
        }
        let applied = object.is_some_and(|o| o["applied"] == true);
        return Some(refusal.to_json(applied));
    }
    object
}

/// [`check`]'s push: flush what the command owes and answer with the push
/// object when a required class is still owed. A failed command that wrote
/// nothing gets none, and leaves the line [`print_owed_line`] prints.
fn check_push(outcome: Outcome) -> Option<serde_json::Value> {
    if let Some(exception) = lock(&EXCEPTION).clone() {
        check_excepted(&exception);
        return None;
    }
    let (session, dir, flusher) = {
        let mut guard = lock(&CONTRACT);
        let contract = guard.as_mut()?;
        if contract.finished {
            return None;
        }
        contract.finished = true;
        // A push the bucket refused outright (imported elsewhere, rebound,
        // superseded) is the command's own error to report, with its code:
        // on the error path its error says so, and an answer about to print
        // as if the write were confirmed gives way to it.
        if crate::session::store_context::push_refused(&contract.session) {
            *lock(&REFUSAL) = crate::session::store_context::noted_refusal(&contract.session)
                .map(|r| (r, contract.flusher.is_some()));
            return None;
        }
        (
            contract.session.clone(),
            contract.dir.clone(),
            contract.flusher,
        )
    };
    if let Some(backend) = flusher {
        // A failure is noted where it is typed; what is still owed is read
        // from the record below.
        if let Err(e) = backend.flush_pending(&session) {
            if is_refusal(&e) {
                // A refusal, not a failed push: the session was imported
                // elsewhere, rebound or superseded. What it holds can't be
                // pushed here at all, and the tick's answer would read as
                // confirmed, so the refusal is reported in its place, with
                // its code ([`report_refusal`]).
                eprintln!(
                    "warning: cloud sync: the writes this tick and its commands made are \
                     kept on this host and not pushed to '{session}': {e:#}"
                );
                *lock(&REFUSAL) = crate::session::cloud::push_refusal_of(&e).map(|r| (r, true));
                return None;
            }
        }
    }
    let owed = owed::owed_here(&dir);
    let required = owed::any_required(&owed);
    let noted = noted_push_failure(&session);
    let conflict = noted == Some(NotedPush::Conflict);
    let wrote = store_context::wrote(&dir);
    let Some(applied) = applied_in_object(required, outcome, wrote, conflict) else {
        if required {
            let refused = noted == Some(NotedPush::Owed(PushReason::Refused));
            *lock(&OWED_LINE) = Some(owed_line(&session, refused));
        }
        return None;
    };
    let base = dir.parent().map(PathBuf::from).unwrap_or_default();
    let done = Done::of(applied);
    Some(push_object(&session, &base, done, None, &owed))
}

/// The check under an exception flag, which never fails the command: a
/// write made since the contract was taken is recorded in the session's log
/// (`store_exception_recorded`) and its log marked owed, and the answer
/// gains a `store` object naming the exception and the `owed` list.
fn check_excepted(exception: &Exception) {
    let (session, dir, before) = {
        let mut guard = lock(&CONTRACT);
        let Some(contract) = guard.as_mut() else {
            return;
        };
        if contract.finished {
            return;
        }
        contract.finished = true;
        (
            contract.session.clone(),
            contract.dir.clone(),
            contract.log_len,
        )
    };
    let now = log_len(&dir, &session);
    if now.is_some() && now != before {
        if let Err(e) = record_exception(
            &dir,
            &session,
            exception.kind,
            &exception.recorded,
            &exception.resolved,
        ) {
            eprintln!("koto: recording the store exception in '{session}': {e:#}");
        }
    }
    if now.is_none() {
        return;
    }
    *lock(&EXCEPTION_FIELDS) = Some(serde_json::json!({
        "store": {
            "local_only": true,
            "exception": exception.kind,
            "recorded": exception.recorded.to_json(),
            "resolved": exception.resolved.to_json(),
        },
        "owed": owed::owed(&dir),
    }));
}

/// What a flush did about an unfinished last line of the log.
pub(super) enum Tail {
    /// The log ends in none, or the cut failed for a reason of its own.
    Whole,
    /// It was cut, which stands whatever came of the push.
    Cut(crate::engine::persistence::TailCut),
    /// It is still there, or the log can't be read to tell, for the reason
    /// given. The second value is that reason as [`local_reason`] types it.
    Stays(String, Option<PushReason>),
}

/// The reason in `e` when it lies on this host and not in the bucket: another
/// koto process held the log or the version record past the wait, or the cut
/// of the log's unfinished line failed here.
pub(super) fn local_reason(e: &anyhow::Error) -> Option<PushReason> {
    use crate::engine::persistence::{state_log_busy, TailCutFailed};
    use crate::session::version::VersionLocked;
    let locked = e.chain().any(|cause| cause.is::<VersionLocked>());
    if locked || state_log_busy(e).is_some() {
        return Some(PushReason::ConcurrentAccess);
    }
    let cut = e
        .chain()
        .find_map(|cause| cause.downcast_ref::<TailCutFailed>())?;
    Some(if cut.in_use {
        PushReason::ConcurrentAccess
    } else {
        PushReason::LocalFailure
    })
}

/// Exit 3 with the push object for `session`, `applied: false`: what
/// `koto session flush` prints while `owed` lists anything, required or
/// optional. `error` is the flush's own failure, when it returned one, and
/// `tail` what became of the log's unfinished line.
pub(super) fn exit_owed(
    backend: &Backend,
    session: &str,
    error: Option<&anyhow::Error>,
    tail: Tail,
    owed: &[OwedObject],
) -> ! {
    let of_push = error.and_then(failed_push);
    let kept_by = match &tail {
        Tail::Stays(why, kept_by) => {
            if kept_by.is_some() {
                eprintln!("koto: {why}");
            }
            *kept_by
        }
        _ => None,
    };
    // Beside that cause, a settle that only finds the log still owed for the
    // uncut line says nothing new.
    let settle_repeats = kept_by.is_some() && of_push.is_some_and(FailedPush::only_still_owed);
    if let Some(e) = error.filter(|_| !settle_repeats) {
        eprintln!("koto: {e:#}");
    }
    // What the bucket answered comes first. A settle whose pushes were all
    // confirmed got no failure from it, so then the reason is the one here.
    let here = match of_push {
        Some(push) if !push.only_still_owed() => None,
        _ if noted_push_failure(session) == Some(NotedPush::Conflict) => None,
        _ => error.and_then(local_reason).or(kept_by),
    };
    let here = here.map(|reason| PushFailure::Owed {
        reason,
        owed: owed.to_vec(),
    });
    let failure = here.as_ref().or(of_push.map(|push| &push.failure));
    let done = match tail {
        Tail::Cut(_) => Done::Cut,
        _ => Done::Nothing,
    };
    let mut object = push_object(session, backend.local_base_dir(), done, failure, owed);
    match tail {
        Tail::Whole => {}
        Tail::Cut(cut) => object["tail_cut"] = serde_json::json!(cut),
        Tail::Stays(why, _) => {
            let error = object["error"].as_str().unwrap_or_default();
            object["error"] = format!("{}. Also, {why}", error.trim_end_matches('.')).into();
        }
    }
    finish_with(object);
}

/// The object `koto session cleanup` and `koto session prune` print, exit
/// 3, when a removal couldn't be confirmed ([`RemovalUnconfirmed`]): this
/// host's copy was kept. `reason` is `owed` (nothing was deleted; `koto
/// session flush` first), `delete_failed` or `listing_failed` (run the
/// removal again once the bucket answers). The message is the error's fixed
/// text: nothing the bucket or the endpoint said is in it.
pub(super) fn removal_unconfirmed_object(
    e: &RemovalUnconfirmed,
    command: &str,
) -> serde_json::Value {
    serde_json::json!({
        "error": e.to_string(),
        "command": command,
        "code": RemovalUnconfirmed::CODE,
        "applied": false,
        "session": e.session,
        "reason": e.reason.as_str(),
        "owed": e.owed,
        "remaining": e.remaining,
    })
}

/// Print [`removal_unconfirmed_object`] for `e` and exit 3.
pub(super) fn exit_removal_unconfirmed(e: &RemovalUnconfirmed, command: &str) -> ! {
    finish_with(removal_unconfirmed_object(e, command));
}

/// The object a command prints, exit 3, when it couldn't finish looking for
/// a session ([`LookupFailed`]): `koto init` and `koto session start`
/// create nothing on it, since the name may be in use. Its message is the
/// lookup's own fixed text.
pub(super) fn session_lookup_failed_object(
    failed: &LookupFailed,
    command: &str,
) -> serde_json::Value {
    serde_json::json!({
        "error": failed.to_string(),
        "command": command,
        "code": LookupFailed::CODE,
        "applied": false,
        "session": failed.session,
        "reason": failed.reason.as_str(),
        "index": failed.index.as_str(),
    })
}

/// Whether `e` refuses the push rather than failing it: the session was
/// imported elsewhere or superseded. What it holds can't go to this copy
/// at all, so there is nothing for a later flush to push.
fn is_refusal(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.is::<crate::session::SessionMigrated>())
        || crate::engine::persistence::session_superseded(e).is_some()
}

/// Print `object` and exit 3, running the exit hooks.
fn finish_with(object: serde_json::Value) -> ! {
    crate::read_deadline::settle();
    if let Some(contract) = lock(&CONTRACT).as_mut() {
        contract.finished = true;
    }
    println!("{}", serde_json::to_string(&object).unwrap_or_default());
    crate::exit::exit(EXIT_INFRASTRUCTURE);
}

/// The typed push failure in `e`'s chain of causes, if a push made one.
fn failure_in(e: &anyhow::Error) -> Option<&PushFailure> {
    failed_push(e).map(|f| &f.failure)
}

fn failed_push(e: &anyhow::Error) -> Option<&FailedPush> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<FailedPush>())
}

/// What a command did on this host before the object that takes its answer's
/// place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Done {
    /// It wrote what it was run for. The only one with `applied: true`.
    Applied,
    Nothing,
    /// `koto session flush` cut the log's unfinished line.
    Cut,
    /// `koto next` cut it before it looked at the log, and stopped before it
    /// wrote anything else.
    CutByNext,
}

impl Done {
    /// For any command but a flush, which knows its cut itself.
    fn of(applied: bool) -> Self {
        match (applied, crate::session::lost_piece::own_cut()) {
            (true, _) => Done::Applied,
            (false, Some(_)) => Done::CutByNext,
            (false, None) => Done::Nothing,
        }
    }

    /// The part of an error's text that says so when nothing was applied.
    fn said(self) -> &'static str {
        match self {
            Done::Cut | Done::CutByNext => "this command only cut an unfinished line off the log",
            Done::Applied | Done::Nothing => "this command changed nothing",
        }
    }

    /// What that text ends with.
    fn advice(self) -> &'static str {
        match self {
            Done::CutByNext => {
                ". If it was given evidence, that wasn't written: submit it again after that, if \
                 `koto next` still asks for it"
            }
            _ => "",
        }
    }
}

/// The object a writing command prints, exit 3, in place of its answer when
/// the bucket didn't confirm what it wrote: `push_owed` (for one of the
/// [`PushReason`]s; unless that is `Refused`, `koto session flush` pushes it
/// later) or `session_conflict` (this host's copy can't be pushed over the
/// bucket's: the two logs diverged, or the bucket's version record has
/// moved past the one this host last synced; `koto session resolve` settles
/// it). `applied` says whether the write landed on this host ([`Done`]). The message
/// is a fixed sentence: nothing the bucket or the endpoint said, which
/// could carry credentials, is in it.
fn push_object(
    session: &str,
    base: &std::path::Path,
    done: Done,
    failure: Option<&PushFailure>,
    owed: &[OwedObject],
) -> serde_json::Value {
    let conflict = match failure {
        Some(PushFailure::Conflict { .. }) => true,
        Some(PushFailure::Owed { .. }) => false,
        None => noted_push_failure(session) == Some(NotedPush::Conflict),
    };
    let reason = match failure {
        Some(PushFailure::Owed { reason, .. }) => *reason,
        _ => match noted_push_failure(session) {
            Some(NotedPush::Owed(reason)) => reason,
            _ => PushReason::Unreachable,
        },
    };
    // A refused push won't clear on a retry, so it says so and names no
    // flush command; the rest of the fields are the same owed shape.
    let refused = reason == PushReason::Refused;
    let error = match reason {
        PushReason::Refused => refused_message(session, done),
        PushReason::ConcurrentAccess => in_use_message(session, done),
        PushReason::LocalFailure => cut_failed_message(session),
        PushReason::Unreachable | PushReason::CredentialsRejected => owed_message(session, done),
    };
    let mut object = serde_json::json!({
        "error": error,
        "code": "push_owed",
        "reason": reason,
        "applied": done == Done::Applied,
        "session": session,
        "state": local_state(base, session),
        "owed": owed,
        "push_command": if refused {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(format!("koto session flush {session}"))
        },
    });
    if conflict {
        object = conflict_from(object, done);
    }
    object
}

/// `object`, printed for a command that did `done`, rewritten as
/// `session_conflict`.
fn conflict_from(mut object: serde_json::Value, done: Done) -> serde_json::Value {
    let session = object["session"].as_str().unwrap_or_default().to_string();
    if let Some(map) = object.as_object_mut() {
        map.remove("reason");
        map.remove("push_command");
        map.insert("code".into(), "session_conflict".into());
        map.insert("error".into(), conflict_message(&session, done).into());
        map.insert(
            "resolve_command".into(),
            format!("koto session resolve {session} --keep <local|remote>").into(),
        );
    }
    object
}

/// For a flush that met another koto process at the log or the version
/// record. What it could send before that is sent.
fn in_use_message(session: &str, done: Done) -> String {
    let cut = match done {
        Done::Cut => " It did cut an unfinished line off the log.",
        _ => "",
    };
    format!(
        "another koto process is writing session '{session}' on this host, so the flush couldn't \
         finish; `owed` lists what the bucket still lacks, and push_command sends \
         it once that process has ended.{cut}"
    )
}

/// For a flush whose cut of the log's unfinished line failed on this host.
fn cut_failed_message(session: &str) -> String {
    format!(
        "the unfinished line at the end of session '{session}'s log couldn't be cut off on this \
         host, so the log is as it was and still owed to the bucket; put right what stopped the \
         cut, then run push_command"
    )
}

fn refused_message(session: &str, done: Done) -> String {
    let (said, advice) = (done.said(), done.advice());
    if done == Done::Applied {
        format!(
            "the write to session '{session}' is kept on this host, but its owed template \
             upload wasn't sent: the compiled template doesn't match the session's record. \
             Don't send the evidence again; leave the session as it is and start a new one for \
             the work, and check who can write to the store"
        )
    } else {
        format!(
            "session '{session}' has an owed template upload whose compiled template doesn't \
             match the session's record, so nothing was sent and {said}; \
             leave the session as it is and start a new one for the work, and check who can \
             write to the store{advice}"
        )
    }
}

fn owed_message(session: &str, done: Done) -> String {
    let (said, advice) = (done.said(), done.advice());
    if done == Done::Applied {
        format!(
            "the write to session '{session}' is kept on this host, but the bucket didn't \
             confirm it; run push_command to push what is owed"
        )
    } else {
        format!(
            "session '{session}' owes the bucket writes an earlier command made, and they \
             still couldn't be pushed, so {said}; run push_command \
             once the bucket is reachable{advice}"
        )
    }
}

fn conflict_message(session: &str, done: Done) -> String {
    let (said, advice) = (done.said(), done.advice());
    if done == Done::Applied {
        format!(
            "the write to session '{session}' is kept on this host, but another host wrote \
             the bucket's copy since this one last read it; run resolve_command to choose \
             which copy stands"
        )
    } else {
        format!(
            "another host wrote the bucket's copy of session '{session}' since this one last \
             read it, so {said}; run resolve_command to choose which \
             copy stands{advice}"
        )
    }
}

/// The state this host's log of `session` is in, or null when it can't be
/// read.
fn local_state(base: &std::path::Path, session: &str) -> serde_json::Value {
    let path = base
        .join(session)
        .join(crate::session::state_file_name(session));
    match crate::engine::persistence::read_events(&path) {
        Ok((_, events)) => {
            serde_json::json!(crate::engine::persistence::derive_state_from_log(&events))
        }
        Err(_) => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::owed::OwedClass;

    /// No refusal object may send the caller past the check it refuses on.
    fn names_no_bypass(object: &serde_json::Value) {
        let text = object.to_string();
        for flag in ["--offline", "--allow-store-mismatch", "http://", "https://"] {
            assert!(!text.contains(flag), "{flag} in {text}");
        }
    }

    #[test]
    fn a_removal_unconfirmed_object_names_its_fields_and_no_bypass() {
        use crate::session::{RemovalReason, RemovalUnconfirmed};
        for (reason, text) in [
            (RemovalReason::Owed, "owed"),
            (RemovalReason::DeleteFailed, "delete_failed"),
            (RemovalReason::ListingFailed, "listing_failed"),
            (RemovalReason::CopyUnreadable, "copy_unreadable"),
            (RemovalReason::Offline, "offline"),
        ] {
            let e = RemovalUnconfirmed {
                session: "wf".to_string(),
                reason,
                owed: vec![OwedObject::class(OwedClass::StateLog)],
                remaining: vec!["koto/wf/wf.state.jsonl".to_string()],
            };
            let object = removal_unconfirmed_object(&e, "session cleanup");
            assert_eq!(object["code"], "removal_unconfirmed");
            assert_eq!(object["command"], "session cleanup");
            assert_eq!(object["applied"], false);
            assert_eq!(object["session"], "wf");
            assert_eq!(object["reason"], text);
            assert_eq!(object["remaining"][0], "koto/wf/wf.state.jsonl");
            assert!(object["owed"].is_array());
            assert!(object["error"].as_str().unwrap().contains("'wf'"));
            names_no_bypass(&object);
        }
    }

    #[test]
    fn a_session_lookup_failed_object_names_its_fields_and_no_bypass() {
        use crate::session::{LookupFailed, LookupFailedReason, LookupIndex};
        let failed = LookupFailed {
            session: "wf".to_string(),
            message: "koto couldn't tell whether the bucket holds session 'wf'".to_string(),
            reason: LookupFailedReason::ListingFailed,
            index: LookupIndex::Unknown,
        };
        let object = session_lookup_failed_object(&failed, "init");
        assert_eq!(object["code"], "session_lookup_failed");
        assert_eq!(object["applied"], false);
        assert_eq!(object["session"], "wf");
        assert_eq!(object["reason"], failed.reason.as_str());
        assert_eq!(object["index"], failed.index.as_str());
        names_no_bypass(&object);
    }

    #[test]
    fn a_push_owed_object_names_its_fields_and_no_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let owed = vec![
            OwedObject::class(OwedClass::StateLog),
            OwedObject::class(OwedClass::VersionRecord),
        ];
        let failure = PushFailure::Owed {
            reason: PushReason::CredentialsRejected,
            owed: owed.clone(),
        };
        let object = push_object("wf", tmp.path(), Done::Applied, Some(&failure), &owed);
        assert_eq!(object["code"], "push_owed");
        assert_eq!(object["reason"], "credentials_rejected");
        assert_eq!(object["applied"], true);
        assert_eq!(object["session"], "wf");
        assert_eq!(object["push_command"], "koto session flush wf");
        assert_eq!(object["owed"], serde_json::to_value(&owed).unwrap());
        assert!(object.get("resolve_command").is_none());
    }

    #[test]
    fn a_refused_push_names_its_own_reason_and_no_flush_command() {
        let tmp = tempfile::tempdir().unwrap();
        let owed = vec![OwedObject::class(OwedClass::Template)];
        let failure = PushFailure::Owed {
            reason: PushReason::Refused,
            owed: owed.clone(),
        };
        // applied: false -- nothing changed on this host either.
        let object = push_object("wf", tmp.path(), Done::Nothing, Some(&failure), &owed);
        assert_eq!(object["code"], "push_owed");
        assert_eq!(object["reason"], "refused");
        // No flush command, and the message doesn't say to retry.
        assert_eq!(object["push_command"], serde_json::Value::Null);
        let error = object["error"].as_str().unwrap();
        assert!(
            error.contains("doesn't match the session's record"),
            "{error}"
        );
        assert!(error.contains("this command changed nothing"), "{error}");
        assert!(!error.contains("once the bucket is reachable"), "{error}");
        assert!(object.get("resolve_command").is_none());

        // applied: true -- this host kept its write but the template wasn't
        // sent. Still no flush, and don't resend the evidence.
        let object = push_object("wf", tmp.path(), Done::Applied, Some(&failure), &owed);
        assert_eq!(object["reason"], "refused");
        assert_eq!(object["applied"], true);
        assert_eq!(object["push_command"], serde_json::Value::Null);
        let error = object["error"].as_str().unwrap();
        assert!(error.contains("kept on this host"), "{error}");
        assert!(
            error.contains("doesn't match the session's record"),
            "{error}"
        );
        assert!(error.contains("Don't send the evidence again"), "{error}");
        assert!(!error.contains("this command changed nothing"), "{error}");
    }

    #[test]
    fn exception_fields_go_at_the_end_and_keep_the_order_before_them() {
        let fields = serde_json::json!({"store": {"local_only": true}, "owed": []});
        assert_eq!(
            with_fields(r#"{"z":1,"a":2}"#, &fields),
            r#"{"z":1,"a":2,"owed":[],"store":{"local_only":true}}"#
        );
        assert_eq!(
            with_fields("{}", &fields),
            r#"{"owed":[],"store":{"local_only":true}}"#
        );
        // Not an object: left as it is.
        assert_eq!(with_fields("[1]", &fields), "[1]");
    }

    #[test]
    fn a_conflict_object_names_resolve_and_no_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let owed = vec![OwedObject::class(OwedClass::StateLog)];
        let failure = PushFailure::Conflict { owed: owed.clone() };
        let object = push_object("wf", tmp.path(), Done::Nothing, Some(&failure), &owed);
        assert_eq!(object["code"], "session_conflict");
        assert_eq!(object["applied"], false);
        assert!(object.get("reason").is_none());
        assert!(object.get("push_command").is_none());
        assert_eq!(
            object["resolve_command"],
            "koto session resolve wf --keep <local|remote>"
        );
    }

    #[test]
    fn a_failed_command_answers_for_a_push_only_when_it_may_have_written() {
        let failed = Outcome::Failed;
        for (what, owed, outcome, wrote, conflict, want) in [
            ("nothing owed", false, failed, true, false, None),
            ("own write owed", true, failed, true, false, Some(true)),
            ("another's write owed", true, failed, false, false, None),
            (
                "own write in conflict",
                true,
                failed,
                true,
                true,
                Some(true),
            ),
            (
                "another's in conflict",
                true,
                failed,
                false,
                true,
                Some(false),
            ),
            (
                "conflict, nothing owed",
                false,
                failed,
                true,
                true,
                Some(false),
            ),
            (
                "success, owed",
                true,
                Outcome::Succeeded,
                false,
                false,
                Some(true),
            ),
            (
                "success, nothing owed",
                false,
                Outcome::Succeeded,
                true,
                false,
                None,
            ),
        ] {
            assert_eq!(
                applied_in_object(owed, outcome, wrote, conflict),
                want,
                "{what}"
            );
        }
    }

    #[test]
    fn the_owed_line_names_the_flush_unless_a_flush_cannot_help() {
        assert_eq!(
            owed_line("wf", false),
            "koto: session 'wf' still owes its bucket a push; run koto session flush wf"
        );
        assert_eq!(
            owed_line("wf", true),
            "koto: session 'wf' still owes its bucket a push that a flush can't send"
        );
    }
}
