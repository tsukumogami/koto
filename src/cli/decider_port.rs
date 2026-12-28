//! The CLI's [`DeciderPort`]: the I/O half of a consultation.
//!
//! `handle_next` builds one only when `DeciderSettings::opted_in()` holds.
//! For each consultation the port:
//!
//! 1. takes a non-blocking `flock` on `<session_dir>/decider.lock`, or for a
//!    question on trial on `classifier-trial.lock`, trying again while the
//!    trials have time (never the state file, which `_batch_lock` and the
//!    append path already lock);
//! 2. re-reads the local log through `SessionBackend::read_events_local`,
//!    so these reads of the log make no network round trip, and keeps the
//!    header's `session_id`;
//! 3. derives the visit's seq and re-checks for a prior consultation;
//! 4. assembles each input of the fields asked from the context store or the
//!    variable bindings, within its byte budget, into [`AssembledInputs`];
//! 5. builds the request from those with `build_request` (the fixture
//!    runner in `koto decider report` enters at the same seam), then calls
//!    the provider and times it.
//!
//! 6. after the call returns, still under the lock, re-reads the log the
//!    same way and marks the consultation `superseded` if the session left
//!    the visit or it now holds evidence for a field that was asked, so the
//!    engine records it as `not_applied` and applies nothing.
//!
//! When the engine reports the `decider_consulted` append through
//! [`DeciderPort::recorded`], the port writes the ledger's `consulted`
//! record, still under the lock. The engine appends nothing for a question
//! on trial: the port passes its records and the trial lock on to a
//! [`TrialHolder`], which outlives the port, keeps that lock until the
//! records went out with a later event, and writes the ledger's record then.
//! What `koto next` reads in between can go to the bucket on a cloud-backed
//! session, under the trial lock and never under `decider.lock`.
//!
//! Any failure before the provider call (lock, read, left the state,
//! already consulted) is a [`ConsultReply::Skipped`], which the engine
//! turns into the opted-out response. An input problem is recorded as
//! `input_unavailable` and nothing is sent.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::cli::check_evaluator::{CliCheckEvaluator, ConsultBudget, Resolve};
use crate::cli::trial::TrialHolder;
use crate::decider::ledger::{append_or_warn, LedgerRecord};
use crate::decider::record::{ConsultationOutcome, UnavailableInput, UnavailableReason};
use crate::decider::request::{build_request, AssembledInputs, DeclaredField};
use crate::decider::types::{Decider, LabelledInput, SettingOrigin};
use crate::engine::decider::{
    prior_consultation, visit_start_index, visit_still_open, ConsultReply, ConsultRequest,
    ConsultResult, Consultation, DeciderPolicy, DeciderPort, VisitGuard,
};
use crate::engine::persistence::instructions_delivered_this_window;
use crate::engine::substitute::bindings_from_events;
use crate::engine::types::{now_iso8601, Event, EventPayload};
use crate::session::context::ContextStore;
use crate::session::context_log::{ContextReadRecord, READER_DECIDER};
use crate::session::{HeldRecord, SessionBackend};
use crate::template::decider::DeciderInputSource;
use crate::template::types::TemplateState;

/// File name of the per-session consultation lock. It holds no data.
pub const DECIDER_LOCK_FILE: &str = "decider.lock";

/// File name of the lock a trial takes in place of [`DECIDER_LOCK_FILE`], so
/// that no stable use ever finds a trial in its way. It holds no data.
pub const TRIAL_LOCK_FILE: &str = "classifier-trial.lock";

/// Renders a template string the way `koto next` renders a directive:
/// runtime names, then the tick's overlay, then the log's bindings.
pub type Render<'a> = Box<dyn Fn(&str) -> String + 'a>;

/// `decider.lock`, held for the length of one consultation (or one decider
/// check's criteria), or `classifier-trial.lock`, held until a trial's records
/// are handed over. Closing the file releases the `flock`.
pub struct LockHold {
    _file: File,
}

/// Take `<session_dir>/decider.lock` without waiting. `None` on contention
/// or any error. The routing decider's port and the check evaluator both
/// take it through here.
pub fn try_decider_lock(session_dir: &Path) -> Option<LockHold> {
    try_lock_file(&session_dir.join(DECIDER_LOCK_FILE))
}

/// Take `<session_dir>/classifier-trial.lock` the same way. A process may
/// take `decider.lock` while it holds this one, never the other way round.
pub fn try_trial_lock(session_dir: &Path) -> Option<LockHold> {
    try_lock_file(&session_dir.join(TRIAL_LOCK_FILE))
}

#[cfg(unix)]
fn try_lock_file(path: &Path) -> Option<LockHold> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .ok()?;
    // SAFETY: `fd` is borrowed from `file`, which outlives the call.
    let ret = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if ret != 0 {
        return None;
    }
    Some(LockHold { _file: file })
}

/// No `flock` off Unix: the lock is never taken.
#[cfg(not(unix))]
fn try_lock_file(_path: &Path) -> Option<LockHold> {
    let _ = OpenOptions::new;
    None
}

pub struct CliDeciderPort<'a> {
    backend: &'a dyn SessionBackend,
    context_store: &'a dyn ContextStore,
    session: String,
    decider: Box<dyn Decider>,
    policy: DeciderPolicy,
    endpoint_origin: SettingOrigin,
    render: Render<'a>,
    full: bool,
    session_id: Option<String>,
    recorded: usize,
    ledger_root: Option<PathBuf>,
    /// The per-call consultation cap shared with decider checks, when set.
    budget: Option<ConsultBudget>,
    /// `context_read` events for the context inputs the last consultation
    /// read, until the engine takes them.
    pending_reads: Vec<HeldRecord>,
    /// Where the records of a question on trial go, and what holds the trials'
    /// lock and budget; without one no such question is asked.
    trials: Option<&'a TrialHolder>,
    /// What grades the checks on trial, and substitutes one of them.
    checks: Option<(&'a CliCheckEvaluator<'a>, Resolve<'a>)>,
}

impl<'a> CliDeciderPort<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        backend: &'a dyn SessionBackend,
        context_store: &'a dyn ContextStore,
        session: &str,
        decider: Box<dyn Decider>,
        policy: DeciderPolicy,
        endpoint_origin: SettingOrigin,
        render: Render<'a>,
        full: bool,
    ) -> Self {
        CliDeciderPort {
            backend,
            context_store,
            session: session.to_string(),
            decider,
            policy,
            endpoint_origin,
            render,
            full,
            session_id: None,
            recorded: 0,
            ledger_root: None,
            budget: None,
            pending_reads: Vec::new(),
            trials: None,
            checks: None,
        }
    }

    /// Share the per-call consultation cap with decider checks.
    pub fn with_budget(mut self, budget: ConsultBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Write `consulted` records to the ledger under `koto_root`
    /// (`~/.koto`). `None` means there is no home directory: each record
    /// then produces a warning instead of a line.
    pub fn with_ledger_root(mut self, koto_root: Option<PathBuf>) -> Self {
        self.ledger_root = koto_root;
        self
    }

    /// Ask questions on trial under the lock and budget of `trials`, and give
    /// it their records.
    pub fn with_trials(mut self, trials: &'a TrialHolder) -> Self {
        self.trials = Some(trials);
        self
    }

    /// Grade the checks on trial with `evaluator`, under what
    /// [`with_trials`](Self::with_trials) was given.
    pub(crate) fn with_checks(
        mut self,
        evaluator: Option<&'a CliCheckEvaluator<'a>>,
        resolve: Resolve<'a>,
    ) -> Self {
        self.checks = evaluator.map(|e| (e, resolve));
        self
    }

    /// The session header's `session_id` from the last locked re-read;
    /// `None` before any consultation and for headers that predate it.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// How many `decider_consulted` events this port has been told about.
    pub fn recorded_count(&self) -> usize {
        self.recorded
    }

    /// Take `decider.lock` without waiting, or for a question on `trial` the
    /// trials' lock, for which it waits while the trials have time. `None` on
    /// contention or any error: a loser never consults.
    fn try_lock(&self, trial: bool) -> Option<VisitGuard> {
        let dir = self.backend.session_dir(&self.session);
        if trial {
            return self.trials?.lock(&dir).map(VisitGuard::new);
        }
        try_decider_lock(&dir).map(VisitGuard::new)
    }

    /// The budget of calls a question draws from: trials have their own.
    fn budget(&self, trial: bool) -> Option<&ConsultBudget> {
        match trial {
            true => self.trials.map(TrialHolder::budget),
            false => self.budget.as_ref(),
        }
    }

    /// Byte length of the directive and details the opted-out `koto next`
    /// response would carry for this state on this visit: the substituted
    /// directive, the recovery pointer a state with details gets, and the
    /// substituted details unless this window already delivered them.
    fn directive_bytes(
        &self,
        state: &str,
        template_state: &TemplateState,
        events: &[Event],
    ) -> u64 {
        let mut bytes = (self.render)(&template_state.directive).len();
        if !template_state.details.is_empty() {
            bytes += crate::cli::next_types::RECOVERY_POINTER.len();
            let suppressed = instructions_delivered_this_window(events, state) && !self.full;
            if !suppressed {
                bytes += (self.render)(&template_state.details).len();
            }
        }
        bytes as u64
    }

    /// Assemble every declared input, keyed by label, each within its
    /// budget. Sources are closed: a context-store key (with `{{KEY}}`
    /// references substituted) or a template variable or capture. Nothing
    /// else in the session is read.
    ///
    /// Each context input read is pushed onto `reads`, including one that
    /// found the key absent, so it can be logged whether or not assembly
    /// went on to succeed. On trial only this machine's copy is read, so a key
    /// that only a remote store has is absent.
    fn assemble_inputs(
        &self,
        req: &ConsultRequest<'_>,
        events: &[Event],
        reads: &mut Vec<ContextReadRecord>,
    ) -> Result<AssembledInputs, UnavailableInput> {
        let bindings = bindings_from_events(events);
        let mut out = AssembledInputs::new();
        for field in req.fields {
            for input in &field.decider.inputs {
                if out.contains(&input.label) {
                    continue;
                }
                let budget = input.max_bytes as usize;
                // The declared label and the size, never the content.
                let unavailable = |reason, bytes: Option<usize>| UnavailableInput {
                    reason,
                    label: input.label.clone(),
                    bytes: bytes.map(|b| b as u64),
                };
                let content = match &input.source {
                    DeciderInputSource::Context(raw_key) => {
                        let key = (self.render)(raw_key);
                        let fetched = match req.trial {
                            true => self.context_store.get_local(&self.session, &key),
                            false => self.context_store.get(&self.session, &key),
                        };
                        reads.extend(ContextReadRecord::content(&key, fetched.as_deref().ok()));
                        let bytes =
                            fetched.map_err(|_| unavailable(UnavailableReason::Unset, None))?;
                        if bytes.len() > budget {
                            return Err(unavailable(
                                UnavailableReason::OverBudget,
                                Some(bytes.len()),
                            ));
                        }
                        let len = bytes.len();
                        String::from_utf8(bytes)
                            .map_err(|_| unavailable(UnavailableReason::NotText, Some(len)))?
                    }
                    DeciderInputSource::Var(name) => {
                        let value = bindings
                            .get(name)
                            .ok_or_else(|| unavailable(UnavailableReason::Unset, None))?;
                        if value.len() > budget {
                            return Err(unavailable(
                                UnavailableReason::OverBudget,
                                Some(value.len()),
                            ));
                        }
                        value.clone()
                    }
                };
                out.insert(input.label.as_str(), content);
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn consulted(
        &self,
        visit_seq: u64,
        input_sha256: Option<String>,
        latency_ms: u64,
        directive_bytes: u64,
        result: ConsultResult,
        superseded: bool,
        guard: VisitGuard,
    ) -> ConsultReply {
        ConsultReply::Consulted(Box::new(Consultation {
            visit_seq,
            provider: self.decider.provider().to_string(),
            input_sha256,
            latency_ms,
            directive_bytes,
            endpoint_origin: self.endpoint_origin,
            result,
            superseded,
            guard,
        }))
    }

    /// Re-read the local log, as before the call, and say whether the visit
    /// that began at `visit_seq` is still open for `req`'s fields. A log
    /// that can't be read counts as moved on: nothing is applied blind.
    fn still_open(&self, req: &ConsultRequest<'_>, visit_seq: u64) -> bool {
        match self.backend.read_events_local(&self.session) {
            Ok((_, events)) => visit_still_open(&events, req.state, visit_seq, req.fields),
            Err(_) => false,
        }
    }
}

/// SHA-256 (hex) of the assembled inputs, in the order they're sent. Each
/// label and content is length-prefixed, so two different input sets can't
/// produce the same bytes.
pub fn input_sha256(inputs: &[LabelledInput]) -> String {
    let mut h = Sha256::new();
    h.update(b"koto-decider-inputs/v1");
    h.update((inputs.len() as u64).to_be_bytes());
    for input in inputs {
        for part in [&input.label, &input.content] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part.as_bytes());
        }
    }
    hex::encode(h.finalize())
}

/// The declared fields of `accepts` that `consultation` asked about. A state
/// can declare another one that the user's setting left to the agent, and an
/// answer to that one pairs with nothing.
fn asked_fields<'a>(
    accepts: &'a BTreeMap<String, crate::template::types::FieldSchema>,
    consultation: &crate::decider::DeciderConsultation,
) -> Vec<DeclaredField<'a>> {
    let mut fields = crate::decider::declared_fields(accepts);
    fields.retain(|f| consultation.fields.contains_key(f.name));
    fields
}

/// The ledger's `answered` record for evidence the agent just submitted on
/// `state`, or `None` when there's nothing to pair it with.
///
/// `events` is the log before the submission. A record is due when the
/// current visit to `state` holds a `decider_consulted` event whose outcome
/// isn't `applied`, and the submission carries at least one field that
/// consultation asked about. Only those fields go in `values`. Nothing here reads
/// the decider settings: an answer is recorded even when the user has
/// since turned the decider off.
pub fn answered_record(
    session: &str,
    session_id: Option<&str>,
    events: &[Event],
    state: &str,
    accepts: &BTreeMap<String, crate::template::types::FieldSchema>,
    submitted: &serde_json::Map<String, serde_json::Value>,
) -> Option<LedgerRecord> {
    let consultation = prior_consultation(events, state)?;
    if consultation.outcome == ConsultationOutcome::Applied {
        return None;
    }
    let values: BTreeMap<String, serde_json::Value> = asked_fields(accepts, consultation)
        .iter()
        .filter_map(|f| {
            submitted
                .get(f.name)
                .map(|v| (f.name.to_string(), v.clone()))
        })
        .collect();
    if values.is_empty() {
        return None;
    }
    Some(LedgerRecord::answered(
        session,
        session_id,
        state,
        consultation.visit_seq,
        values,
    ))
}

/// The ledger's `directed_exit` record for a `koto next --to` that just left
/// `state` for `target`, or `None` when there's nothing to pair it with.
///
/// `events` is the log before the `directed_transition` was appended. A
/// record is due when the visit being left holds a `decider_consulted`
/// event whose outcome isn't `applied` -- the same visits an `answered`
/// record would pair with -- and the agent hasn't already answered a field
/// it asked about. A visit that was answered and then
/// left with `--to` (the answer matched no transition) is already a paired
/// observation; an exit on top of it isn't an answer withheld. A `--to`
/// naming the state the session is already in isn't one either: it begins a
/// new visit to the same state (a hand-driven lap, which is consulted
/// afresh) rather than choosing a route over the decider's, so it writes
/// nothing. Like [`answered_record`], nothing here reads the decider
/// settings.
pub fn directed_exit_record(
    session: &str,
    session_id: Option<&str>,
    events: &[Event],
    state: &str,
    accepts: Option<&BTreeMap<String, crate::template::types::FieldSchema>>,
    target: &str,
) -> Option<LedgerRecord> {
    if target == state {
        return None;
    }
    let consultation = prior_consultation(events, state)?;
    if consultation.outcome == ConsultationOutcome::Applied {
        return None;
    }
    let declared = accepts
        .map(|a| asked_fields(a, consultation))
        .unwrap_or_default();
    if !visit_still_open(events, state, consultation.visit_seq, &declared) {
        return None;
    }
    Some(LedgerRecord::directed_exit(
        session,
        session_id,
        state,
        consultation.visit_seq,
        target,
    ))
}

impl DeciderPort for CliDeciderPort<'_> {
    fn policy(&self) -> &DeciderPolicy {
        &self.policy
    }

    fn consult(&mut self, req: &ConsultRequest<'_>) -> ConsultReply {
        let trials = self.trials.filter(|_| req.trial);
        let _span = trials.map(|t| t.span(false));
        let Some(guard) = self.try_lock(req.trial) else {
            return ConsultReply::Skipped;
        };
        let Ok((header, events)) = self.backend.read_events_local(&self.session) else {
            return ConsultReply::Skipped;
        };
        self.session_id = Some(header.session_id).filter(|id| !id.is_empty());

        let Some(start) = visit_start_index(&events, req.state) else {
            return ConsultReply::Skipped;
        };
        if prior_consultation(&events, req.state).is_some() {
            return ConsultReply::Skipped;
        }

        let directive_bytes = self.directive_bytes(req.state, req.template_state, &events);

        let mut reads = Vec::new();
        let assembled = self.assemble_inputs(req, &events, &mut reads);
        let read_at = now_iso8601();
        self.pending_reads = reads
            .into_iter()
            .map(|r| HeldRecord {
                payload: r.into_event(READER_DECIDER, req.state, None),
                timestamp: read_at.clone(),
                visit_seq: start.seq,
            })
            .collect();
        let request = match assembled {
            Err(input) => Err(Some(input)),
            Ok(inputs) => build_request(req.fields, inputs.as_map()).map_err(|_| None),
        };
        let request = match request {
            Ok(request) => request,
            Err(input) => {
                return self.consulted(
                    start.seq,
                    None,
                    0,
                    directive_bytes,
                    ConsultResult::InputUnavailable(input),
                    false,
                    guard,
                );
            }
        };
        let sha = input_sha256(&request.inputs);

        // The per-call cap is shared with decider checks of the same kind; a
        // slot is taken only for a request about to be sent.
        if trials.is_some_and(|t| !t.may_call()) {
            return ConsultReply::Skipped;
        }
        if let Some(budget) = self.budget(req.trial) {
            if !budget.try_take() {
                return ConsultReply::Skipped;
            }
        }
        // Queued session records go out before the provider is called, and
        // before the clock starts, so the latency recorded is the
        // provider's alone. A trial doesn't wait for that either.
        if trials.is_none() {
            crate::telemetry::flush();
        }
        let started = Instant::now();
        let answer = match trials {
            Some(t) => self.decider.decide_within(&request, t.time_left()),
            None => self.decider.decide(&request),
        };
        let latency_ms = started.elapsed().as_millis() as u64;
        let result = match answer {
            Ok(response) => ConsultResult::Answered(response),
            Err(e) => ConsultResult::Failed(e),
        };
        // The call ran without the state file locked, so an agent's
        // `koto next --with-data` may have moved the session meanwhile.
        // Still under the lock, look again before anything applies.
        let superseded = !self.still_open(req, start.seq);
        self.consulted(
            start.seq,
            Some(sha),
            latency_ms,
            directive_bytes,
            result,
            superseded,
            guard,
        )
    }

    /// Append the ledger's `consulted` record. The engine calls this right
    /// after the `decider_consulted` append, while the visit's guard (and
    /// so `decider.lock`) is still held. A ledger that can't be written
    /// produces one warning and changes nothing else.
    fn recorded(&mut self, event: &EventPayload) {
        let EventPayload::DeciderConsulted(c) = event else {
            return;
        };
        self.recorded += 1;
        let record = LedgerRecord::consulted(&self.session, self.session_id.as_deref(), c.clone());
        append_or_warn(self.ledger_root.as_deref(), &record);
    }

    fn take_context_reads(&mut self) -> Vec<HeldRecord> {
        std::mem::take(&mut self.pending_reads)
    }

    fn hold_trial(&mut self, records: Vec<HeldRecord>, guard: VisitGuard) {
        if let Some(trials) = self.trials {
            trials.hold(records, self.session_id.clone(), guard);
        }
    }

    fn trial_checks(&mut self, state: &str, question_follows: bool) {
        if let (Some(trials), Some((evaluator, resolve))) = (self.trials, &self.checks) {
            evaluator.grade_trials(state, trials, resolve, question_follows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn li(label: &str, content: &str) -> LabelledInput {
        LabelledInput {
            label: label.to_string(),
            content: content.to_string(),
        }
    }

    #[test]
    fn input_hash_is_stable_and_unambiguous() {
        let a = input_sha256(&[li("plan", "body"), li("item", "x")]);
        assert_eq!(a, input_sha256(&[li("plan", "body"), li("item", "x")]));
        assert_eq!(a.len(), 64);
        assert_ne!(a, input_sha256(&[li("plan", "bod"), li("yitem", "x")]));
        assert_ne!(a, input_sha256(&[li("item", "x"), li("plan", "body")]));
    }

    // -- the port against a real local session ---------------------------

    use crate::config::resolve::{apply_decider_env, resolve_decider};
    use crate::config::DeciderConfig;
    use crate::decider::fake::ScriptedDecider;
    use crate::decider::request::declared_fields;
    use crate::decider::types::{Answer, DeciderError, DecisionRequest, DecisionResponse};
    use crate::engine::types::{Event, EventPayload, StateFileHeader};
    use crate::session::local::LocalBackend;
    use crate::template::types::CompiledTemplate;
    use std::io::Write as _;
    use std::sync::Arc;
    use std::time::Duration;

    struct Shared(Arc<ScriptedDecider>);

    impl Decider for Shared {
        fn provider(&self) -> &str {
            self.0.provider()
        }
        fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, DeciderError> {
            self.0.decide(req)
        }
    }

    const TPL: &str = r#"---
name: port
version: "1.0"
initial_state: review
variables:
  PLAN_DOC:
    description: plan
    default: docs/plan.md
states:
  review:
    accepts:
      verdict:
        type: enum
        values: [proceed, exit]
        required: true
        description: Clear?
        decider:
          stability: stable
          answers:
            proceed: {description: "Yes.", mode: never}
            exit: {description: "No."}
          escape: {value: unclear, description: "Unknown."}
          inputs:
            - {var: PLAN_DOC, label: plan_path}
    transitions:
      - target: done
        when:
          verdict: proceed
      - target: review
        when:
          verdict: exit
  done:
    terminal: true
---

## review

Review {{PLAN_DOC}}.

## done

d
"#;

    fn compiled() -> CompiledTemplate {
        let mut f = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
        f.write_all(TPL.as_bytes()).unwrap();
        crate::template::compile::compile(f.path(), true).unwrap()
    }

    fn header(session_id: &str) -> StateFileHeader {
        StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "wf".to_string(),
            template_hash: "0".repeat(64),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            execution_dir: None,
            session_id: session_id.to_string(),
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
            origin: None,
            template_source_file: None,
        }
    }

    fn event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn session(tmp: &std::path::Path, session_id: &str) -> LocalBackend {
        let backend = LocalBackend::with_base_dir(tmp.to_path_buf());
        backend.create("wf").unwrap();
        let mut vars = std::collections::HashMap::new();
        vars.insert("PLAN_DOC".to_string(), "docs/plan.md".to_string());
        backend
            .init_state_file(
                "wf",
                header(session_id),
                vec![
                    event(
                        1,
                        EventPayload::WorkflowInitialized {
                            template_path: "t.json".to_string(),
                            variables: vars,
                            spawn_entry: None,
                            machine: None,
                        },
                    ),
                    event(
                        2,
                        EventPayload::Transitioned {
                            from: None,
                            to: "review".to_string(),
                            condition_type: "auto".to_string(),
                            skip_if_matched: None,
                            context_assignments: None,
                            vars_matched: None,
                        },
                    ),
                ],
            )
            .unwrap();
        backend
    }

    fn answer() -> DecisionResponse {
        let mut answers = BTreeMap::new();
        answers.insert(
            "verdict".to_string(),
            Answer::Choice {
                probabilities: [
                    ("proceed".to_string(), 0.95),
                    ("exit".to_string(), 0.03),
                    ("unclear".to_string(), 0.02),
                ]
                .into_iter()
                .collect(),
                provider_confidence: None,
            },
        );
        DecisionResponse {
            model: "m".to_string(),
            answers,
            usage: None,
        }
    }

    /// Settings with a key and no endpoint: the endpoint is the default.
    fn default_endpoint_settings() -> crate::config::resolve::DeciderSettings {
        let mut cfg = DeciderConfig::default();
        apply_decider_env(&mut cfg, |k| match k {
            "KOTO_CLASSIFIER_STABILITY" => Some("stable".to_string()),
            "KOTO_DECIDER_API_KEY" => Some("k".to_string()),
            _ => None,
        });
        resolve_decider(&cfg).0
    }

    fn port<'a>(backend: &'a LocalBackend, decider: &Arc<ScriptedDecider>) -> CliDeciderPort<'a> {
        let settings = default_endpoint_settings();
        CliDeciderPort::new(
            backend,
            backend,
            "wf",
            Box::new(Shared(Arc::clone(decider))),
            DeciderPolicy::from_settings(&settings),
            settings.endpoint_origin(),
            Box::new(|s: &str| s.to_string()),
            false,
        )
    }

    fn consult(p: &mut CliDeciderPort<'_>, tpl: &CompiledTemplate) -> ConsultReply {
        consult_as(p, tpl, false)
    }

    fn consult_as(p: &mut CliDeciderPort<'_>, tpl: &CompiledTemplate, trial: bool) -> ConsultReply {
        let ts = &tpl.states["review"];
        let fields = declared_fields(ts.accepts.as_ref().unwrap());
        p.consult(&ConsultRequest {
            state: "review",
            template_state: ts,
            fields: &fields,
            trial,
        })
    }

    /// A provider that notes how many records the sink had received when
    /// it was called, then answers.
    #[cfg(unix)]
    struct Watching {
        sink: Arc<crate::telemetry::sink_fixture::SinkFixture>,
        seen: Arc<std::sync::Mutex<Vec<usize>>>,
    }

    #[cfg(unix)]
    impl Decider for Watching {
        fn provider(&self) -> &str {
            "test"
        }

        fn decide(
            &self,
            _req: &DecisionRequest,
        ) -> Result<DecisionResponse, crate::decider::types::DeciderError> {
            self.seen.lock().unwrap().push(self.sink.received());
            Ok(answer())
        }
    }

    /// A limit no trial here gets to.
    const HUNG: Duration = Duration::from_secs(60);

    /// Flush point: a consultation sends what is queued before the
    /// provider is called. One on trial doesn't.
    #[cfg(unix)]
    #[test]
    fn decider_flush_precedes_provider_call() {
        // The sink goes in after the session exists, so nothing the setup
        // journals is queued.
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "sess-uuid-1");
        let sink = Arc::new(crate::telemetry::sink_fixture::SinkFixture::new());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let tpl = compiled();
        let settings = default_endpoint_settings();
        let trials = TrialHolder::new(None, HUNG);
        let mut p = CliDeciderPort::new(
            &backend,
            &backend,
            "wf",
            Box::new(Watching {
                sink: Arc::clone(&sink),
                seen: Arc::clone(&seen),
            }),
            DeciderPolicy::from_settings(&settings),
            settings.endpoint_origin(),
            Box::new(|s: &str| s.to_string()),
            false,
        )
        .with_trials(&trials);
        sink.queue(3);
        for trial in [true, false] {
            let reply = consult_as(&mut p, &tpl, trial);
            assert!(matches!(reply, ConsultReply::Consulted(_)));
        }
        assert_eq!(*seen.lock().unwrap(), vec![0, 3]);
    }

    #[test]
    fn consults_a_fresh_visit_and_keeps_the_session_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "sess-uuid-1");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        decider.push_answer(answer());
        let mut p = port(&backend, &decider);
        assert_eq!(p.session_id(), None);
        let ConsultReply::Consulted(c) = consult(&mut p, &tpl) else {
            panic!("expected a consultation");
        };
        assert_eq!(c.visit_seq, 2);
        assert_eq!(c.provider, "fake");
        assert_eq!(c.endpoint_origin, SettingOrigin::Default);
        assert_eq!(c.input_sha256.as_ref().map(String::len), Some(64));
        assert_eq!(c.directive_bytes, "Review {{PLAN_DOC}}.".len() as u64);
        assert!(matches!(c.result, ConsultResult::Answered(_)));
        assert_eq!(p.session_id(), Some("sess-uuid-1"));
        assert!(tmp.path().join("wf").join(DECIDER_LOCK_FILE).exists());
        let sent = decider.requests();
        assert_eq!(sent[0].inputs, vec![li("plan_path", "docs/plan.md")]);
    }

    /// [`TPL`] with its one input replaced by `input`, and a gate on
    /// `notes.md`, which a context input must have. The port is called
    /// directly, so the gate never runs.
    fn compiled_with_input(input: &str) -> CompiledTemplate {
        let src = TPL
            .replace("- {var: PLAN_DOC, label: plan_path}", input)
            .replace(
                "  review:\n    accepts:",
                "  review:\n    gates:\n      notes:\n        type: context-exists\n        key: notes.md\n    accepts:",
            );
        assert!(src.contains(input) && src.contains("key: notes.md"));
        let mut f = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
        f.write_all(src.as_bytes()).unwrap();
        // Not strict: the gate routes nothing.
        crate::template::compile::compile(f.path(), false).unwrap()
    }

    /// The input that stopped a consultation of `tpl`, after `setup` has
    /// had the session; asserts nothing reached the decider.
    fn unavailable(
        tpl: &CompiledTemplate,
        setup: impl FnOnce(&LocalBackend),
    ) -> Option<UnavailableInput> {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "sess-uuid-1");
        setup(&backend);
        let decider = Arc::new(ScriptedDecider::new());
        let mut p = port(&backend, &decider);
        let ConsultReply::Consulted(c) = consult(&mut p, tpl) else {
            panic!("expected a consultation");
        };
        assert!(decider.requests().is_empty());
        match c.result {
            ConsultResult::InputUnavailable(input) => input,
            other => panic!("expected input_unavailable, got {:?}", other),
        }
    }

    #[test]
    fn an_unset_context_input_names_its_label_and_no_size() {
        let tpl = compiled_with_input("- {context: notes.md, label: notes}");
        let input = unavailable(&tpl, |_| {});
        assert_eq!(
            input,
            Some(UnavailableInput {
                reason: UnavailableReason::Unset,
                label: "notes".to_string(),
                bytes: None,
            })
        );
    }

    #[test]
    fn an_input_over_its_budget_names_its_label_and_size() {
        // PLAN_DOC is `docs/plan.md`, 12 bytes, against a budget of 4.
        let tpl = compiled_with_input("- {var: PLAN_DOC, label: plan_path, max_bytes: 4}");
        let input = unavailable(&tpl, |_| {});
        assert_eq!(
            input,
            Some(UnavailableInput {
                reason: UnavailableReason::OverBudget,
                label: "plan_path".to_string(),
                bytes: Some(12),
            })
        );
        let tpl = compiled_with_input("- {context: notes.md, label: notes, max_bytes: 4}");
        let input = unavailable(&tpl, |b| b.add("wf", "notes.md", b"twelve bytes").unwrap());
        assert_eq!(
            input,
            Some(UnavailableInput {
                reason: UnavailableReason::OverBudget,
                label: "notes".to_string(),
                bytes: Some(12),
            })
        );
    }

    #[test]
    fn a_context_input_that_is_not_text_names_its_label_and_size() {
        let tpl = compiled_with_input("- {context: notes.md, label: notes}");
        let input = unavailable(&tpl, |b| {
            b.add("wf", "notes.md", &[0xff, 0xfe, 0x00]).unwrap()
        });
        assert_eq!(
            input,
            Some(UnavailableInput {
                reason: UnavailableReason::NotText,
                label: "notes".to_string(),
                bytes: Some(3),
            })
        );
    }

    #[test]
    fn an_empty_header_session_id_is_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        decider.push_answer(answer());
        let mut p = port(&backend, &decider);
        assert!(matches!(consult(&mut p, &tpl), ConsultReply::Consulted(_)));
        assert_eq!(p.session_id(), None);
    }

    #[test]
    fn a_held_lock_skips_without_waiting_or_calling() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "s");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        decider.push_answer(answer());
        let mut winner = port(&backend, &decider);
        let held = consult(&mut winner, &tpl);
        assert!(matches!(held, ConsultReply::Consulted(_)));

        let mut loser = port(&backend, &decider);
        let started = Instant::now();
        assert!(matches!(consult(&mut loser, &tpl), ConsultReply::Skipped));
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        assert_eq!(decider.calls(), 1);
        drop(held);
    }

    /// Neither kind of question finds the other's lock or budget in its way.
    #[cfg(unix)]
    #[test]
    fn a_question_on_trial_shares_no_lock_and_no_call_with_a_stable_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "s");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        for _ in 0..4 {
            decider.push_answer(answer());
        }
        let asked = |reply: &ConsultReply| matches!(reply, ConsultReply::Consulted(_));
        // With no time a taken lock is tried once.
        let limits = [HUNG, Duration::ZERO, HUNG];
        let [mine, others, later] = limits.map(|limit| TrialHolder::new(None, limit));
        let calls = ConsultBudget::new();
        let mut p = port(&backend, &decider)
            .with_budget(calls.clone())
            .with_trials(&mine);
        let mut other = port(&backend, &decider).with_trials(&others);

        // Each kind is asked while the other's lock is held.
        let on_trial = consult_as(&mut p, &tpl, true);
        assert!(asked(&on_trial));
        assert_eq!((mine.budget().used(), calls.used()), (1, 0));
        let stable = consult(&mut other, &tpl);
        assert!(asked(&stable), "a trial holds only its own lock");
        assert!(!asked(&consult_as(&mut other, &tpl, true)), "taken");
        assert_eq!(others.budget().used(), 0);
        drop(on_trial);
        let mut other = port(&backend, &decider).with_trials(&later);
        let on_trial = consult_as(&mut other, &tpl, true);
        assert!(asked(&on_trial), "beside a stable use's lock");
        drop((on_trial, stable));

        // One kind's budget is spent, and only the other is asked.
        while mine.budget().try_take() {}
        assert!(!asked(&consult_as(&mut p, &tpl, true)));
        // A process another test starts can share the lock just dropped until
        // its program runs. A question that finds it taken costs no call.
        let since = std::time::Instant::now();
        while !asked(&consult(&mut p, &tpl)) {
            let waited = since.elapsed();
            assert!(waited < Duration::from_secs(1), "not asked in {waited:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(calls.used(), 1);
        while calls.try_take() {}
        assert!(!asked(&consult(&mut p, &tpl)));
        assert_eq!(decider.calls(), 4);
    }

    #[test]
    fn consults_while_the_state_file_lock_is_held() {
        // `handle_next` holds `_batch_lock` on the state file during a tick
        // that starts on a batch-scoped state. The port never touches it.
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "s");
        let _batch_lock = backend.lock_state_file("wf").unwrap();
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        decider.push_answer(answer());
        let mut p = port(&backend, &decider);
        assert!(matches!(consult(&mut p, &tpl), ConsultReply::Consulted(_)));
    }

    #[test]
    fn a_prior_consultation_or_a_departed_state_skips() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "s");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        backend
            .append_event(
                "wf",
                &EventPayload::DeciderConsulted(crate::decider::DeciderConsultation {
                    state: "review".to_string(),
                    visit_seq: 2,
                    provider: "fake".to_string(),
                    model: "m".to_string(),
                    input_sha256: None,
                    outcome: crate::decider::ConsultationOutcome::Applied,
                    error_class: None,
                    latency_ms: 0,
                    directive_bytes: 0,
                    endpoint_origin: SettingOrigin::Default,
                    fields: BTreeMap::new(),
                    input_tokens: None,
                    output_tokens: None,
                    unread_usage_attempts: 0,
                    reason: None,
                    input_label: None,
                    input_bytes: None,
                }),
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        let mut p = port(&backend, &decider);
        assert!(matches!(consult(&mut p, &tpl), ConsultReply::Skipped));

        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "s");
        backend
            .append_event(
                "wf",
                &EventPayload::Transitioned {
                    from: Some("review".to_string()),
                    to: "done".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        let mut p = port(&backend, &decider);
        assert!(matches!(consult(&mut p, &tpl), ConsultReply::Skipped));
        assert_eq!(decider.calls(), 0);
    }

    /// A decider that, while "in flight", appends `moves` to the session
    /// log the way a concurrent `koto next --with-data` would, then answers.
    struct MovesDuringCall {
        backend: LocalBackend,
        moves: Vec<EventPayload>,
    }

    impl Decider for MovesDuringCall {
        fn provider(&self) -> &str {
            "fake"
        }
        fn decide(&self, _req: &DecisionRequest) -> Result<DecisionResponse, DeciderError> {
            for m in &self.moves {
                self.backend
                    .append_event("wf", m, "2026-01-01T00:00:05Z")
                    .unwrap();
            }
            Ok(answer())
        }
    }

    fn moving_port<'a>(
        backend: &'a LocalBackend,
        tmp: &std::path::Path,
        moves: Vec<EventPayload>,
    ) -> CliDeciderPort<'a> {
        let settings = default_endpoint_settings();
        CliDeciderPort::new(
            backend,
            backend,
            "wf",
            Box::new(MovesDuringCall {
                backend: LocalBackend::with_base_dir(tmp.to_path_buf()),
                moves,
            }),
            DeciderPolicy::from_settings(&settings),
            settings.endpoint_origin(),
            Box::new(|s: &str| s.to_string()),
            false,
        )
    }

    #[test]
    fn a_visit_that_moves_during_the_call_is_superseded() {
        let agent_evidence = |field: &str| EventPayload::EvidenceSubmitted {
            state: "review".to_string(),
            fields: [(field.to_string(), serde_json::json!("exit"))]
                .into_iter()
                .collect(),
            submitter_cwd: None,
            source: None,
            exported_fields: None,
        };
        let left = EventPayload::Transitioned {
            from: Some("review".to_string()),
            to: "done".to_string(),
            condition_type: "auto".to_string(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        };
        let cases: Vec<(&str, Vec<EventPayload>, bool)> = vec![
            ("nothing moved", vec![], false),
            ("undeclared evidence", vec![agent_evidence("notes")], false),
            ("declared evidence", vec![agent_evidence("verdict")], true),
            (
                "evidence and a transition",
                vec![agent_evidence("verdict"), left.clone()],
                true,
            ),
            ("left the state", vec![left], true),
        ];
        let tpl = compiled();
        for (name, moves, want) in cases {
            let tmp = tempfile::TempDir::new().unwrap();
            let backend = session(tmp.path(), "s");
            let mut p = moving_port(&backend, tmp.path(), moves);
            let ConsultReply::Consulted(c) = consult(&mut p, &tpl) else {
                panic!("{}: expected a consultation", name);
            };
            assert_eq!(c.superseded, want, "{}", name);
            assert_eq!(c.visit_seq, 2, "{}", name);
            assert!(matches!(c.result, ConsultResult::Answered(_)), "{}", name);
            // The lock is still held by the returned guard.
            let decider = Arc::new(ScriptedDecider::new());
            let mut other = port(&backend, &decider);
            assert!(matches!(consult(&mut other, &tpl), ConsultReply::Skipped));
        }
    }

    fn consultation_at(
        visit_seq: u64,
        outcome: crate::decider::ConsultationOutcome,
    ) -> EventPayload {
        EventPayload::DeciderConsulted(crate::decider::DeciderConsultation {
            state: "review".to_string(),
            visit_seq,
            provider: "fake".to_string(),
            model: "m".to_string(),
            input_sha256: None,
            outcome,
            error_class: None,
            latency_ms: 0,
            directive_bytes: 0,
            endpoint_origin: SettingOrigin::Default,
            fields: [(
                "verdict".to_string(),
                crate::decider::FieldConsultation::unevaluated("h".to_string(), BTreeMap::new()),
            )]
            .into(),
            input_tokens: None,
            output_tokens: None,
            unread_usage_attempts: 0,
            reason: None,
            input_label: None,
            input_bytes: None,
        })
    }

    #[test]
    fn recorded_appends_one_consulted_line_with_the_session_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        let backend = session(tmp.path(), "sess-uuid-9");
        let tpl = compiled();
        let decider = Arc::new(ScriptedDecider::new());
        decider.push_answer(answer());
        let root = tmp.path().join("home").join(".koto");
        let mut p = port(&backend, &decider).with_ledger_root(Some(root.clone()));
        let _held = consult(&mut p, &tpl);
        let ev = consultation_at(2, crate::decider::ConsultationOutcome::NotApplied);
        p.recorded(&ev);
        // Anything else the engine reports is not a consultation.
        p.recorded(&EventPayload::ContextRemoved {
            key: "k".to_string(),
            writer: None,
        });
        let body = std::fs::read_to_string(crate::decider::ledger::ledger_path(&root)).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 1);
        let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["kind"], "consulted");
        assert_eq!(v["session"], "wf");
        assert_eq!(v["session_id"], "sess-uuid-9");
        assert_eq!(v["visit_seq"], 2);
        assert_eq!(p.recorded_count(), 1);
    }

    #[test]
    fn answered_record_needs_an_unapplied_consultation_and_a_declared_field() {
        let tpl = compiled();
        let accepts = tpl.states["review"].accepts.clone().unwrap();
        let entry = |seq| {
            event(
                seq,
                EventPayload::Transitioned {
                    from: None,
                    to: "review".to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            )
        };
        let submitted: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"verdict": "exit"}"#).unwrap();
        let undeclared: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"notes": "x"}"#).unwrap();

        // No consultation on the visit.
        let events = vec![entry(1)];
        assert!(
            answered_record("wf", Some("u"), &events, "review", &accepts, &submitted).is_none()
        );

        // Applied.
        let events = vec![
            entry(1),
            event(
                2,
                consultation_at(1, crate::decider::ConsultationOutcome::Applied),
            ),
        ];
        assert!(
            answered_record("wf", Some("u"), &events, "review", &accepts, &submitted).is_none()
        );

        // A consultation from an earlier visit doesn't count.
        let events = vec![
            entry(1),
            event(
                2,
                consultation_at(1, crate::decider::ConsultationOutcome::NotApplied),
            ),
            entry(3),
        ];
        assert!(
            answered_record("wf", Some("u"), &events, "review", &accepts, &submitted).is_none()
        );

        // Not applied, but nothing declared was submitted.
        let events = vec![
            entry(1),
            event(
                2,
                consultation_at(1, crate::decider::ConsultationOutcome::Error),
            ),
        ];
        assert!(
            answered_record("wf", Some("u"), &events, "review", &accepts, &undeclared).is_none()
        );

        // Not applied and declared: one record with only declared values.
        let mut both = submitted.clone();
        both.insert("notes".to_string(), serde_json::json!("free text"));
        let rec = answered_record("wf", Some(""), &events, "review", &accepts, &both).unwrap();
        let v = serde_json::to_value(&rec).unwrap();
        assert_eq!(v["kind"], "answered");
        assert_eq!(v["visit_seq"], 1);
        assert_eq!(v["values"], serde_json::json!({"verdict": "exit"}));
        assert!(v["session_id"].is_null());

        // A declared field the consultation didn't ask about: the user's
        // setting left it to the agent, so its answer pairs with nothing.
        let EventPayload::DeciderConsulted(mut c) =
            consultation_at(1, crate::decider::ConsultationOutcome::NotApplied)
        else {
            unreachable!()
        };
        let asked = c.fields.remove("verdict").unwrap();
        c.fields.insert("size".to_string(), asked);
        let events = vec![entry(1), event(2, EventPayload::DeciderConsulted(c))];
        assert!(
            answered_record("wf", Some("u"), &events, "review", &accepts, &submitted).is_none()
        );
    }
}
