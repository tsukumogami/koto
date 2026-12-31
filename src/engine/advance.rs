// Auto-advancement engine: transition resolution and advancement loop.
//
// Implemented for Issue #49.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::action::FailureKind;
use crate::engine::decider::{consult_at_stop, DeciderPort, StopContext, StopOutcome};
use crate::engine::persistence::{delivery_window, derive_overrides};
use crate::engine::substitute::{GateRefusal, VariableOverlay};
use crate::engine::types::{
    now_iso8601, CheckEventFields, Event, EventPayload, LoggedStreams, RuleCount, RuleCounts,
    LOG_RULE_COUNTS_CAP, LOG_STREAM_MAX_BYTES,
};
use crate::engine::value_check::ValueRefusal;
use crate::findings::{
    build_failure, fill_effect_landed, CheckOutput, Finding, FindingLevel, GateFailure,
    LOG_FINDINGS_CAP,
};
use crate::gate::{GateOutcome, StructuredGateResult};
use crate::session::context_log::{append_best_effort, READER_GATE};
use crate::template::types::{
    is_is_set_matcher, is_present_matcher, vars_value_matcher, ActionDecl, CompiledTemplate,
    TemplateState, ACTION_CONDITION_NAME, EVIDENCE_NAMESPACE, GATES_EVIDENCE_NAMESPACE,
    VARS_PREFIX,
};

/// Maximum number of transitions per invocation. Defense-in-depth against
/// template bugs with hundreds of linearly chaining states.
const MAX_CHAIN_LENGTH: usize = 100;

/// Result of resolving which transition to take from a state.
#[derive(Debug, Clone, PartialEq)]
pub enum TransitionResolution {
    /// Exactly one transition matched; advance to the target state.
    Resolved(String),
    /// Conditional transitions exist but none matched the current evidence.
    NeedsEvidence,
    /// Multiple conditional transitions matched (template bug at runtime).
    Ambiguous(Vec<String>),
    /// The state has no transitions at all (dead-end, not terminal).
    NoTransitions,
}

/// Which part of a `default_action` a refusal names.
///
/// `command` and `working_dir` both carry `{{KEY}}` references and both are
/// validated against the same reference set at compile time, so an author reads
/// them as behaving alike. They do, and this is what lets the stop say which of
/// the two it was without the operator having to guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionField {
    Command,
    WorkingDir,
}

impl ActionField {
    /// The field's name as an author writes it in a template.
    pub fn as_str(self) -> &'static str {
        match self {
            ActionField::Command => "command",
            ActionField::WorkingDir => "working_dir",
        }
    }
}

/// Result of executing a default action.
#[derive(Debug, Clone)]
pub enum ActionResult {
    /// Action executed successfully. `command` is the substituted string that
    /// actually ran, carried for the same reason [`Failed`](Self::Failed)
    /// carries it: a capture taken from this output can still fail, and the
    /// report has to name what ran rather than what the template declared.
    Executed {
        command: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
        truncated: bool,
        /// The findings the command printed and its captured streams.
        check: CheckOutput,
        /// Wall-clock run time of the command (the whole polling loop for a
        /// polling action), in milliseconds.
        duration_ms: u64,
    },
    /// Action was skipped (override evidence existed).
    Skipped,
    /// Action executed but requires user confirmation before continuing.
    RequiresConfirmation {
        command: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
        truncated: bool,
        /// The findings the command printed and its captured streams.
        check: CheckOutput,
        /// Wall-clock run time of the command (the whole polling loop for a
        /// polling action), in milliseconds.
        duration_ms: u64,
    },
    /// The action did not run, because a `{{KEY}}` in it names a capture no
    /// state has delivered on this run.
    ///
    /// Distinct from [`Failed`](Self::Failed) because nothing was spawned:
    /// there is no exit code, no output, and no `DefaultActionExecuted` event
    /// to append. The caller turns this into the same typed run-time stop a
    /// directive reading an undelivered name already gets, rather than into an
    /// `__action__` failure -- the author's `fallback` prose describes a
    /// command that ran and failed, and an `__action__` condition is routable,
    /// so a template could carry the run past the defect with the value still
    /// unset (Issue #221).
    Refused {
        field: ActionField,
        key: String,
        producer: String,
    },
    /// The action did not run, because a `{{KEY}}` in one of this state's gate
    /// fields names a capture no state has delivered on this run.
    ///
    /// A polling action's gates are substituted before its command is spawned,
    /// so the refusal is raised on the way into the action rather than out of
    /// it. It is a separate variant from [`Refused`](Self::Refused) because
    /// [`ActionField`] means "a field of a `default_action`" and the renderer
    /// for that variant writes a sentence about one; a gate refusal arriving
    /// there would describe an action for a defect in a gate (Issue #225).
    GateRefused {
        gate: String,
        field: &'static str,
        key: String,
        producer: String,
    },
    /// The action did not run, because a command of this state, its own or a
    /// gate's, can't run with a variable's value
    /// ([`crate::engine::value_check`]).
    ValueRefused(ValueRefusal),
    /// The action did not succeed. `command` is the substituted string that
    /// actually ran, so the response reports what happened rather than what
    /// the template declared.
    Failed {
        command: String,
        failure_kind: FailureKind,
        exit_code: i32,
        stdout: String,
        stderr: String,
        truncated: bool,
        /// The findings the command printed and its captured streams, for
        /// the condition's `failure`.
        check: CheckOutput,
        /// Wall-clock run time of the command, in milliseconds.
        duration_ms: u64,
        /// Whether a command was spawned. A `working_dir` rejection spawns
        /// nothing: it appends no `default_action_executed` and is no
        /// attempt.
        spawned: bool,
    },
    /// The action did not run, because its host pool held it back: the
    /// session is queued for a slot (DESIGN-host-resource-pools.md
    /// Decision 3), or the pool can't be used. The map holds the one
    /// reserved `__pool__` condition the tick stops on.
    ///
    /// The loop stops here before the state's gates, as for a failed
    /// action, and keeps the transitions the tick already made (PRD R17).
    /// Nothing ran, so nothing is appended and no attempt is counted.
    ///
    /// A background action whose run is still going stops here too, with a
    /// temporal `__action__` condition (status `running`): its gates judge
    /// work that hasn't finished.
    PoolBlocked(BTreeMap<String, StructuredGateResult>),
    /// `result`, with `events` to append before the loop handles it.
    ///
    /// A background action's tick records what it did to the pool and the
    /// run (`pool_acquired`, `background_started`, `background_finished`,
    /// `pool_released`) in the session log; the closure can't append, so it
    /// hands them here, and the loop appends them in order before it acts
    /// on `result`, so they land before the action's own record.
    WithEvents {
        events: Vec<EventPayload>,
        result: Box<ActionResult>,
    },
}

/// Build the synthetic condition map a failed action stops on.
///
/// The failure routes through `StopReason::GateBlocked` under the reserved
/// name `__action__` (DESIGN-koto-runs-commands.md Decision 3), which is why
/// no eighth `NextResponse` variant exists. `exit_code` is present only for a
/// non-zero exit: for a spawn failure, a timeout, or a wait error the runner
/// never obtained a status, and reporting the synthetic `-1` would be the
/// conflation `failure_kind` exists to end.
#[allow(clippy::too_many_arguments)]
fn action_failure_conditions(
    state: &str,
    command: &str,
    failure_kind: FailureKind,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    truncated: bool,
    check: CheckOutput,
) -> BTreeMap<String, StructuredGateResult> {
    // The outcome only sets the condition's `status` string. `failure_kind`
    // in the payload is the discriminator agents route on; this keeps the
    // status column honest for a reader skimming the list.
    let outcome = match failure_kind {
        FailureKind::NonzeroExit => GateOutcome::Failed,
        FailureKind::TimedOut => GateOutcome::TimedOut,
        FailureKind::SpawnFailed | FailureKind::WaitFailed | FailureKind::Lost => {
            GateOutcome::Error
        }
    };
    let markers = check.markers.clone();
    with_markers(
        action_condition(
            state,
            command,
            failure_kind.as_str(),
            outcome,
            (failure_kind == FailureKind::NonzeroExit).then_some(exit_code),
            stdout,
            stderr,
            truncated,
            None,
            build_failure(
                ACTION_CONDITION_NAME,
                Some(check),
                &crate::gate::command_outcome_sentence(failure_kind, exit_code),
            ),
        ),
        markers,
    )
}

/// `conditions` with `markers` on its `__action__` condition: the telemetry
/// markers the action's command printed, which `build_failure` doesn't
/// carry.
fn with_markers(
    mut conditions: BTreeMap<String, StructuredGateResult>,
    markers: crate::findings::CheckMarkers,
) -> BTreeMap<String, StructuredGateResult> {
    if let Some(result) = conditions.get_mut(ACTION_CONDITION_NAME) {
        result.markers = markers;
    }
    conditions
}

/// Build the `__action__` condition map for a capture that could not be
/// delivered.
///
/// A failed capture is an action failure, not a skip: the command's output is
/// never silently dropped, and an author's `fallback` prose is delivered for
/// every reason the step did not work (DESIGN-koto-runs-commands.md, "Capture
/// delivery and its three failure cases"). The command itself exited zero, so
/// no `exit_code` is reported -- there is no failing status to report, and
/// `capture_error` says what actually went wrong.
fn capture_failure_conditions(
    state: &str,
    command: &str,
    stdout: &str,
    stderr: &str,
    truncated: bool,
    error: &CaptureError,
    check: CheckOutput,
) -> BTreeMap<String, StructuredGateResult> {
    let sentence = format!(
        "command exited 0 but its output could not be delivered as {}",
        error.key()
    );
    let markers = check.markers.clone();
    with_markers(
        action_condition(
            state,
            command,
            CAPTURE_FAILED_KIND,
            GateOutcome::Failed,
            None,
            stdout,
            stderr,
            truncated,
            Some(error.to_json()),
            build_failure(ACTION_CONDITION_NAME, Some(check), &sentence),
        ),
        markers,
    )
}

/// Assemble one `__action__` condition. Both action-failure shapes go through
/// here so the payload's field set cannot drift between them.
#[allow(clippy::too_many_arguments)]
fn action_condition(
    state: &str,
    command: &str,
    failure_kind: &str,
    outcome: GateOutcome,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    truncated: bool,
    capture_error: Option<serde_json::Value>,
    (findings, failure): (Vec<Finding>, GateFailure),
) -> BTreeMap<String, StructuredGateResult> {
    let mut output = serde_json::Map::new();
    output.insert("state".to_string(), serde_json::json!(state));
    output.insert("command".to_string(), serde_json::json!(command));
    output.insert("failure_kind".to_string(), serde_json::json!(failure_kind));
    if let Some(code) = exit_code {
        output.insert("exit_code".to_string(), serde_json::json!(code));
    }
    output.insert("stdout".to_string(), serde_json::json!(stdout));
    output.insert("stderr".to_string(), serde_json::json!(stderr));
    output.insert("truncated".to_string(), serde_json::json!(truncated));
    if let Some(error) = capture_error {
        output.insert("capture_error".to_string(), error);
    }

    // A failed action landed nothing: its command failed, or its output
    // could not be delivered. Evidence can't have landed either, since
    // evidence on the state skips the action.
    let mut result = StructuredGateResult {
        outcome,
        output: serde_json::Value::Object(output),
        failure: Some(failure),
        findings,
        duration_ms: None,
        context_reads: Vec::new(),
        poll: None,
        decider_checks: Vec::new(),
        decider_fallbacks: Vec::new(),
        markers: Default::default(),
    };
    fill_effect_landed(result.all_findings_mut(), false);

    let mut map = BTreeMap::new();
    map.insert(ACTION_CONDITION_NAME.to_string(), result);
    map
}

/// Largest captured value the engine will deliver, in bytes.
///
/// Deliberately far below the 64KB response bound: a capture is a token that
/// lands in prose and possibly in a shell word, and the value allowlist
/// already rules out newlines, so anything approaching this bound is a
/// template mistake rather than a value worth carrying.
pub const MAX_CAPTURE_BYTES: usize = 4096;

/// The `failure_kind` a capture failure reports.
///
/// It is a wire string rather than a [`FailureKind`] variant because the
/// runner can never produce it: the command ran and exited zero, and only
/// delivery failed.
const CAPTURE_FAILED_KIND: &str = "capture_failed";

/// Why a capture could not be delivered.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureError {
    /// The command wrote nothing, or nothing but whitespace.
    Empty { key: String },
    /// The trimmed output holds a redaction marker: the command printed a
    /// known credential, which koto replaced before anything read it, or
    /// printed marker-shaped text itself (`[REDACTED:FOO]`). `source` is the
    /// name inside the first marker: where the credential came from, or
    /// whatever the command wrote there. Never a credential's value.
    Redacted { key: String, source: String },
    /// The trimmed output is larger than [`MAX_CAPTURE_BYTES`].
    TooLarge { key: String, bytes: usize },
    /// The trimmed output holds a character the variable allowlist forbids --
    /// a newline among them, which is why a multi-line capture is not
    /// representable and trimming is mandatory rather than a courtesy.
    /// `position` is the 0-based character index of the first such character.
    DisallowedCharacter {
        key: String,
        position: usize,
        character: String,
    },
}

impl CaptureError {
    /// The capture name the failure is about.
    fn key(&self) -> &str {
        match self {
            CaptureError::Empty { key }
            | CaptureError::Redacted { key, .. }
            | CaptureError::TooLarge { key, .. }
            | CaptureError::DisallowedCharacter { key, .. } => key,
        }
    }

    /// The `capture_error` object carried in the `__action__` payload. `case`
    /// is the discriminator; the remaining fields are what an author needs to
    /// find the offending output.
    fn to_json(&self) -> serde_json::Value {
        match self {
            CaptureError::Empty { key } => serde_json::json!({
                "key": key,
                "case": "empty",
            }),
            CaptureError::Redacted { key, source } => serde_json::json!({
                "key": key,
                "case": "redacted",
                "source": source,
            }),
            CaptureError::TooLarge { key, bytes } => serde_json::json!({
                "key": key,
                "case": "too_large",
                "bytes": bytes,
                "limit": MAX_CAPTURE_BYTES,
            }),
            CaptureError::DisallowedCharacter {
                key,
                position,
                character,
            } => serde_json::json!({
                "key": key,
                "case": "disallowed_character",
                "position": position,
                "character": character,
            }),
        }
    }
}

/// Prepare a command's stdout for delivery under `key`.
///
/// The order is fixed (DESIGN-koto-runs-commands.md, "Capture delivery and its
/// three failure cases", which this change extends to four): trim, reject
/// empty, reject a value holding a
/// redaction marker (DESIGN-koto-failure-reporting.md, Decision 5), reject
/// oversize, then run the value through the same `validate_value` allowlist
/// every declared variable passes. The marker check comes before the size and
/// allowlist checks, both of which a marker would also fail, so the refusal
/// names what actually happened. Reusing that function rather than restating the character set means
/// a future widening is a single reviewed change both paths inherit.
pub fn prepare_capture(key: &str, stdout: &str) -> Result<String, CaptureError> {
    let value = stdout.trim();
    if value.is_empty() {
        return Err(CaptureError::Empty {
            key: key.to_string(),
        });
    }
    if let Some(source) = crate::redact::first_marker_source(value) {
        return Err(CaptureError::Redacted {
            key: key.to_string(),
            source: source.to_string(),
        });
    }
    if value.len() > MAX_CAPTURE_BYTES {
        return Err(CaptureError::TooLarge {
            key: key.to_string(),
            bytes: value.len(),
        });
    }
    if crate::engine::substitute::validate_value(key, value).is_err() {
        // Locate the offending character by asking the same allowlist about
        // one character at a time, rather than restating the character set
        // here. The scan stops at the first rejection and only runs on the
        // failure path, where a bounded value has already been read.
        let (position, character) = value
            .chars()
            .enumerate()
            .find(|(_, c)| crate::engine::substitute::validate_value(key, &c.to_string()).is_err())
            .map(|(i, c)| (i, c.to_string()))
            .unwrap_or((0, String::new()));
        return Err(CaptureError::DisallowedCharacter {
            key: key.to_string(),
            position,
            character,
        });
    }
    Ok(value.to_string())
}

/// What a `default_action` run left for its `default_action_executed`
/// event: the substituted command, its exit code, the leading 64 KiB of
/// each redacted stream (with the truncation note), and its run time.
struct ActionRun<'a> {
    state: &'a str,
    command: &'a str,
    exit_code: i32,
    stdout: &'a str,
    stderr: &'a str,
    truncated: bool,
    duration_ms: u64,
}

/// The `default_action_executed` event for `run`, carrying `result`'s
/// findings and rule counts under the check name `__action__`.
fn action_event(
    run: &ActionRun<'_>,
    result: &StructuredGateResult,
    stamp: AttemptStamp,
    events: &[Event],
) -> EventPayload {
    let mut check = check_fields(result, ACTION_CONDITION_NAME, stamp, events, run.state);
    check.duration_ms = Some(run.duration_ms);
    // Rule deliveries are recorded for command gates only.
    check.rules_delivered.clear();
    EventPayload::DefaultActionExecuted {
        state: run.state.to_string(),
        command: run.command.to_string(),
        exit_code: run.exit_code,
        stdout: run.stdout.to_string(),
        stderr: run.stderr.to_string(),
        truncated: run.truncated,
        check,
    }
}

/// Record a `default_action` that exited 0, and deliver its capture or
/// report why it could not be.
///
/// Returns `Ok(None)` when the state declares no capture name or the value
/// was delivered, and `Ok(Some(conditions))` when delivery failed and the tick
/// must stop at this state with an `__action__` condition.
///
/// The capture is checked first, so `default_action_executed` carries a
/// capture failure's finding, and is appended before `variable_captured`, the
/// order the two have always had. Its append failure is a warning. The
/// `variable_captured` event and the overlay are written in the same step, so
/// the durable record and the view the rest of this tick reads can never
/// disagree. The event goes first: a value the rest of the tick can see but
/// the log does not hold would survive exactly one tick and then vanish.
fn record_successful_action<F>(
    run: &ActionRun<'_>,
    action: &ActionDecl,
    check: CheckOutput,
    stamp: AttemptStamp,
    tick_log: &std::cell::RefCell<Vec<Event>>,
    overlay: &VariableOverlay,
    append_event: &mut F,
) -> Result<Option<BTreeMap<String, StructuredGateResult>>, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
{
    let capture = action.capture_stdout_as.as_ref().map(|key| {
        // `capture_allow_empty` turns only the empty case into a value:
        // the empty string passes the allowlist and renders as nothing.
        // Anything else still takes every check below.
        if action.capture_allow_empty && run.stdout.trim().is_empty() {
            (key, Ok(String::new()))
        } else {
            (key, prepare_capture(key, run.stdout))
        }
    });
    if let Some((_, Err(error))) = &capture {
        let mut conditions = capture_failure_conditions(
            run.state,
            run.command,
            run.stdout,
            run.stderr,
            run.truncated,
            error,
            check,
        );
        if let Some(result) = conditions.get_mut(ACTION_CONDITION_NAME) {
            result.duration_ms = Some(run.duration_ms);
            let payload = action_event(run, result, stamp, &tick_log.borrow());
            append_action_event(append_event, &payload);
        }
        return Ok(Some(conditions));
    }

    // The command exited 0 and its capture, if any, is deliverable: the
    // change landed.
    let mut result = StructuredGateResult {
        outcome: GateOutcome::Passed,
        findings: check.findings,
        duration_ms: Some(run.duration_ms),
        markers: check.markers,
        ..Default::default()
    };
    fill_effect_landed(result.all_findings_mut(), true);
    let payload = action_event(run, &result, stamp, &tick_log.borrow());
    append_action_event(append_event, &payload);

    if let Some((key, Ok(value))) = capture {
        append_event(&EventPayload::VariableCaptured {
            key: key.clone(),
            value: value.clone(),
        })
        .map_err(AdvanceError::PersistenceError)?;
        overlay.insert(key.clone(), value);
    }
    Ok(None)
}

/// Why the advancement loop stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum StopReason {
    /// Reached a terminal state.
    Terminal,
    /// One or more gates failed.
    GateBlocked(BTreeMap<String, StructuredGateResult>),
    /// Conditional transitions exist but evidence doesn't match any.
    EvidenceRequired {
        failed_gates: Option<BTreeMap<String, StructuredGateResult>>,
    },
    /// Integration was invoked and returned output.
    Integration {
        name: String,
        output: serde_json::Value,
    },
    /// Integration is declared but no runner is configured.
    IntegrationUnavailable { name: String },
    /// The loop visited the same state twice (cycle in template).
    CycleDetected { state: String },
    /// Safety limit: exceeded 100 transitions in one invocation.
    ChainLimitReached,
    /// Action executed but requires user confirmation before continuing.
    ///
    /// `command` is the substituted string that ran, carried rather than
    /// re-derived: by the time the caller builds its response the overlay holds
    /// this state's own capture, so substituting the template text a second
    /// time can produce a command that never executed (Issue #220).
    ActionRequiresConfirmation {
        state: String,
        command: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    /// A `default_action` was refused before it ran: a `{{KEY}}` in its
    /// `command` or `working_dir` names a capture no state has delivered on
    /// this run.
    ///
    /// Not a [`GateBlocked`](Self::GateBlocked) under `__action__`, which is
    /// where a failing action stops. Nothing ran, so there is nothing for the
    /// author's `fallback` prose to describe, and the caller reports it as the
    /// same authoring stop a directive gets for the same defect (Issue #221).
    ActionRefusedUnsetCapture {
        state: String,
        field: ActionField,
        key: String,
        producer: String,
    },
    /// A gate was refused before it was evaluated: a `{{KEY}}` in one of its
    /// substitutable fields names a capture no state has delivered on this run.
    ///
    /// Reached from two arms, and that is the point. The gate block reaches it
    /// when the evaluator refuses; the action block reaches it when a polling
    /// action's gate set refuses on the way in. Both carry the same five values
    /// and produce the same stop, so the advance loop and the polling loop
    /// cannot disagree about a reference -- which is where Issue #220 found
    /// them drifted.
    ///
    /// Deliberately not a [`GateBlocked`](Self::GateBlocked) result under the
    /// refusing gate's own name. Gate output is injected into the evidence map
    /// regardless of outcome so that `when` clauses can route on `gates.*`, and
    /// a recorded override can force one to pass, so a routable refusal is one
    /// a template could carry the run past with the value still unset. That is
    /// the argument Issue #221 recorded for the action case, and gate
    /// conditions are the routing surface rather than a single synthesized
    /// condition (Issue #225).
    GateRefusedUnsetCapture {
        state: String,
        gate: String,
        field: &'static str,
        key: String,
        producer: String,
    },
    /// A gate or a `default_action` was refused before it ran, because its
    /// command can't run with a variable's value
    /// ([`crate::engine::value_check`]). Like the two refusals above, not a
    /// gate result, so no `when` clause can route past it.
    ValueRefused {
        state: String,
        refusal: ValueRefusal,
    },
    /// SIGTERM or SIGINT received between iterations.
    SignalReceived,
    /// Conditional transitions exist but no evidence matches, and the state
    /// has no accepts block so the agent can't submit evidence to resolve it.
    UnresolvableTransition,
}

/// Result returned by `advance_until_stop`.
#[derive(Debug, Clone, PartialEq)]
pub struct AdvanceResult {
    /// The state the engine stopped in.
    pub final_state: String,
    /// True if at least one transition was made.
    pub advanced: bool,
    /// Why the loop stopped.
    pub stop_reason: StopReason,
    /// The final state's attempt counts for its current visit, when a check
    /// event of that visit carries an attempt stamp. The CLI adds them to a
    /// response that has blocking conditions.
    pub attempts: Option<AttemptCounts>,
    /// The `warning` findings of the checks this invocation evaluated that
    /// passed, at most [`RESPONSE_ADVISORY_FINDINGS_CAP`] in all, and whether
    /// the cap cut any. The CLI adds them to a `koto next` response when
    /// there are any.
    pub advisories: Advisories,
}

/// Most findings a response's `advisories` carries, across its entries.
pub const RESPONSE_ADVISORY_FINDINGS_CAP: usize = 100;

/// A tick's advisories: the entries a `koto next` response lists under
/// `advisories`, and whether [`RESPONSE_ADVISORY_FINDINGS_CAP`] left some
/// warning findings out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Advisories {
    pub entries: Vec<Advisory>,
    pub truncated: bool,
}

/// One entry of a `koto next` response's top-level `advisories` list: a
/// check this invocation evaluated that passed while reporting `warning`
/// findings, with those findings.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Advisory {
    /// The state the check belongs to.
    pub state: String,
    /// The gate's name, or `__action__` for a default action.
    pub gate: String,
    /// The check's logged findings at level `warning`, in logged order.
    pub findings: Vec<crate::findings::Finding>,
}

/// The advisories of the check events in `in_tick` (the events one
/// invocation appended): every passing `gate_evaluated` and passing
/// `default_action_executed` whose logged findings include `warning`
/// ones, in event order, with at most [`RESPONSE_ADVISORY_FINDINGS_CAP`]
/// findings in all, the later ones left out and `truncated` set when the
/// cap cuts any. A default action passes when it exited 0 and logged no
/// rule counts, the run journal's rule. Nothing here routes or blocks.
pub(crate) fn advisories(in_tick: &[Event]) -> Advisories {
    let mut out = Advisories::default();
    let mut room = RESPONSE_ADVISORY_FINDINGS_CAP;
    for e in in_tick {
        let (state, gate, check) = match &e.payload {
            EventPayload::GateEvaluated {
                state,
                gate,
                outcome,
                check,
                ..
            } if outcome == "passed" => (state, gate.as_str(), check),
            EventPayload::DefaultActionExecuted {
                state,
                exit_code: 0,
                check,
                ..
            } if check.rule_counts.is_none() => (state, ACTION_CONDITION_NAME, check),
            _ => continue,
        };
        let warnings: Vec<&crate::findings::Finding> = check
            .findings
            .iter()
            .filter(|f| f.level == FindingLevel::Warning)
            .collect();
        if warnings.len() > room {
            out.truncated = true;
        }
        let findings: Vec<crate::findings::Finding> =
            warnings.into_iter().take(room).cloned().collect();
        if findings.is_empty() {
            continue;
        }
        room -= findings.len();
        out.entries.push(Advisory {
            state: state.clone(),
            gate: gate.to_string(),
            findings,
        });
    }
    out
}

/// Options for [`advance_until_stop_recording`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvanceOptions {
    /// Whether this invocation recorded evidence for the starting state
    /// before the loop started. One of the two things that make a finding's
    /// `effect_landed` true.
    pub evidence_recorded: bool,
}

/// Most check/rule pairs a response's `attempts.rules` lists.
pub const RESPONSE_RULE_PAIRS_CAP: usize = 100;

fn is_false(b: &bool) -> bool {
    !*b
}

/// The top-level `attempts` object a blocked `koto next` response carries
/// (DESIGN-koto-failure-reporting.md, Decision 3): the blocked state's attempt
/// numbers, and every check/rule pair counted in the current visit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AttemptCounts {
    /// The state's attempt number in the current visit.
    pub visit: u64,
    /// The state's attempt number in the session.
    pub session: u64,
    /// Check name (a gate's name, or `__action__`), then rule id, to the
    /// latest counts recorded in this visit.
    pub rules: BTreeMap<String, BTreeMap<String, RuleCount>>,
    /// `true` when more pairs exist than `rules` lists.
    #[serde(skip_serializing_if = "is_false")]
    pub rules_truncated: bool,
}

/// One state entry's attempt numbers, shared by every check event it appends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttemptStamp {
    pub attempt: u64,
    pub visit_attempt: u64,
}

/// A check event's state, check name and failure-reporting fields: a
/// `gate_evaluated` (check = the gate) or a `default_action_executed`
/// (check = `__action__`).
fn check_event(e: &Event) -> Option<(&str, &str, &CheckEventFields)> {
    match &e.payload {
        EventPayload::GateEvaluated {
            state, gate, check, ..
        } => Some((state, gate, check)),
        EventPayload::DefaultActionExecuted { state, check, .. } => {
            Some((state, ACTION_CONDITION_NAME, check))
        }
        _ => None,
    }
}

/// The attempt stamp for an entry into `state`, which must be the state the
/// workflow occupies at the end of `events`.
///
/// `attempt` is one more than the highest `attempt` on any check event for
/// the state; `visit_attempt` is one more than the highest `visit_attempt`
/// on the state's check events inside its delivery window, which a
/// self-transition doesn't close and an arrival from elsewhere or a rewind
/// does. "One plus the highest stored value" rather than a count, so an
/// attempt whose event was lost, or events predating the fields, can't skew
/// the numbering.
pub(crate) fn attempt_stamp(events: &[Event], state: &str) -> AttemptStamp {
    let highest = |evs: &[Event], pick: fn(&CheckEventFields) -> Option<u64>| {
        evs.iter()
            .filter_map(check_event)
            .filter(|(s, _, _)| *s == state)
            .filter_map(|(_, _, c)| pick(c))
            .max()
            .unwrap_or(0)
    };
    AttemptStamp {
        attempt: 1 + highest(events, |c| c.attempt),
        visit_attempt: 1 + highest(delivery_window(events, state), |c| c.visit_attempt),
    }
}

/// The `rule_counts` for failed check `check` on `state`, for `rules` (the
/// distinct rule ids it reported at `error`, first reported first).
///
/// For each rule, `visit` is one more than the highest stored `visit` for
/// that rule on this check's events for the state in the delivery window,
/// and `session` one more than the highest stored `session` across the log.
fn rule_counts_for(events: &[Event], state: &str, check: &str, rules: &[String]) -> RuleCounts {
    let highest = |evs: &[Event], rule: &str, pick: fn(RuleCount) -> u64| {
        evs.iter()
            .filter_map(check_event)
            .filter(|(s, c, _)| *s == state && *c == check)
            .filter_map(|(_, _, f)| f.rule_counts.as_ref()?.get(rule))
            .map(pick)
            .max()
            .unwrap_or(0)
    };
    let window = delivery_window(events, state);
    RuleCounts(
        rules
            .iter()
            .map(|rule| {
                let count = RuleCount {
                    visit: 1 + highest(window, rule, |c| c.visit),
                    session: 1 + highest(events, rule, |c| c.session),
                };
                (rule.clone(), count)
            })
            .collect(),
    )
}

/// The distinct rule ids a check reported at `error` across every finding
/// it produced -- the parsed ones, uncapped, and koto's fallback -- in the
/// order first reported.
fn error_rule_ids(result: &StructuredGateResult) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for f in result.all_findings() {
        if f.level == FindingLevel::Error && !seen.iter().any(|r| r == &f.rule_id) {
            seen.push(f.rule_id.clone());
        }
    }
    seen
}

/// The failure-reporting fields for one check event.
///
/// Findings are logged whatever the outcome, capped at
/// [`LOG_FINDINGS_CAP`] by
/// [`cap_findings`](crate::findings::cap_findings). `rule_counts` is written
/// only for a failed check (outcome other than `passed`) that reported a
/// rule at `error`; findings from a passing check raise nothing.
fn check_fields(
    result: &StructuredGateResult,
    check: &str,
    stamp: AttemptStamp,
    events: &[Event],
    state: &str,
) -> CheckEventFields {
    let (findings, findings_truncated) = result.capped_findings(LOG_FINDINGS_CAP);
    let (rule_counts, rule_counts_truncated) = if result.outcome == GateOutcome::Passed {
        (None, false)
    } else {
        let mut rules = error_rule_ids(result);
        let truncated = rules.len() > LOG_RULE_COUNTS_CAP;
        rules.truncate(LOG_RULE_COUNTS_CAP);
        if rules.is_empty() {
            (None, false)
        } else {
            (
                Some(rule_counts_for(events, state, check, &rules)),
                truncated,
            )
        }
    };
    CheckEventFields {
        attempt: Some(stamp.attempt),
        visit_attempt: Some(stamp.visit_attempt),
        findings,
        findings_truncated,
        rule_counts,
        rule_counts_truncated,
        duration_ms: result.duration_ms,
        reason: check_reason(result).map(str::to_string),
        not_ready: result.markers.not_ready,
        fallback_logged: result.outcome != GateOutcome::Passed && result.fallback().is_some(),
        rules_delivered: result.markers.rules_delivered.clone(),
    }
}

/// Why a judged check didn't pass, one of
/// [`CHECK_REASONS`](crate::engine::types::CHECK_REASONS), or `None` for a
/// check that passed or is still pending. Read from the outcome, the
/// command's `failure_kind` and exit code, and whether the check printed an
/// `error` finding of its own; the result is logged for telemetry and
/// nothing routes on it.
pub(crate) fn check_reason(result: &StructuredGateResult) -> Option<&'static str> {
    match result.outcome {
        GateOutcome::Passed | GateOutcome::Pending => None,
        GateOutcome::TimedOut => Some("timed_out"),
        GateOutcome::Error => {
            let kind = result.output.get("failure_kind").and_then(|k| k.as_str());
            if kind == Some(FailureKind::SpawnFailed.as_str()) {
                Some("spawn_failed")
            } else {
                Some("error")
            }
        }
        GateOutcome::Failed => {
            // The parsed findings, uncapped: koto's fallback sits apart from
            // them, so any `error` here is the check's own.
            if result
                .findings
                .iter()
                .any(|f| f.level == FindingLevel::Error)
            {
                Some("rule_failed")
            } else if result.output.get("exit_code").and_then(|c| c.as_i64()) == Some(2) {
                Some("undecided")
            } else {
                Some("no_finding")
            }
        }
    }
}

/// The check fields of a pending polling gate's `gate_evaluated`: its
/// findings and run time, for the log only, and no attempt stamp or rule
/// counts, now or later (DESIGN-koto-ci-wait-stale-keys.md Decision 6).
fn pending_check_fields(result: &StructuredGateResult) -> CheckEventFields {
    let (findings, findings_truncated) = result.capped_findings(LOG_FINDINGS_CAP);
    CheckEventFields {
        findings,
        findings_truncated,
        duration_ms: result.duration_ms,
        ..CheckEventFields::default()
    }
}

/// The leading [`LOG_STREAM_MAX_BYTES`] of each captured stream, for a
/// command gate whose outcome isn't `passed`. `None` for a passing gate and
/// for gates that capture nothing.
fn logged_streams(result: &StructuredGateResult) -> Option<LoggedStreams> {
    if result.outcome == GateOutcome::Passed {
        return None;
    }
    let captured = result.failure.as_ref()?.captured.as_ref()?;
    let (stdout, stdout_cut) = captured.stdout.cut_bytes(LOG_STREAM_MAX_BYTES);
    let (stderr, stderr_cut) = captured.stderr.cut_bytes(LOG_STREAM_MAX_BYTES);
    Some(LoggedStreams {
        stdout: stdout.into_string(),
        stderr: stderr.into_string(),
        stdout_truncated: captured.stdout_truncated || stdout_cut,
        stderr_truncated: captured.stderr_truncated || stderr_cut,
    })
}

/// The `attempts` object for `state`, the state the workflow occupies at the
/// end of `events`: the latest stamp in its delivery window and every
/// check/rule pair counted there, the latest counts for each. Pairs are
/// taken most recent first, so when more than
/// [`RESPONSE_RULE_PAIRS_CAP`] exist the ones dropped are the oldest.
/// `None` when no check event of the visit carries a stamp.
pub(crate) fn attempt_counts(events: &[Event], state: &str) -> Option<AttemptCounts> {
    let window = delivery_window(events, state);
    let mut latest: Option<(u64, u64)> = None;
    let mut pairs: Vec<(String, String, RuleCount)> = Vec::new();
    let mut truncated = false;
    for (_, check, fields) in window
        .iter()
        .rev()
        .filter_map(check_event)
        .filter(|(s, _, _)| *s == state)
    {
        if latest.is_none() {
            if let (Some(a), Some(v)) = (fields.attempt, fields.visit_attempt) {
                latest = Some((v, a));
            }
        }
        let Some(counts) = &fields.rule_counts else {
            continue;
        };
        for (rule, count) in &counts.0 {
            if pairs.iter().any(|(c, r, _)| c == check && r == rule) {
                continue;
            }
            if pairs.len() >= RESPONSE_RULE_PAIRS_CAP {
                truncated = true;
                continue;
            }
            pairs.push((check.to_string(), rule.clone(), *count));
        }
    }
    let (visit, session) = latest?;
    let mut rules: BTreeMap<String, BTreeMap<String, RuleCount>> = BTreeMap::new();
    for (check, rule, count) in pairs {
        rules.entry(check).or_default().insert(rule, count);
    }
    Some(AttemptCounts {
        visit,
        session,
        rules,
        rules_truncated: truncated,
    })
}

/// Append a check event, and say so on stderr instead of failing when the
/// event is a `default_action_executed`, whose append was never fatal.
fn append_action_event<F>(append_event: &mut F, payload: &EventPayload)
where
    F: FnMut(&EventPayload) -> Result<(), String>,
{
    if let Err(e) = append_event(payload) {
        eprintln!(
            "warning: failed to append default_action_executed event: {}",
            e
        );
    }
}

/// Errors that can occur during advancement (not stop reasons).
#[derive(Debug)]
pub enum AdvanceError {
    /// Multiple conditional transitions matched the same evidence.
    AmbiguousTransition { state: String, targets: Vec<String> },
    /// A state with no transitions and not marked terminal.
    DeadEndState { state: String },
    /// The state doesn't exist in the template.
    UnknownState { state: String },
    /// Failed to persist an event.
    PersistenceError(String),
}

impl std::fmt::Display for AdvanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdvanceError::AmbiguousTransition { state, targets } => {
                write!(
                    f,
                    "ambiguous transition from state '{}': multiple matches {:?}",
                    state, targets
                )
            }
            AdvanceError::DeadEndState { state } => {
                write!(
                    f,
                    "state '{}' has no transitions and is not terminal",
                    state
                )
            }
            AdvanceError::UnknownState { state } => {
                write!(f, "state '{}' not found in template", state)
            }
            AdvanceError::PersistenceError(msg) => {
                write!(f, "failed to persist event: {}", msg)
            }
        }
    }
}

impl std::error::Error for AdvanceError {}

/// Error returned by the integration runner closure.
#[derive(Debug)]
pub enum IntegrationError {
    /// The integration is not configured or no runner is available.
    Unavailable,
    /// The integration runner failed.
    Failed(String),
}

/// Advance through workflow states until a stopping condition is reached.
///
/// The loop iterates states, checking each against stopping conditions in order:
/// 1. Signal received (shutdown flag)
/// 2. Chain limit check
/// 3. Terminal state, then clearing the state's `clear_on_entry` keys when an
///    entry still owes it
/// 4. Integration declared (invoke runner)
/// 5. Action execution (if state has default_action)
/// 6. Gates (evaluate all, stop if any fail)
/// 7. skip_if evaluation (if conditions met, auto-transition and continue loop)
/// 8. Transition resolution (match evidence against conditions)
///
/// I/O operations are injected as closures for testability:
/// - `append_event`: persist an event. **A `ContextCleared` payload is a
///   request, not only a record:** the loop asks for a state's
///   `clear_on_entry` keys to be cleared by appending it, and the closure must
///   perform the clearing -- remove the keys from the context store, then
///   record the event -- or fail. `koto next` does this through
///   [`crate::engine::clear_on_entry::apply_from_log`]. A closure that only
///   records the event leaves the stale keys in place, and the log then says
///   they were cleared, so every production caller must route this payload to
///   the context store.
/// - `evaluate_gates`: run gate commands and return results
/// - `invoke_integration`: call an integration runner
/// - `execute_action`: run a default action command
///
/// `overlay` carries values produced during this tick. The loop re-reads it at
/// every iteration for `vars.*` when-clause evaluation, so a value written by
/// an earlier iteration routes the later ones. The caller holds the same
/// overlay for its gate and action command substitution and for the directive
/// it finally returns.
#[allow(clippy::too_many_arguments)]
pub fn advance_until_stop<F, G, I, A>(
    current_state: &str,
    template: &CompiledTemplate,
    evidence: &BTreeMap<String, serde_json::Value>,
    all_events: &[Event],
    append_event: &mut F,
    evaluate_gates: &G,
    invoke_integration: &I,
    execute_action: &A,
    overlay: &VariableOverlay,
    shutdown: &AtomicBool,
) -> Result<AdvanceResult, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
    G: Fn(
        &BTreeMap<String, crate::template::types::Gate>,
    ) -> Result<BTreeMap<String, StructuredGateResult>, GateRefusal>,
    I: Fn(&str) -> Result<serde_json::Value, IntegrationError>,
    A: Fn(&str, &ActionDecl, bool) -> ActionResult,
{
    advance_until_stop_with_decider(
        current_state,
        template,
        evidence,
        all_events,
        append_event,
        evaluate_gates,
        invoke_integration,
        execute_action,
        overlay,
        shutdown,
        None,
    )
}

/// [`advance_until_stop`] with an optional decider.
///
/// With `decider: None` this is exactly `advance_until_stop`. With a port,
/// a state that would stop for evidence (step 8's `NeedsEvidence` arm with
/// an `accepts` block) and declares a `decider` is offered to the port
/// first; see [`crate::engine::decider`] for the eligibility rules, the
/// cap of [`crate::engine::decider::MAX_CONSULTATIONS_PER_CALL`] per call,
/// and when an answer applies. An applied answer appends its evidence and
/// takes the transition like any other; anything else stops exactly as the
/// opted-out loop would.
#[allow(clippy::too_many_arguments)]
pub fn advance_until_stop_with_decider<F, G, I, A>(
    current_state: &str,
    template: &CompiledTemplate,
    evidence: &BTreeMap<String, serde_json::Value>,
    all_events: &[Event],
    append_event: &mut F,
    evaluate_gates: &G,
    invoke_integration: &I,
    execute_action: &A,
    overlay: &VariableOverlay,
    shutdown: &AtomicBool,
    decider: Option<&mut dyn DeciderPort>,
) -> Result<AdvanceResult, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
    G: Fn(
        &BTreeMap<String, crate::template::types::Gate>,
    ) -> Result<BTreeMap<String, StructuredGateResult>, GateRefusal>,
    I: Fn(&str) -> Result<serde_json::Value, IntegrationError>,
    A: Fn(&str, &ActionDecl, bool) -> ActionResult,
{
    advance_until_stop_recording(
        current_state,
        template,
        evidence,
        all_events,
        append_event,
        evaluate_gates,
        invoke_integration,
        execute_action,
        overlay,
        shutdown,
        decider,
        AdvanceOptions::default(),
    )
}

/// [`advance_until_stop_with_decider`], with [`AdvanceOptions`]: whether this
/// invocation recorded evidence for `current_state` before the loop started.
///
/// That is one of the two things that make a finding's `effect_landed`
/// true (DESIGN-koto-failure-reporting.md, Components): the change this
/// invocation attempted was recorded. The other, a `default_action` that
/// exited 0 (and delivered its capture, if it declares one), the loop sees
/// for itself. Every
/// finding a check left without its own `effect_landed` gets the answer
/// before it leaves the loop.
///
/// Every event the loop appends is also kept in an in-tick list after the
/// pre-tick log, so a state's attempt stamp and rule counts
/// (DESIGN-koto-failure-reporting.md, Decision 2) see what this invocation
/// already wrote, and the result's `attempts` is read from the same list.
#[allow(clippy::too_many_arguments)]
pub fn advance_until_stop_recording<F, G, I, A>(
    current_state: &str,
    template: &CompiledTemplate,
    evidence: &BTreeMap<String, serde_json::Value>,
    all_events: &[Event],
    append_event: &mut F,
    evaluate_gates: &G,
    invoke_integration: &I,
    execute_action: &A,
    overlay: &VariableOverlay,
    shutdown: &AtomicBool,
    decider: Option<&mut dyn DeciderPort>,
    options: AdvanceOptions,
) -> Result<AdvanceResult, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
    G: Fn(
        &BTreeMap<String, crate::template::types::Gate>,
    ) -> Result<BTreeMap<String, StructuredGateResult>, GateRefusal>,
    I: Fn(&str) -> Result<serde_json::Value, IntegrationError>,
    A: Fn(&str, &ActionDecl, bool) -> ActionResult,
{
    // The pre-tick log plus every event this invocation appends, in order.
    // Only `.payload` and position matter to the readers of this list, so
    // the in-tick events carry placeholder metadata.
    let tick_log: std::cell::RefCell<Vec<Event>> = std::cell::RefCell::new(all_events.to_vec());
    let mut push = |payload: &EventPayload| -> Result<(), String> {
        append_event(payload)?;
        let mut log = tick_log.borrow_mut();
        let seq = log.last().map_or(1, |e| e.seq + 1);
        log.push(Event {
            seq,
            timestamp: String::new(),
            event_type: payload.type_name().to_string(),
            payload: payload.clone(),
            idempotency_hash: None,
        });
        Ok(())
    };
    // A state change ends the wait a marked state recorded (or, into a
    // terminal state, any wait) before the change is appended: the change
    // is activity, so after it the read would already call the wait ended
    // by `activity` (crate::engine::wait_on_entry). The caller drops the
    // ended wait's flag once the tick stops.
    let mut recording_append = |payload: &EventPayload| -> Result<(), String> {
        let leave =
            crate::engine::wait_on_entry::leave_end(&tick_log.borrow(), payload, Some(template));
        if let Some((end, _)) = leave {
            push(&EventPayload::WaitEnded(end))?;
        }
        push(payload)
    };
    let mut result = advance_loop(
        current_state,
        template,
        evidence,
        all_events,
        &mut recording_append,
        &tick_log,
        evaluate_gates,
        invoke_integration,
        execute_action,
        overlay,
        shutdown,
        decider,
        options.evidence_recorded,
    )?;
    result.attempts = attempt_counts(&tick_log.borrow(), &result.final_state);
    result.advisories = advisories(&tick_log.borrow()[all_events.len()..]);
    Ok(result)
}

/// The loop [`advance_until_stop_recording`] runs. `append_event` records
/// into `tick_log` as well as persisting, so the log never lags it.
#[allow(clippy::too_many_arguments)]
fn advance_loop<F, G, I, A>(
    current_state: &str,
    template: &CompiledTemplate,
    evidence: &BTreeMap<String, serde_json::Value>,
    all_events: &[Event],
    append_event: &mut F,
    tick_log: &std::cell::RefCell<Vec<Event>>,
    evaluate_gates: &G,
    invoke_integration: &I,
    execute_action: &A,
    overlay: &VariableOverlay,
    shutdown: &AtomicBool,
    mut decider: Option<&mut dyn DeciderPort>,
    evidence_recorded: bool,
) -> Result<AdvanceResult, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
    G: Fn(
        &BTreeMap<String, crate::template::types::Gate>,
    ) -> Result<BTreeMap<String, StructuredGateResult>, GateRefusal>,
    I: Fn(&str) -> Result<serde_json::Value, IntegrationError>,
    A: Fn(&str, &ActionDecl, bool) -> ActionResult,
{
    // Consultations made by this call, capped per call.
    let mut consultations: usize = 0;
    let mut visited = HashSet::new();
    let mut state = current_state.to_string();
    let mut advanced = false;
    let mut transition_count: usize = 0;
    // Evidence is only used for the initial state; auto-advanced states start fresh.
    let mut current_evidence = evidence.clone();
    // Track whether the caller submitted fresh evidence this iteration. True on the
    // first iteration (agent submitted evidence) or when a state has no conditional
    // transitions (pure-routing states should still fire unconditionally). Set to
    // false after each auto-advance so states with conditional transitions require
    // their own evidence before the unconditional fallback fires.
    let mut fresh_evidence = !evidence.is_empty();

    // Extract template variables from the log for vars.* when-clause
    // evaluation (Issue #141): the WorkflowInitialized block plus every value
    // captured on an earlier tick. This is the base layer only: it is read
    // once, before the first iteration, so on its own it cannot see a value
    // produced by an earlier iteration of this same loop. Each iteration
    // layers the per-tick overlay over it below.
    let base_workflow_variables: std::collections::HashMap<String, String> =
        crate::engine::substitute::bindings_from_events(all_events);

    // The starting state is NOT added to visited. The visited set tracks states
    // we've auto-advanced THROUGH during this invocation. The starting state was
    // already arrived at before this invocation, so re-visiting it (e.g., in a
    // review -> implement -> review loop) is legitimate.

    loop {
        // 1. Check shutdown flag
        if shutdown.load(Ordering::Relaxed) {
            return Ok(AdvanceResult {
                attempts: None,
                advisories: Advisories::default(),
                final_state: state,
                advanced,
                stop_reason: StopReason::SignalReceived,
            });
        }

        // 2. Chain limit check
        if transition_count >= MAX_CHAIN_LENGTH {
            return Ok(AdvanceResult {
                attempts: None,
                advisories: Advisories::default(),
                final_state: state,
                advanced,
                stop_reason: StopReason::ChainLimitReached,
            });
        }

        // Look up the current state in the template
        let template_state =
            template
                .states
                .get(&state)
                .ok_or_else(|| AdvanceError::UnknownState {
                    state: state.clone(),
                })?;

        // 3. Terminal state
        if template_state.terminal {
            return Ok(AdvanceResult {
                attempts: None,
                advisories: Advisories::default(),
                final_state: state,
                advanced,
                stop_reason: StopReason::Terminal,
            });
        }

        // 3a. Clear the state's `clear_on_entry` keys for this entry, before
        // anything that reads context -- the integration, the action and the
        // gates -- runs. Decided from the log alone. The append is the
        // clearing: the caller's append closure removes the keys from the
        // store before it records the event, and a removal it can't make
        // fails the tick with nothing recorded, so the next tick retries it.
        // A state entered on an earlier tick (a rewind, a `--to`, a crash
        // between the entry and its clearing) is caught here too.
        if !template_state.clear_on_entry.is_empty() {
            let pending = crate::engine::clear_on_entry::pending_clearing(
                &tick_log.borrow(),
                &state,
                &template_state.clear_on_entry,
            );
            if let Some(clearing) = pending {
                append_event(&clearing.event()).map_err(AdvanceError::PersistenceError)?;
            }
        }

        // 4. Integration check
        if let Some(integration_name) = &template_state.integration {
            match invoke_integration(integration_name) {
                Ok(output) => {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::Integration {
                            name: integration_name.clone(),
                            output,
                        },
                    });
                }
                Err(IntegrationError::Unavailable) => {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::IntegrationUnavailable {
                            name: integration_name.clone(),
                        },
                    });
                }
                Err(IntegrationError::Failed(msg)) => {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::IntegrationUnavailable {
                            name: format!("{}: {}", integration_name, msg),
                        },
                    });
                }
            }
        }

        // Whether the change attempted on this entry to the state was
        // recorded: evidence this invocation submitted for the starting state
        // (before any transition), or a `default_action` that exited 0 and
        // delivered its capture if it declares one (set below). Fills
        // `effect_landed` on the findings of this state's gates.
        let mut effect_landed = evidence_recorded && !advanced;

        // This entry's attempt stamp, computed the first time a check event
        // is about to be appended and shared by every check event the entry
        // appends. An entry that appends none never computes one.
        let mut entry_stamp: Option<AttemptStamp> = None;

        // 5. Action execution (if state has default_action)
        if let Some(action) = &template_state.default_action {
            let has_evidence = !current_evidence.is_empty();
            let mut result = execute_action(&state, action, has_evidence);
            while let ActionResult::WithEvents {
                events,
                result: inner,
            } = result
            {
                for event in &events {
                    append_event(event).map_err(AdvanceError::PersistenceError)?;
                }
                result = *inner;
            }
            match result {
                ActionResult::Executed {
                    command,
                    exit_code,
                    stdout,
                    stderr,
                    truncated,
                    check,
                    duration_ms,
                } => {
                    // Record the run and deliver the capture, if the state
                    // declared a name, then continue to gate evaluation. The
                    // action passed, so its findings go on no response, only
                    // on `default_action_executed`.
                    let stamp = *entry_stamp
                        .get_or_insert_with(|| attempt_stamp(&tick_log.borrow(), &state));
                    if let Some(conditions) = record_successful_action(
                        &ActionRun {
                            state: &state,
                            command: &command,
                            exit_code,
                            stdout: &stdout,
                            stderr: &stderr,
                            truncated,
                            duration_ms,
                        },
                        action,
                        check,
                        stamp,
                        tick_log,
                        overlay,
                        append_event,
                    )? {
                        return Ok(AdvanceResult {
                            attempts: None,
                            advisories: Advisories::default(),
                            final_state: state,
                            advanced,
                            stop_reason: StopReason::GateBlocked(conditions),
                        });
                    }
                    effect_landed = true;
                }
                ActionResult::Skipped => {
                    // Continue to gate evaluation
                }
                // Unwrapped by the loop above.
                ActionResult::WithEvents { .. } => unreachable!("WithEvents is unwrapped first"),
                ActionResult::PoolBlocked(conditions) => {
                    // Queued for a slot, or the pool can't be used: stop at
                    // this state before its gates, which judge work the
                    // action has not done. `advanced` carries the
                    // transitions this tick already made.
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::GateBlocked(conditions),
                    });
                }
                ActionResult::Refused {
                    field,
                    key,
                    producer,
                } => {
                    // Stop where the refusal happened, before this state's
                    // gates, for the same reason the `Failed` arm does: a
                    // state's gates judge the work the action did, and the
                    // action did not happen. Unlike that arm there is no
                    // `__action__` condition to build -- nothing ran, so there
                    // is no command, exit code, or output to report, and the
                    // stop carries only what the operator needs to fix the
                    // template.
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state.clone(),
                        advanced,
                        stop_reason: StopReason::ActionRefusedUnsetCapture {
                            state,
                            field,
                            key,
                            producer,
                        },
                    });
                }
                ActionResult::ValueRefused(refusal) => {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state.clone(),
                        advanced,
                        stop_reason: StopReason::ValueRefused { state, refusal },
                    });
                }
                ActionResult::GateRefused {
                    gate,
                    field,
                    key,
                    producer,
                } => {
                    // A polling action substitutes this state's gates on the
                    // way in, so the refusal arrives before the command is
                    // spawned. Same stop as the gate block's own arm, carrying
                    // the same five values: the two positions meet here rather
                    // than at two stops that could drift.
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state.clone(),
                        advanced,
                        stop_reason: StopReason::GateRefusedUnsetCapture {
                            state,
                            gate,
                            field,
                            key,
                            producer,
                        },
                    });
                }
                ActionResult::Failed {
                    command,
                    failure_kind,
                    exit_code,
                    stdout,
                    stderr,
                    truncated,
                    check,
                    duration_ms,
                    spawned,
                } => {
                    // Stop at the state that ran the command, and do NOT
                    // evaluate this state's gates: a state's gates judge the
                    // work the action did, and the action did not happen.
                    // Running them would let a passing gate advance past a
                    // failed command, which is the silent advance R6 forbids
                    // (DESIGN-koto-runs-commands.md Decision 3).
                    //
                    // Because this returns before the gate block, an action
                    // failure can never be detected *by* a gate. There is no
                    // path on which a gate observes the failure the action
                    // already reported.
                    //
                    // This runs before the `requires_confirmation` branch
                    // below by construction -- the closure classifies a
                    // failure as `Failed` regardless of the flag -- so a
                    // failing action stops here whether or not confirmation
                    // was requested, and the confirm stop is reached only on
                    // success.
                    let mut conditions = action_failure_conditions(
                        &state,
                        &command,
                        failure_kind,
                        exit_code,
                        &stdout,
                        &stderr,
                        truncated,
                        check,
                    );
                    // A command that never spawned (a `working_dir`
                    // rejection) appends nothing and is no attempt.
                    if spawned {
                        let stamp = *entry_stamp
                            .get_or_insert_with(|| attempt_stamp(&tick_log.borrow(), &state));
                        if let Some(result) = conditions.get_mut(ACTION_CONDITION_NAME) {
                            result.duration_ms = Some(duration_ms);
                            let payload = action_event(
                                &ActionRun {
                                    state: &state,
                                    command: &command,
                                    exit_code,
                                    stdout: &stdout,
                                    stderr: &stderr,
                                    truncated,
                                    duration_ms,
                                },
                                result,
                                stamp,
                                &tick_log.borrow(),
                            );
                            append_action_event(append_event, &payload);
                        }
                    }
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::GateBlocked(conditions),
                    });
                }
                ActionResult::RequiresConfirmation {
                    command,
                    exit_code,
                    stdout,
                    stderr,
                    truncated,
                    check,
                    duration_ms,
                } => {
                    // The command ran and exited zero, so its capture is
                    // delivered here too. Confirming re-enters the state with
                    // evidence, which skips the action entirely -- capturing
                    // only on the unconfirmed path would mean a confirmed
                    // action never delivered its value at all.
                    let stamp = *entry_stamp
                        .get_or_insert_with(|| attempt_stamp(&tick_log.borrow(), &state));
                    if let Some(conditions) = record_successful_action(
                        &ActionRun {
                            state: &state,
                            command: &command,
                            exit_code,
                            stdout: &stdout,
                            stderr: &stderr,
                            truncated,
                            duration_ms,
                        },
                        action,
                        check,
                        stamp,
                        tick_log,
                        overlay,
                        append_event,
                    )? {
                        return Ok(AdvanceResult {
                            attempts: None,
                            advisories: Advisories::default(),
                            final_state: state,
                            advanced,
                            stop_reason: StopReason::GateBlocked(conditions),
                        });
                    }
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state.clone(),
                        advanced,
                        stop_reason: StopReason::ActionRequiresConfirmation {
                            state,
                            command,
                            exit_code,
                            stdout,
                            stderr,
                        },
                    });
                }
            }
        }

        // 6. Evaluate gates
        let mut gates_failed = false;
        let mut failed_gate_results: Option<BTreeMap<String, StructuredGateResult>> = None;
        // Gate outputs to inject into evidence (populated whenever gates are present).
        let mut gate_evidence_map: serde_json::Map<String, serde_json::Value> =
            serde_json::Map::new();
        // True when this state has at least one transition whose when clause references
        // a gates.* key. False for legacy states (boolean pass/block only).
        // Initialized to false; set inside the gates block when gates are present.
        let mut has_gates_routing = false;
        if !template_state.gates.is_empty() {
            // Derive active overrides for the current epoch before iterating gates.
            // Convert the list of GateOverrideRecorded events to a map from gate name
            // to override_applied value (last override wins when a gate has multiple).
            let epoch_overrides: BTreeMap<String, serde_json::Value> = {
                let override_events = derive_overrides(all_events);
                let mut map = BTreeMap::new();
                for event in override_events {
                    if let EventPayload::GateOverrideRecorded {
                        gate,
                        override_applied,
                        ..
                    } = &event.payload
                    {
                        map.insert(gate.clone(), override_applied.clone());
                    }
                }
                map
            };

            // Evaluate each gate, injecting a synthetic Passed result for overridden
            // gates instead of calling evaluate_gates.
            let mut gate_results: BTreeMap<String, StructuredGateResult> = BTreeMap::new();
            let mut gates_to_evaluate: BTreeMap<String, crate::template::types::Gate> =
                BTreeMap::new();

            for (gate_name, gate_def) in &template_state.gates {
                // A gate declared `overridable: false` ignores any override
                // record in the log -- one written by an older koto, or
                // appended by hand -- and is evaluated for real, so the
                // override value never reaches `gates.<name>.*` routing.
                let active_override = if gate_def.overridable {
                    epoch_overrides.get(gate_name)
                } else {
                    None
                };
                if let Some(override_applied) = active_override {
                    // Gate has an active override: inject the override value and a
                    // synthetic Passed result without calling evaluate_gates.
                    gate_evidence_map.insert(gate_name.clone(), override_applied.clone());
                    gate_results.insert(
                        gate_name.clone(),
                        StructuredGateResult {
                            outcome: GateOutcome::Passed,
                            output: override_applied.clone(),
                            ..Default::default()
                        },
                    );
                    // No GateEvaluated event is emitted for overridden gates.
                    let _ = gate_def; // suppress unused variable warning
                } else {
                    gates_to_evaluate.insert(gate_name.clone(), gate_def.clone());
                }
            }

            // Evaluate non-overridden gates and emit GateEvaluated events.
            if !gates_to_evaluate.is_empty() {
                // The evaluator resolves the gate's fields before it runs
                // anything, so a `{{KEY}}` naming an undelivered capture is
                // refused here rather than reaching a shell, the context store
                // or the regex engine. Stop where the refusal happened, before
                // any `GateEvaluated` event is appended: nothing ran, so there
                // is no gate result to report and nothing for a `when` clause
                // to route on (Issue #225).
                let first_run_start = std::time::SystemTime::now();
                let mut evaluated = match evaluate_gates(&gates_to_evaluate) {
                    Ok(results) => results,
                    Err(GateRefusal::Value(refusal)) => {
                        return Ok(AdvanceResult {
                            attempts: None,
                            advisories: Advisories::default(),
                            final_state: state.clone(),
                            advanced,
                            stop_reason: StopReason::ValueRefused { state, refusal },
                        });
                    }
                    Err(GateRefusal::Capture(refusal)) => {
                        return Ok(AdvanceResult {
                            attempts: None,
                            advisories: Advisories::default(),
                            final_state: state.clone(),
                            advanced,
                            stop_reason: StopReason::GateRefusedUnsetCapture {
                                state,
                                gate: refusal.gate,
                                field: refusal.field,
                                key: refusal.key,
                                producer: refusal.producer,
                            },
                        });
                    }
                };
                // Polling gates hold and re-run while pending, then settle
                // into done, pending, failed or timed out
                // (DESIGN-koto-ci-wait-stale-keys.md Decisions 4-6).
                crate::engine::poll::settle(
                    &mut evaluated,
                    &gates_to_evaluate,
                    &tick_log.borrow(),
                    &state,
                    first_run_start,
                    evaluate_gates,
                    shutdown,
                );
                for result in evaluated.values_mut() {
                    fill_effect_landed(result.all_findings_mut(), effect_landed);
                }
                for (gate_name, result) in &evaluated {
                    gate_evidence_map.insert(gate_name.clone(), result.output.clone());
                    let outcome_str = match result.outcome {
                        GateOutcome::Passed => "passed",
                        GateOutcome::Failed => "failed",
                        GateOutcome::TimedOut => "timed_out",
                        GateOutcome::Error => "error",
                        GateOutcome::Pending => "pending",
                    };
                    // Every resolved gate of this entry carries the same
                    // stamp. Rule counts are per check, so one gate's event
                    // never feeds another's counts within the attempt. A
                    // pending gate judged nothing: it carries no stamp and
                    // no rule counts, and doesn't create an attempt, so the
                    // attempt is the evaluation where a polling gate's poll
                    // resolves, or where a decider check stops waiting on
                    // the agent.
                    let check = if result.outcome == GateOutcome::Pending {
                        pending_check_fields(result)
                    } else {
                        let stamp = *entry_stamp
                            .get_or_insert_with(|| attempt_stamp(&tick_log.borrow(), &state));
                        check_fields(result, gate_name, stamp, &tick_log.borrow(), &state)
                    };
                    let gate_evaluated_payload = EventPayload::GateEvaluated {
                        state: state.clone(),
                        gate: gate_name.clone(),
                        output: result.output.clone(),
                        outcome: outcome_str.to_string(),
                        timestamp: now_iso8601(),
                        check,
                        streams: logged_streams(result),
                        poll: result
                            .poll
                            .as_ref()
                            .map(|p| crate::engine::types::PollRecord {
                                status: p.status.as_str().to_string(),
                                evaluations: p.evaluations,
                                since: p.since.clone(),
                                elapsed_secs: p.elapsed_secs,
                            }),
                    };
                    // The gate's own context reads come immediately before
                    // its `gate_evaluated`, best-effort: a read that can't be
                    // logged never fails the tick.
                    for read in &result.context_reads {
                        let read_event =
                            read.clone()
                                .into_event(READER_GATE, &state, Some(gate_name.as_str()));
                        append_best_effort(&read_event, |p| append_event(p));
                    }
                    // A decider check's consultations come immediately
                    // before its `gate_evaluated`. Unlike a context read,
                    // each is the only record of a paid consultation and of
                    // its verdict, so a failed append fails the tick, as the
                    // `gate_evaluated` append does.
                    for check in &result.decider_checks {
                        append_event(&EventPayload::DeciderChecked(check.clone()))
                            .map_err(AdvanceError::PersistenceError)?;
                    }
                    // Then the criteria handed to the agent, which the
                    // answer command cites and the journal counts, so a
                    // failed append fails the tick too.
                    for fallback in &result.decider_fallbacks {
                        append_event(&EventPayload::DeciderFallback(fallback.clone()))
                            .map_err(AdvanceError::PersistenceError)?;
                    }
                    append_event(&gate_evaluated_payload)
                        .map_err(AdvanceError::PersistenceError)?;
                    gate_results.insert(gate_name.clone(), result.clone());
                }
            }

            if let Some(port) = decider.as_deref_mut() {
                let question_follows = port.policy().asks_on_trial(template_state);
                port.trial_checks(&state, question_follows);
            }

            // Build the gates sub-map: {"gate_name": output, ...}
            // This is injected into the evidence regardless of pass/fail so that
            // when clauses referencing gates.* can route based on gate output.
            // (gate_evidence_map is already populated above)

            // A decider check blocks on what its output lists, never on its
            // outcome alone: a veto fail (`failed`) or a criterion waiting on
            // the agent's answer (`awaiting`). An override value without
            // `awaiting` doesn't block (DESIGN-koto-decider-checks.md,
            // Decision 5; DESIGN-decider-fallback.md, Decision 3).
            let is_decider_check = |name: &str| {
                template_state
                    .gates
                    .get(name)
                    .is_some_and(|g| g.gate_type == crate::template::types::GATE_TYPE_DECIDER_CHECK)
            };
            let blocks = |name: &str, r: &StructuredGateResult| {
                if is_decider_check(name) {
                    let listed =
                        |key: &str| r.output[key].as_array().is_some_and(|ids| !ids.is_empty());
                    listed("failed") || listed("awaiting")
                } else {
                    !matches!(r.outcome, GateOutcome::Passed)
                }
            };
            let any_failed = gate_results.iter().any(|(name, r)| blocks(name, r));

            // Determine whether this state uses structured gate routing: at least
            // one transition's when clause references a gates.* key. Used both to
            // decide whether to block immediately (when gates fail) and to guard
            // evidence injection — legacy states (no gates.* references) must not
            // have gate output merged into the resolver evidence map.
            has_gates_routing = state_routes_on_gates(template_state);

            if any_failed {
                // If the state has an accepts block, fall through so the
                // transition resolver can use evidence as a fallback. The resolver
                // will skip unconditional transitions when gate_failed is true,
                // ensuring the agent must submit evidence when no conditional
                // transition matches.
                //
                // If neither condition holds, return GateBlocked immediately.
                //
                // A blocking decider check is the exception to the evidence
                // fallback (DESIGN-koto-decider-checks.md, Decision 3): it is
                // a veto on the agent's own work, so the agent's evidence must
                // not route past it. It blocks whatever the state accepts,
                // and `koto overrides record` is the way past.
                let decider_check_blocks = gate_results
                    .iter()
                    .any(|(name, r)| is_decider_check(name) && blocks(name, r));
                if decider_check_blocks || (template_state.accepts.is_none() && !has_gates_routing)
                {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::GateBlocked(gate_results),
                    });
                }
                gates_failed = true;
                failed_gate_results = Some(gate_results);
                // Fall through to transition resolution with gate_failed=true.
            }
        } else if let Some(port) = decider.as_deref_mut() {
            // The checks on trial aren't among the gates.
            let question_follows = port.policy().asks_on_trial(template_state);
            port.trial_checks(&state, question_follows);
        }

        // Evidence assembly (shared by steps 7 and 8)
        // Build a merged evidence Value: start with agent evidence (flat keys),
        // then layer gate output under "gates" (engine data takes precedence).
        // This allows when clauses to reference both agent-submitted fields and
        // gate output via dot-path traversal (e.g. gates.ci_check.exit_code).
        //
        // The "gates" key is reserved: handle_next rejects any --with-data
        // payload containing a top-level "gates" key (InvalidSubmission), so by
        // this point current_evidence must not contain "gates". The assert below
        // enforces this invariant in debug builds and catches any future code
        // path that bypasses the CLI check.
        debug_assert!(
            !current_evidence.contains_key("gates"),
            "invariant violated: current_evidence contains reserved key 'gates'; \
             handle_next must reject submissions with this key before reaching the advance loop"
        );
        let mut merged: serde_json::Map<String, serde_json::Value> = current_evidence
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // Only inject gate output for structured-mode states (those with at least
        // one gates.* when-clause reference). Legacy states (boolean pass/block
        // only, no gates.* routing) must not have gate output in the resolver
        // evidence map — their transitions route on agent evidence alone.
        if !gate_evidence_map.is_empty() && has_gates_routing {
            merged.insert(
                "gates".to_string(),
                serde_json::Value::Object(gate_evidence_map.clone()),
            );
        }
        let evidence_value = serde_json::Value::Object(merged);

        // Read the overlay here, after this iteration's action has run and
        // before anything routes on `vars.*`, so a value this iteration
        // produced is visible to its own when-clauses and to every iteration
        // after it. Re-read per iteration, never hoisted: hoisting it would
        // restore the stale pre-loop snapshot this exists to replace. An empty
        // overlay borrows the base map untouched.
        let workflow_variables = overlay.layered_over(&base_workflow_variables);

        // 7. skip_if evaluation
        // Evaluate skip_if conditions before falling through to transition resolution.
        // If all conditions are met, auto-transition without waiting for agent evidence.
        if let Some(skip_conditions) = &template_state.skip_if {
            if conditions_satisfied(skip_conditions, &evidence_value, &workflow_variables) {
                // Resolve which transition the skip_if fires using the assembled
                // evidence_value (which contains nested gate output under "gates").
                // Using evidence_value rather than a flat skip_conditions map ensures
                // that gates.* when-clauses resolve correctly via dot-path traversal.
                // conditions_satisfied() already verified the runtime state matches,
                // so evidence_value contains the right values for routing.
                match resolve_transition_edge(
                    template_state,
                    &evidence_value,
                    false,
                    fresh_evidence,
                    &workflow_variables,
                ) {
                    (TransitionResolution::Resolved(target), edge) => {
                        // Cycle detection BEFORE writing the event.
                        if visited.contains(&target) {
                            return Ok(AdvanceResult {
                                attempts: None,
                                advisories: Advisories::default(),
                                final_state: state,
                                advanced,
                                stop_reason: StopReason::CycleDetected { state: target },
                            });
                        }
                        // Resolve the taken edge's context_assignments; they
                        // ride the same event append as the transition.
                        let context_assignments = edge_assignments(
                            template_state,
                            edge,
                            &workflow_variables,
                            &current_evidence,
                            &gate_evidence_map,
                        );
                        // Append transitioned event.
                        let payload = EventPayload::Transitioned {
                            from: Some(state.clone()),
                            to: target.clone(),
                            condition_type: "skip_if".to_string(),
                            skip_if_matched: Some(skip_conditions.clone()),
                            context_assignments,
                            vars_matched: vars_matched_for(
                                template_state,
                                edge,
                                Some(skip_conditions),
                            ),
                        };
                        append_event(&payload).map_err(AdvanceError::PersistenceError)?;
                        visited.insert(target.clone());
                        state = target;
                        advanced = true;
                        transition_count += 1;
                        current_evidence = BTreeMap::new();
                        fresh_evidence = false;
                        continue; // Chain: re-enter loop at next state
                    }
                    _ => {
                        // skip_if couldn't resolve a unique transition — fall through to
                        // normal resolution (this should not happen if compile validation passed)
                    }
                }
            }
        }

        // 8. Resolve transition
        let (resolution, edge) = resolve_transition_edge(
            template_state,
            &evidence_value,
            gates_failed,
            fresh_evidence,
            &workflow_variables,
        );
        match resolution {
            TransitionResolution::Resolved(target) => {
                // Resolve the taken edge's context_assignments; they ride
                // the same event append as the transition (koto#204).
                let context_assignments = edge_assignments(
                    template_state,
                    edge,
                    &workflow_variables,
                    &current_evidence,
                    &gate_evidence_map,
                );
                if let Some(stop) = take_transition(
                    append_event,
                    &mut state,
                    target,
                    context_assignments,
                    vars_matched_for(template_state, edge, None),
                    &mut visited,
                    &mut advanced,
                    &mut transition_count,
                    &mut current_evidence,
                    &mut fresh_evidence,
                )? {
                    return Ok(stop);
                }
            }
            TransitionResolution::NeedsEvidence => {
                if template_state.accepts.is_some() {
                    // The state would stop for evidence here. Offer it to
                    // the decider first, when one was supplied.
                    if let Some(port) = decider.as_deref_mut() {
                        let ctx = StopContext {
                            state: &state,
                            template,
                            template_state,
                            agent_evidence: &current_evidence,
                            gates_failed,
                            evidence_value: &evidence_value,
                            variables: &workflow_variables,
                            visited: &visited,
                        };
                        if let StopOutcome::Apply {
                            target,
                            edge,
                            evidence,
                            guard,
                        } = consult_at_stop(port, &ctx, &mut consultations, append_event)?
                        {
                            // The decider's answer is the evidence that picked
                            // this edge, so its assignments resolve against it.
                            let context_assignments = edge_assignments(
                                template_state,
                                Some(edge),
                                &workflow_variables,
                                &evidence,
                                &gate_evidence_map,
                            );
                            let stop = take_transition(
                                append_event,
                                &mut state,
                                target,
                                context_assignments,
                                vars_matched_for(template_state, Some(edge), None),
                                &mut visited,
                                &mut advanced,
                                &mut transition_count,
                                &mut current_evidence,
                                &mut fresh_evidence,
                            );
                            // Released only after the transition is durable.
                            drop(guard);
                            if let Some(stop) = stop? {
                                return Ok(stop);
                            }
                            continue;
                        }
                    }
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::EvidenceRequired {
                            failed_gates: failed_gate_results,
                        },
                    });
                } else if let Some(gate_results) = failed_gate_results {
                    // No accepts block but gate(s) failed and no gates.* condition
                    // matched -- the gate itself is blocking.
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::GateBlocked(gate_results),
                    });
                } else {
                    return Ok(AdvanceResult {
                        attempts: None,
                        advisories: Advisories::default(),
                        final_state: state,
                        advanced,
                        stop_reason: StopReason::UnresolvableTransition,
                    });
                }
            }
            TransitionResolution::Ambiguous(targets) => {
                return Err(AdvanceError::AmbiguousTransition {
                    state: state.clone(),
                    targets,
                });
            }
            TransitionResolution::NoTransitions => {
                return Err(AdvanceError::DeadEndState {
                    state: state.clone(),
                });
            }
        }
    }
}

/// Take an `auto` transition from `state` to `target`: the bookkeeping the
/// `Resolved` arm and an applied decider answer share.
///
/// Refuses a target already visited in this call (returns the
/// `CycleDetected` stop, before writing anything), appends the
/// `transitioned` event with `condition_type: "auto"` and the taken edge's
/// resolved `context_assignments`, records the visit, counts the
/// transition, and starts the next state with no evidence.
#[allow(clippy::too_many_arguments)]
fn take_transition<F>(
    append_event: &mut F,
    state: &mut String,
    target: String,
    context_assignments: Option<BTreeMap<String, String>>,
    vars_matched: Option<BTreeMap<String, String>>,
    visited: &mut HashSet<String>,
    advanced: &mut bool,
    transition_count: &mut usize,
    current_evidence: &mut BTreeMap<String, serde_json::Value>,
    fresh_evidence: &mut bool,
) -> Result<Option<AdvanceResult>, AdvanceError>
where
    F: FnMut(&EventPayload) -> Result<(), String>,
{
    // Check for cycle before transitioning.
    if visited.contains(&target) {
        return Ok(Some(AdvanceResult {
            attempts: None,
            advisories: Advisories::default(),
            final_state: state.clone(),
            advanced: *advanced,
            stop_reason: StopReason::CycleDetected { state: target },
        }));
    }

    let payload = EventPayload::Transitioned {
        from: Some(state.clone()),
        to: target.clone(),
        condition_type: "auto".to_string(),
        skip_if_matched: None,
        context_assignments,
        vars_matched,
    };
    append_event(&payload).map_err(AdvanceError::PersistenceError)?;

    visited.insert(target.clone());
    *state = target;
    *advanced = true;
    *transition_count += 1;
    // Fresh epoch: auto-advanced states have no evidence.
    *current_evidence = BTreeMap::new();
    *fresh_evidence = false;
    Ok(None)
}

/// Traverse a nested `serde_json::Value` using a dot-separated path.
///
/// Each segment of `path` is split on `.` and used as a key into the current
/// JSON object. Returns `None` if any segment is missing, if an intermediate
/// value is not an object, or if `path` is empty.
///
/// Single-segment paths behave identically to a direct `.get()` call, so flat
/// evidence keys work without any changes at call sites.
///
/// # Examples
///
/// ```ignore
/// let v = serde_json::json!({"gates": {"ci": {"exit_code": 0}}});
/// assert_eq!(resolve_value(&v, "gates.ci.exit_code"), Some(&serde_json::json!(0)));
/// assert_eq!(resolve_value(&v, "gates.ci.missing"), None);
/// ```
fn resolve_value<'a>(root: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    if path.is_empty() {
        return None;
    }
    let mut current = root;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

/// Evaluate whether all skip_if conditions are satisfied.
///
/// Returns `true` only when every key-value pair in `conditions` is matched
/// against the current engine state (merged evidence + variables).
///
/// Matching rules:
/// - **`vars.NAME`** — evaluated by `vars_condition_holds` against the
///   `variables` map, the same helper transition resolution uses:
///   `{is_set: bool}` compares "has a non-empty value" with the bool, and a
///   string holds when the variable's value equals it exactly. A `vars.*` key
///   never reads `merged_evidence`.
/// - **all other keys** — dot-path lookup in `merged_evidence` using
///   `resolve_value`, compared with JSON equality. Gate keys like
///   `gates.ci.exit_code` require the nested gate structure in `merged_evidence`
///   (built from `gate_evidence_map` before this function is called).
///
/// Note: the compile-time analogue `skip_if_matches_when` in `src/template/types.rs`
/// uses a flat `BTreeMap::get()` lookup rather than dot-path traversal because
/// compile time has no nested gate output — both maps are flat. At runtime,
/// gate output arrives as nested JSON, so dot-path traversal is needed here.
fn conditions_satisfied(
    conditions: &std::collections::BTreeMap<String, serde_json::Value>,
    merged_evidence: &serde_json::Value,
    variables: &std::collections::HashMap<String, String>,
) -> bool {
    conditions.iter().all(|(key, expected)| {
        if let Some(var_name) = key.strip_prefix(VARS_PREFIX) {
            return vars_condition_holds(var_name, expected, variables);
        }
        resolve_value(merged_evidence, key) == Some(expected)
    })
}

/// Resolve which transition to take from a state given current evidence.
///
/// Resolution algorithm:
/// 1. Collect conditional transitions (those with `when: Some(...)`)
/// 2. For each, check if ALL `when` fields match the evidence (exact JSON equality)
///    using dot-path traversal so nested keys like `gates.ci.exit_code` work
/// 3. If exactly one matches, return `Resolved(target)`
/// 4. If multiple match, return `Ambiguous(targets)`
/// 5. If none match and an unconditional transition exists:
///    - If `gate_failed` is false, return `Resolved(fallback)` (auto-advance)
///    - If `gate_failed` is true, return `NeedsEvidence` (require evidence before advancing)
/// 6. If none match and no unconditional fallback, return `NeedsEvidence`
/// 7. If no transitions at all, return `NoTransitions`
///
/// The `gate_failed` parameter prevents unconditional transitions from firing when
/// the engine fell through from a gate failure. Without this, states with both gates
/// and accepts blocks would auto-advance via the unconditional fallback even when
/// gates fail — defeating the evidence-fallback mechanism.
///
/// The `fresh_evidence` parameter prevents unconditional transitions from firing when
/// a state is entered via auto-advance with no agent evidence. Without this, states
/// with both conditional and unconditional transitions would silently bypass their
/// directive when reached via chaining (skip_if or unconditional auto-advance).
/// Pure-routing states (only unconditional transitions, no conditional) are not
/// affected because `has_conditional` will be false.
pub fn resolve_transition(
    template_state: &TemplateState,
    evidence: &serde_json::Value,
    gate_failed: bool,
    fresh_evidence: bool,
    variables: &std::collections::HashMap<String, String>,
) -> TransitionResolution {
    resolve_transition_edge(
        template_state,
        evidence,
        gate_failed,
        fresh_evidence,
        variables,
    )
    .0
}

/// [`resolve_transition`], plus the index of the edge that resolved.
///
/// The target alone does not identify an edge: two guarded edges may share a
/// target and carry different `context_assignments`, and only the taken one's
/// may be written. The index is `Some` exactly when the resolution is
/// `Resolved`.
fn resolve_transition_edge(
    template_state: &TemplateState,
    evidence: &serde_json::Value,
    gate_failed: bool,
    fresh_evidence: bool,
    variables: &std::collections::HashMap<String, String>,
) -> (TransitionResolution, Option<usize>) {
    if template_state.transitions.is_empty() {
        return (TransitionResolution::NoTransitions, None);
    }

    let conditional_matches = conditional_match_indices(template_state, evidence, variables);
    let has_conditional = template_state.transitions.iter().any(|t| t.when.is_some());
    let unconditional_target: Option<usize> = template_state
        .transitions
        .iter()
        .enumerate()
        .filter(|(_, t)| t.when.is_none())
        .map(|(index, _)| index)
        .next_back();

    let target_of = |index: usize| template_state.transitions[index].target.clone();
    match conditional_matches.len() {
        1 => (
            TransitionResolution::Resolved(target_of(conditional_matches[0])),
            Some(conditional_matches[0]),
        ),
        n if n > 1 => (
            TransitionResolution::Ambiguous(
                conditional_matches.into_iter().map(target_of).collect(),
            ),
            None,
        ),
        _ => {
            // No conditional match.
            if let Some(fallback) = unconditional_target {
                if gate_failed || (!fresh_evidence && has_conditional) {
                    // Two cases where we must not fire the unconditional fallback:
                    // 1. Gate failed — require evidence for override or recovery input.
                    // 2. Entered via auto-advance (no fresh evidence) and the state has
                    //    conditional transitions — the agent hasn't had a chance to submit
                    //    evidence yet; firing now would silently bypass the directive.
                    //    Pure-routing states (unconditional only) are unaffected because
                    //    has_conditional is false.
                    (TransitionResolution::NeedsEvidence, None)
                } else {
                    (
                        TransitionResolution::Resolved(target_of(fallback)),
                        Some(fallback),
                    )
                }
            } else if has_conditional {
                (TransitionResolution::NeedsEvidence, None)
            } else {
                // All transitions are unconditional (shouldn't happen with valid templates,
                // but handle gracefully).
                (TransitionResolution::NoTransitions, None)
            }
        }
    }
}

/// Whether a state routes on gate output: some transition's `when` clause, or
/// its `skip_if`, reads a `gates.*` key.
///
/// A state that does not is a legacy state, where gates only pass or block.
pub(crate) fn state_routes_on_gates(template_state: &TemplateState) -> bool {
    let prefix = format!("{}.", GATES_EVIDENCE_NAMESPACE);
    template_state.transitions.iter().any(|t| {
        t.when
            .as_ref()
            .is_some_and(|w| w.keys().any(|k| k.starts_with(&prefix)))
    }) || template_state
        .skip_if
        .as_ref()
        .is_some_and(|s| s.keys().any(|k| k.starts_with(&prefix)))
}

/// How one edge of a state depends on one of its gates, in the terms the
/// advance loop applies. Returned by `edge_gate_dependence`.
enum EdgeGateDependence {
    /// The edge does not depend on the gate.
    None,
    /// The edge fires only when the gate's outcome is `passed`.
    MustPass,
    /// The edge's `when` clause reads `gates.<gate>.*`; it fires only when
    /// those entries match the gate's real output, whatever the outcome.
    MustMatchOutput,
}

fn edge_gate_dependence(
    template_state: &TemplateState,
    index: usize,
    gate: &str,
) -> EdgeGateDependence {
    let transition = &template_state.transitions[index];
    let Some(when) = &transition.when else {
        // A failing gate keeps the loop's resolver from firing an
        // unconditional fallback.
        return EdgeGateDependence::MustPass;
    };
    let prefix = format!("{}.{}.", GATES_EVIDENCE_NAMESPACE, gate);
    if when.keys().any(|k| k.starts_with(&prefix)) {
        return EdgeGateDependence::MustMatchOutput;
    }
    if template_state.accepts.is_none() && !state_routes_on_gates(template_state) {
        // A legacy state with nothing to accept blocks on any failing gate
        // before transitions are looked at.
        return EdgeGateDependence::MustPass;
    }
    EdgeGateDependence::None
}

/// The `overridable: false` gates a directed transition (`koto next --to`)
/// from `template_state` to `target` must evaluate before it proceeds.
///
/// A gate is included when at least one edge to `target` depends on it the way
/// the advance loop would: the edge's `when` clause reads `gates.<name>.*`, the
/// edge is unconditional, or the state is a legacy state with no `accepts`, where
/// a failing gate blocks every edge. Overridable gates are never included, so
/// `--to` still skips them. Empty for a state with no such gate, which is every
/// state that does not declare `overridable: false` (Issue #251).
pub(crate) fn directed_target_guard_gates(
    template_state: &TemplateState,
    target: &str,
) -> BTreeMap<String, crate::template::types::Gate> {
    let mut guards = BTreeMap::new();
    for (index, transition) in template_state.transitions.iter().enumerate() {
        if transition.target != target {
            continue;
        }
        let mut edge_guards = 0;
        for (name, gate) in &template_state.gates {
            if gate.overridable {
                continue;
            }
            if !matches!(
                edge_gate_dependence(template_state, index, name),
                EdgeGateDependence::None
            ) {
                guards.insert(name.clone(), gate.clone());
                edge_guards += 1;
            }
        }
        // An edge to the target that depends on no such gate can never be
        // blocked, so nothing needs to run: return before any gate is
        // evaluated, and before one can refuse on an unset capture.
        if edge_guards == 0 {
            return BTreeMap::new();
        }
    }
    guards
}

/// The overridable gates a directed transition (`koto next --to`) from
/// `state` to `target` moves past without their having passed: the gates
/// every edge to `target` depends on (as [`directed_target_guard_gates`]
/// reads dependence), whose latest `gate_evaluated` in the current visit to
/// `state` isn't `passed`, or which have none, and which no
/// `gate_override_recorded` in the visit already let past. Sorted; empty
/// when an edge to `target` depends on no overridable gate, so a `--to`
/// that passes no gate records no gate pass (decision record, R24).
pub(crate) fn directed_target_skipped_gates(
    template_state: &TemplateState,
    state: &str,
    target: &str,
    events: &[Event],
) -> Vec<String> {
    let mut depended = BTreeSet::new();
    for (index, transition) in template_state.transitions.iter().enumerate() {
        if transition.target != target {
            continue;
        }
        let edge: Vec<&String> = template_state
            .gates
            .iter()
            .filter(|(name, gate)| {
                gate.overridable
                    && !matches!(
                        edge_gate_dependence(template_state, index, name),
                        EdgeGateDependence::None
                    )
            })
            .map(|(name, _)| name)
            .collect();
        if edge.is_empty() {
            return Vec::new();
        }
        depended.extend(edge.into_iter().cloned());
    }
    let visit_start = events
        .iter()
        .rposition(|e| match &e.payload {
            EventPayload::Transitioned { to, .. }
            | EventPayload::DirectedTransition { to, .. }
            | EventPayload::Rewound { to, .. } => to == state,
            _ => false,
        })
        .map_or(0, |i| i + 1);
    let visit = &events[visit_start..];
    depended
        .into_iter()
        .filter(|gate| {
            let overridden = visit.iter().any(|e| {
                matches!(&e.payload, EventPayload::GateOverrideRecorded { state: s, gate: g, .. }
                    if s == state && g == gate)
            });
            let passed = visit.iter().rev().find_map(|e| match &e.payload {
                EventPayload::GateEvaluated {
                    state: s,
                    gate: g,
                    outcome,
                    ..
                } if s == state && g == gate => Some(outcome == "passed"),
                _ => None,
            });
            !overridden && passed != Some(true)
        })
        .collect()
}

/// The gates that refuse a directed transition to `target`, given the real
/// results of the gates [`directed_target_guard_gates`] returned.
///
/// An edge is blocked by a guard gate whose condition on it does not hold: the
/// outcome is not `passed` for an edge that needs the gate to pass, or the
/// `gates.<name>.*` entries of its `when` clause do not match the gate's
/// output. The second is what keeps an edge that routes on a gate *failing*
/// (`gates.ci.exit_code: 1`) open while the gate fails. `--to` is refused only
/// when every edge to `target` is blocked, and the result names each gate
/// blocking one; an empty result means proceed. A guard gate missing from
/// `results` counts as blocking.
pub(crate) fn directed_target_blockers(
    template_state: &TemplateState,
    target: &str,
    results: &BTreeMap<String, StructuredGateResult>,
) -> Vec<String> {
    let mut blockers: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (index, transition) in template_state.transitions.iter().enumerate() {
        if transition.target != target {
            continue;
        }
        let mut edge_blockers = Vec::new();
        for (name, gate) in &template_state.gates {
            if gate.overridable {
                continue;
            }
            let dependence = edge_gate_dependence(template_state, index, name);
            let holds = match (&dependence, results.get(name)) {
                (EdgeGateDependence::None, _) => true,
                (_, None) => false,
                (EdgeGateDependence::MustPass, Some(result)) => {
                    matches!(result.outcome, GateOutcome::Passed)
                }
                (EdgeGateDependence::MustMatchOutput, Some(result)) => {
                    let prefix = format!("{}.{}.", GATES_EVIDENCE_NAMESPACE, name);
                    let mut gates = serde_json::Map::new();
                    gates.insert(name.clone(), result.output.clone());
                    let mut evidence = serde_json::Map::new();
                    evidence.insert(
                        GATES_EVIDENCE_NAMESPACE.to_string(),
                        serde_json::Value::Object(gates),
                    );
                    let evidence = serde_json::Value::Object(evidence);
                    // Only `gates.<name>.*` keys are checked, so no `vars.*`
                    // matcher can reach the empty variable map.
                    let no_variables = std::collections::HashMap::new();
                    transition
                        .when
                        .iter()
                        .flatten()
                        .filter(|(key, _)| key.starts_with(&prefix))
                        .all(|(key, expected)| {
                            condition_holds(key, expected, &evidence, &no_variables)
                        })
                }
            };
            if !holds {
                edge_blockers.push(name.clone());
            }
        }
        if edge_blockers.is_empty() {
            return Vec::new();
        }
        blockers.extend(edge_blockers);
    }
    blockers.into_iter().collect()
}

/// Resolve the `context_assignments` of the edge at `edge`, if any.
///
/// `None` when no edge resolved or the edge declares no assignments, so the
/// `Transitioned` event omits the field.
fn edge_assignments(
    template_state: &TemplateState,
    edge: Option<usize>,
    variables: &std::collections::HashMap<String, String>,
    evidence: &BTreeMap<String, serde_json::Value>,
    gates: &serde_json::Map<String, serde_json::Value>,
) -> Option<BTreeMap<String, String>> {
    let transition = template_state.transitions.get(edge?)?;
    crate::template::assignments::resolve_assignments(
        transition,
        &crate::template::assignments::AssignmentInputs {
            variables,
            evidence,
            gates,
        },
    )
}

/// Targets of every conditional transition (one with a `when`) whose
/// conditions all match `evidence` and `variables`, in declaration order.
///
/// The unconditional fallback is never included, which is the point:
/// [`resolve_transition`] returns `Resolved` for a fallback too, so a
/// caller that needs to know whether evidence itself picked a route (the
/// decider arm) asks here instead.
pub fn conditional_matches(
    template_state: &TemplateState,
    evidence: &serde_json::Value,
    variables: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    conditional_match_indices(template_state, evidence, variables)
        .into_iter()
        .map(|i| template_state.transitions[i].target.clone())
        .collect()
}

/// [`conditional_matches`] as indices into `template_state.transitions`, so
/// a caller can inspect the matched transition itself.
pub(crate) fn conditional_match_indices(
    template_state: &TemplateState,
    evidence: &serde_json::Value,
    variables: &std::collections::HashMap<String, String>,
) -> Vec<usize> {
    let mut matches: Vec<usize> = Vec::new();
    for (index, transition) in template_state.transitions.iter().enumerate() {
        if let Some(conditions) = &transition.when {
            let all_match = conditions
                .iter()
                .all(|(field, expected)| condition_holds(field, expected, evidence, variables));
            if all_match {
                matches.push(index);
            }
        }
    }
    matches
}

/// Whether one `when` entry holds against the resolver's merged evidence.
///
/// The single definition of a condition's match, shared by transition
/// resolution and the `koto next --to` guard, so a matcher form added here
/// applies to both.
fn condition_holds(
    field: &str,
    expected: &serde_json::Value,
    evidence: &serde_json::Value,
    variables: &std::collections::HashMap<String, String>,
) -> bool {
    // Issue #11: `evidence.<field>: present` matches when the
    // agent-submitted evidence map contains `<field>` as a
    // top-level key. The resolver's evidence map is built from
    // the events since the last Transitioned event, so this
    // reflects "any event since the last state transition".
    let evidence_prefix = format!("{}.", EVIDENCE_NAMESPACE);
    if is_present_matcher(expected) && field.starts_with(&evidence_prefix) {
        let inner = &field[evidence_prefix.len()..];
        return !inner.is_empty()
            && evidence
                .as_object()
                .is_some_and(|obj| obj.contains_key(inner));
    }
    if let Some(var_name) = field.strip_prefix(VARS_PREFIX) {
        return vars_condition_holds(var_name, expected, variables);
    }
    resolve_value(evidence, field) == Some(expected)
}

/// Whether a `vars.<name>` condition holds against the variable map.
///
/// The one definition both evaluators share: `condition_holds` (transition
/// resolution) and [`conditions_satisfied`] (`skip_if`).
///
/// - `{is_set: bool}` (Issue #141) holds when "the variable has a non-empty
///   value" equals the bool.
/// - a string holds when the variable's value is exactly that string. An
///   empty or missing variable matches no string.
/// - anything else holds never. A `vars.*` key never reads submitted
///   evidence, so a payload shaped like `{"vars": {...}}` can't satisfy it.
fn vars_condition_holds(
    var_name: &str,
    expected: &serde_json::Value,
    variables: &std::collections::HashMap<String, String>,
) -> bool {
    if let Some(expected_set) = is_is_set_matcher(expected) {
        let is_set = variables
            .get(var_name)
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        return is_set == expected_set;
    }
    match vars_value_matcher(expected) {
        Some(want) => variables
            .get(var_name)
            .is_some_and(|have| !have.is_empty() && have == want),
        None => false,
    }
}

/// The value conditions (`vars.NAME: <string>`) in `conditions`, as the
/// `vars_matched` map a `transitioned` event records: each variable name
/// mapped to the value the condition names. `is_set` conditions are left out.
fn value_conditions(
    conditions: Option<&BTreeMap<String, serde_json::Value>>,
    into: &mut BTreeMap<String, String>,
) {
    for (field, expected) in conditions.into_iter().flatten() {
        if let (Some(name), Some(value)) = (
            field.strip_prefix(VARS_PREFIX),
            vars_value_matcher(expected),
        ) {
            into.insert(name.to_string(), value.to_string());
        }
    }
}

/// The `vars_matched` record for the edge a transition took, plus the
/// `skip_if` map when a `skip_if` fired it. `None` when neither holds a
/// value condition, so the field stays off every other transition.
fn vars_matched_for(
    template_state: &TemplateState,
    edge: Option<usize>,
    skip_conditions: Option<&BTreeMap<String, serde_json::Value>>,
) -> Option<BTreeMap<String, String>> {
    let mut matched = BTreeMap::new();
    let when = edge
        .and_then(|index| template_state.transitions.get(index))
        .and_then(|t| t.when.as_ref());
    value_conditions(when, &mut matched);
    value_conditions(skip_conditions, &mut matched);
    if matched.is_empty() {
        None
    } else {
        Some(matched)
    }
}

/// Merge evidence from the current epoch's `evidence_submitted` events.
///
/// Returns a single map where later submissions for the same field override
/// earlier ones (last-write-wins within the epoch).
pub fn merge_epoch_evidence(events: &[Event]) -> BTreeMap<String, serde_json::Value> {
    let mut merged = BTreeMap::new();
    for event in events {
        if let EventPayload::EvidenceSubmitted { fields, .. } = &event.payload {
            for (key, value) in fields {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::types::Transition;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;

    fn make_state(transitions: Vec<Transition>) -> TemplateState {
        TemplateState {
            directive: "test".to_string(),
            details: String::new(),
            transitions,
            terminal: false,
            gates: BTreeMap::new(),
            accepts: None,
            integration: None,
            default_action: None,
            materialize_children: None,
            failure: false,
            skipped_marker: false,
            skip_if: None,
            result: None,
            clear_on_entry: Vec::new(),
            directive_rules: Vec::new(),
            wait: Vec::new(),
            title: None,
        }
    }

    fn unconditional(target: &str) -> Transition {
        Transition {
            target: target.to_string(),
            when: None,
            context_assignments: Default::default(),
        }
    }

    fn conditional(target: &str, conditions: Vec<(&str, serde_json::Value)>) -> Transition {
        let mut when = BTreeMap::new();
        for (k, v) in conditions {
            when.insert(k.to_string(), v);
        }
        Transition {
            target: target.to_string(),
            when: Some(when),
            context_assignments: Default::default(),
        }
    }

    fn make_accepts(
        fields: Vec<&str>,
    ) -> Option<BTreeMap<String, crate::template::types::FieldSchema>> {
        let mut map = BTreeMap::new();
        for field in fields {
            map.insert(
                field.to_string(),
                crate::template::types::FieldSchema {
                    field_type: "string".to_string(),
                    required: true,
                    values: vec![],
                    description: String::new(),
                    decider: None,
                    classifier: None,
                },
            );
        }
        Some(map)
    }

    fn make_template(states: Vec<(&str, TemplateState)>) -> CompiledTemplate {
        let mut state_map = BTreeMap::new();
        let initial = states
            .first()
            .map(|(name, _)| name.to_string())
            .unwrap_or_default();
        for (name, state) in states {
            state_map.insert(name.to_string(), state);
        }
        CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            description: String::new(),
            initial_state: initial,
            variables: BTreeMap::new(),
            states: state_map,
        }
    }

    fn noop_gates(
        _gates: &BTreeMap<String, crate::template::types::Gate>,
    ) -> Result<BTreeMap<String, StructuredGateResult>, GateRefusal> {
        Ok(BTreeMap::new())
    }

    fn unavailable_integration(_name: &str) -> Result<serde_json::Value, IntegrationError> {
        Err(IntegrationError::Unavailable)
    }

    fn noop_action(
        _state: &str,
        _action: &crate::template::types::ActionDecl,
        _has_evidence: bool,
    ) -> ActionResult {
        ActionResult::Skipped
    }

    // -----------------------------------------------------------------------
    // resolve_transition tests
    // -----------------------------------------------------------------------

    /// Wrap a BTreeMap as a serde_json::Value::Object for resolve_transition.
    fn as_evidence(m: BTreeMap<String, serde_json::Value>) -> serde_json::Value {
        serde_json::to_value(m).unwrap()
    }

    #[test]
    fn unconditional_transition_resolves() {
        let state = make_state(vec![unconditional("next")]);
        let evidence = as_evidence(BTreeMap::new());
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("next".to_string())
        );
    }

    #[test]
    fn conditional_matches_excludes_the_unconditional_fallback() {
        let state = make_state(vec![
            conditional("approved", vec![("decision", serde_json::json!("approve"))]),
            unconditional("fallback"),
        ]);
        let mut m = BTreeMap::new();
        m.insert("decision".to_string(), serde_json::json!("reject"));
        let evidence = as_evidence(m);
        // resolve_transition takes the fallback...
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("fallback".to_string())
        );
        // ...but no conditional transition matched.
        assert!(conditional_matches(&state, &evidence, &HashMap::new()).is_empty());

        let mut m = BTreeMap::new();
        m.insert("decision".to_string(), serde_json::json!("approve"));
        assert_eq!(
            conditional_matches(&state, &as_evidence(m), &HashMap::new()),
            vec!["approved".to_string()]
        );
    }

    #[test]
    fn single_conditional_match() {
        let state = make_state(vec![conditional(
            "approved",
            vec![("decision", serde_json::json!("approve"))],
        )]);
        let mut m = BTreeMap::new();
        m.insert("decision".to_string(), serde_json::json!("approve"));
        let evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("approved".to_string())
        );
    }

    #[test]
    fn conditional_with_fallback_match_wins() {
        let state = make_state(vec![
            conditional("approved", vec![("decision", serde_json::json!("approve"))]),
            unconditional("fallback"),
        ]);
        let mut m = BTreeMap::new();
        m.insert("decision".to_string(), serde_json::json!("approve"));
        let evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("approved".to_string())
        );
    }

    #[test]
    fn conditional_no_match_falls_to_unconditional() {
        let state = make_state(vec![
            conditional("approved", vec![("decision", serde_json::json!("approve"))]),
            unconditional("fallback"),
        ]);
        let mut m = BTreeMap::new();
        m.insert("decision".to_string(), serde_json::json!("reject"));
        let evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("fallback".to_string())
        );
    }

    #[test]
    fn multiple_conditional_matches_returns_ambiguous() {
        let state = make_state(vec![
            conditional("target_a", vec![("x", serde_json::json!(1))]),
            conditional("target_b", vec![("x", serde_json::json!(1))]),
        ]);
        let mut m = BTreeMap::new();
        m.insert("x".to_string(), serde_json::json!(1));
        let evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Ambiguous(vec!["target_a".to_string(), "target_b".to_string()])
        );
    }

    #[test]
    fn no_transitions_returns_no_transitions() {
        let state = make_state(vec![]);
        let evidence = as_evidence(BTreeMap::new());
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NoTransitions
        );
    }

    #[test]
    fn no_match_no_fallback_returns_needs_evidence() {
        let state = make_state(vec![
            conditional("approved", vec![("decision", serde_json::json!("approve"))]),
            conditional("rejected", vec![("decision", serde_json::json!("reject"))]),
        ]);
        // Empty evidence -- no match.
        let evidence = as_evidence(BTreeMap::new());
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
    }

    #[test]
    fn multi_field_condition_requires_all_match() {
        let state = make_state(vec![conditional(
            "target",
            vec![("a", serde_json::json!("x")), ("b", serde_json::json!("y"))],
        )]);

        // Only one field matches -- should not resolve.
        let mut m = BTreeMap::new();
        m.insert("a".to_string(), serde_json::json!("x"));
        let evidence = as_evidence(m.clone());
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );

        // Both fields match.
        m.insert("b".to_string(), serde_json::json!("y"));
        let evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("target".to_string())
        );
    }

    #[test]
    fn gate_failed_skips_unconditional_fallback() {
        // State with a conditional transition and an unconditional fallback.
        // When gate_failed=false, the unconditional fires. When gate_failed=true,
        // it returns NeedsEvidence instead.
        let state = make_state(vec![
            conditional(
                "next_state",
                vec![("status", serde_json::json!("completed"))],
            ),
            unconditional("fallback_state"),
        ]);

        let evidence = as_evidence(BTreeMap::new()); // no evidence

        // gate_failed=false: unconditional fallback fires
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("fallback_state".to_string())
        );

        // gate_failed=true: unconditional fallback skipped, needs evidence
        assert_eq!(
            resolve_transition(&state, &evidence, true, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );

        // gate_failed=true but evidence matches conditional: resolves normally
        let mut m = BTreeMap::new();
        m.insert("status".to_string(), serde_json::json!("completed"));
        let with_evidence = as_evidence(m);
        assert_eq!(
            resolve_transition(&state, &with_evidence, true, true, &HashMap::new()),
            TransitionResolution::Resolved("next_state".to_string())
        );
    }

    #[test]
    fn dot_path_traversal_on_nested_gate_data() {
        // gate output is nested under "gates.ci_check" -- when clause uses
        // dot-path "gates.ci_check.exit_code"
        let state = make_state(vec![
            conditional(
                "success",
                vec![("gates.ci_check.exit_code", serde_json::json!(0))],
            ),
            conditional(
                "failed",
                vec![("gates.ci_check.exit_code", serde_json::json!(1))],
            ),
        ]);

        // Evidence with nested gate output matching success condition
        let evidence = serde_json::json!({
            "gates": {
                "ci_check": {
                    "exit_code": 0,
                    "error": ""
                }
            }
        });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("success".to_string())
        );

        // Non-zero exit code routes to failed
        let evidence_fail = serde_json::json!({
            "gates": {
                "ci_check": {
                    "exit_code": 1,
                    "error": "lint failed"
                }
            }
        });
        assert_eq!(
            resolve_transition(&state, &evidence_fail, false, true, &HashMap::new()),
            TransitionResolution::Resolved("failed".to_string())
        );
    }

    #[test]
    fn dot_path_missing_segment_returns_none() {
        // when clause references a nested path that does not exist in evidence
        let state = make_state(vec![conditional(
            "target",
            vec![("gates.ci.exit_code", serde_json::json!(0))],
        )]);

        // Evidence without the "gates" key at all
        let evidence = serde_json::json!({ "mode": "issue_backed" });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );

        // Evidence with "gates" but missing the "ci" sub-key
        let evidence_partial = serde_json::json!({ "gates": { "lint": { "exit_code": 0 } } });
        assert_eq!(
            resolve_transition(&state, &evidence_partial, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
    }

    #[test]
    fn mixed_gate_and_flat_evidence() {
        // when clause mixes a dot-path gate key with a flat agent-evidence key
        let state = make_state(vec![
            conditional(
                "approved",
                vec![
                    ("gates.ci.exit_code", serde_json::json!(0)),
                    ("decision", serde_json::json!("approve")),
                ],
            ),
            unconditional("pending"),
        ]);

        // Both conditions satisfied
        let evidence_both = serde_json::json!({
            "gates": { "ci": { "exit_code": 0, "error": "" } },
            "decision": "approve"
        });
        assert_eq!(
            resolve_transition(&state, &evidence_both, false, true, &HashMap::new()),
            TransitionResolution::Resolved("approved".to_string())
        );

        // Only gate satisfied, no agent decision yet -- falls through to unconditional
        let evidence_gate_only = serde_json::json!({
            "gates": { "ci": { "exit_code": 0, "error": "" } }
        });
        assert_eq!(
            resolve_transition(&state, &evidence_gate_only, false, true, &HashMap::new()),
            TransitionResolution::Resolved("pending".to_string())
        );

        // Only decision provided, gate output missing -- falls through to unconditional
        let evidence_decision_only = serde_json::json!({ "decision": "approve" });
        assert_eq!(
            resolve_transition(
                &state,
                &evidence_decision_only,
                false,
                true,
                &HashMap::new()
            ),
            TransitionResolution::Resolved("pending".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // Issue #11: evidence.<field>: present matcher
    // -----------------------------------------------------------------------

    #[test]
    fn present_matcher_fires_when_field_submitted() {
        // Template routes on evidence.retry_failed: present and should transition
        // only when the field is submitted.
        let state = make_state(vec![
            conditional(
                "retry",
                vec![("evidence.retry_failed", serde_json::json!("present"))],
            ),
            conditional("complete", vec![("status", serde_json::json!("done"))]),
        ]);

        // retry_failed submitted (value irrelevant to the matcher) -> routes to retry.
        let evidence = serde_json::json!({ "retry_failed": ["task-1"] });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("retry".to_string())
        );

        // retry_failed with a different payload shape still fires.
        let evidence_bool = serde_json::json!({ "retry_failed": true });
        assert_eq!(
            resolve_transition(&state, &evidence_bool, false, true, &HashMap::new()),
            TransitionResolution::Resolved("retry".to_string())
        );
    }

    #[test]
    fn present_matcher_does_not_fire_without_field() {
        // Same template — but only an unrelated evidence key is submitted. The
        // present matcher must not fire, and no other conditional matches, so
        // the result is NeedsEvidence.
        let state = make_state(vec![
            conditional(
                "retry",
                vec![("evidence.retry_failed", serde_json::json!("present"))],
            ),
            conditional("complete", vec![("status", serde_json::json!("done"))]),
        ]);

        let evidence = serde_json::json!({ "status": "pending" });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
    }

    #[test]
    fn present_matcher_empty_field_name_does_not_match() {
        // `evidence.` (empty suffix) must not spuriously match any submission.
        let state = make_state(vec![conditional(
            "target",
            vec![("evidence.", serde_json::json!("present"))],
        )]);

        let evidence = serde_json::json!({ "retry_failed": ["task-1"] });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
    }

    #[test]
    fn value_equality_matchers_still_work_after_present_added() {
        // Regression guard: the classic scalar-equality path must still resolve
        // when the evaluator encounters a non-"present" value, even alongside a
        // transition that uses the new present matcher.
        let state = make_state(vec![
            conditional(
                "retry",
                vec![("evidence.retry_failed", serde_json::json!("present"))],
            ),
            conditional("complete", vec![("status", serde_json::json!("done"))]),
        ]);

        // Only the value-equality branch matches.
        let evidence = serde_json::json!({ "status": "done" });
        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &HashMap::new()),
            TransitionResolution::Resolved("complete".to_string())
        );

        // Value-equality miss still returns NeedsEvidence.
        let evidence_miss = serde_json::json!({ "status": "pending" });
        assert_eq!(
            resolve_transition(&state, &evidence_miss, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
    }

    // -----------------------------------------------------------------------
    // Issue #141: vars.<name>: {is_set: bool} matcher
    // -----------------------------------------------------------------------

    #[test]
    fn vars_is_set_true_matches_when_variable_present() {
        let state = make_state(vec![
            conditional(
                "with_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": true}))],
            ),
            conditional(
                "without_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": false}))],
            ),
        ]);

        let evidence = as_evidence(BTreeMap::new());
        let mut vars = HashMap::new();
        vars.insert("SHARED_BRANCH".to_string(), "feature/foo".to_string());

        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &vars),
            TransitionResolution::Resolved("with_branch".to_string())
        );
    }

    #[test]
    fn vars_is_set_false_matches_when_variable_absent() {
        let state = make_state(vec![
            conditional(
                "with_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": true}))],
            ),
            conditional(
                "without_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": false}))],
            ),
        ]);

        let evidence = as_evidence(BTreeMap::new());
        let vars = HashMap::new(); // no variables

        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &vars),
            TransitionResolution::Resolved("without_branch".to_string())
        );
    }

    #[test]
    fn vars_is_set_false_matches_when_variable_empty() {
        // An empty string counts as "not set" for is_set purposes.
        let state = make_state(vec![
            conditional(
                "with_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": true}))],
            ),
            conditional(
                "without_branch",
                vec![("vars.SHARED_BRANCH", serde_json::json!({"is_set": false}))],
            ),
        ]);

        let evidence = as_evidence(BTreeMap::new());
        let mut vars = HashMap::new();
        vars.insert("SHARED_BRANCH".to_string(), String::new());

        assert_eq!(
            resolve_transition(&state, &evidence, false, true, &vars),
            TransitionResolution::Resolved("without_branch".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // merge_epoch_evidence tests
    // -----------------------------------------------------------------------

    #[test]
    fn merge_evidence_last_write_wins() {
        let events = vec![
            Event {
                seq: 1,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                event_type: "evidence_submitted".to_string(),
                payload: EventPayload::EvidenceSubmitted {
                    state: "verify".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("decision".to_string(), serde_json::json!("reject"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                idempotency_hash: None,
            },
            Event {
                seq: 2,
                timestamp: "2026-01-01T00:00:01Z".to_string(),
                event_type: "evidence_submitted".to_string(),
                payload: EventPayload::EvidenceSubmitted {
                    state: "verify".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("decision".to_string(), serde_json::json!("approve"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                idempotency_hash: None,
            },
        ];

        let merged = merge_epoch_evidence(&events);
        assert_eq!(merged.get("decision"), Some(&serde_json::json!("approve")));
    }

    #[test]
    fn merge_evidence_preserves_different_fields() {
        let events = vec![
            Event {
                seq: 1,
                timestamp: "2026-01-01T00:00:00Z".to_string(),
                event_type: "evidence_submitted".to_string(),
                payload: EventPayload::EvidenceSubmitted {
                    state: "review".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("quality".to_string(), serde_json::json!("good"));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                idempotency_hash: None,
            },
            Event {
                seq: 2,
                timestamp: "2026-01-01T00:00:01Z".to_string(),
                event_type: "evidence_submitted".to_string(),
                payload: EventPayload::EvidenceSubmitted {
                    state: "review".to_string(),
                    fields: {
                        let mut m = HashMap::new();
                        m.insert("coverage".to_string(), serde_json::json!(85));
                        m
                    },
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                idempotency_hash: None,
            },
        ];

        let merged = merge_epoch_evidence(&events);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged.get("quality"), Some(&serde_json::json!("good")));
        assert_eq!(merged.get("coverage"), Some(&serde_json::json!(85)));
    }

    #[test]
    fn merge_evidence_ignores_non_evidence_events() {
        let events = vec![Event {
            seq: 1,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "transitioned".to_string(),
            payload: EventPayload::Transitioned {
                from: Some("a".to_string()),
                to: "b".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
            idempotency_hash: None,
        }];

        let merged = merge_epoch_evidence(&events);
        assert!(merged.is_empty());
    }

    // -----------------------------------------------------------------------
    // advance_until_stop tests
    // -----------------------------------------------------------------------

    #[test]
    fn auto_advance_chain_through_three_states() {
        // plan -> implement -> verify (has accepts, stops with EvidenceRequired)
        let template = make_template(vec![
            (
                "plan",
                TemplateState {
                    directive: "Plan.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("implement")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "implement",
                TemplateState {
                    directive: "Implement.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("verify")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "verify",
                TemplateState {
                    directive: "Verify.".to_string(),
                    details: String::new(),
                    transitions: vec![
                        conditional("done", vec![("decision", serde_json::json!("approve"))]),
                        conditional("implement", vec![("decision", serde_json::json!("reject"))]),
                    ],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: make_accepts(vec!["decision"]),
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "plan",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "verify");
        assert!(result.advanced);
        assert!(matches!(
            result.stop_reason,
            StopReason::EvidenceRequired { .. }
        ));
        assert_eq!(appended.len(), 2); // plan->implement, implement->verify
    }

    #[test]
    fn gate_blocked_stops_loop() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "false".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![(
            "gated",
            TemplateState {
                directive: "Gated.".to_string(),
                details: String::new(),
                transitions: vec![unconditional("next")],
                terminal: false,
                gates,
                accepts: None,
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "gated",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "gated");
        assert!(!result.advanced);
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));
    }

    /// A decider check blocks only on a criterion recorded as blocking (a
    /// failed one in its output), never on its outcome alone: an `error`
    /// or `failed` outcome with nothing failed, as a log from an older
    /// build or a shadow check could carry, moves on.
    #[test]
    fn a_decider_check_blocks_only_on_a_failed_criterion() {
        use crate::template::types::{Gate, GATE_TYPE_DECIDER_CHECK};

        let template_for = || {
            let mut gate: Gate = serde_json::from_value(serde_json::json!({
                "type": GATE_TYPE_DECIDER_CHECK,
                "command": "cat slice.txt",
            }))
            .unwrap();
            gate.decider_check = None;
            let mut gates = BTreeMap::new();
            gates.insert("comments".to_string(), gate);
            make_template(vec![
                (
                    "review",
                    TemplateState {
                        directive: "Review.".to_string(),
                        details: String::new(),
                        transitions: vec![unconditional("done")],
                        terminal: false,
                        gates,
                        accepts: None,
                        integration: None,
                        default_action: None,
                        materialize_children: None,
                        failure: false,
                        skipped_marker: false,
                        skip_if: None,
                        result: None,
                        clear_on_entry: Vec::new(),
                        directive_rules: Vec::new(),
                        wait: Vec::new(),
                        title: None,
                    },
                ),
                (
                    "done",
                    TemplateState {
                        directive: "Done.".to_string(),
                        details: String::new(),
                        transitions: vec![],
                        terminal: true,
                        gates: BTreeMap::new(),
                        accepts: None,
                        integration: None,
                        default_action: None,
                        materialize_children: None,
                        failure: false,
                        skipped_marker: false,
                        skip_if: None,
                        result: None,
                        clear_on_entry: Vec::new(),
                        directive_rules: Vec::new(),
                        wait: Vec::new(),
                        title: None,
                    },
                ),
            ])
        };

        for (outcome, failed, blocks) in [
            (GateOutcome::Error, serde_json::json!([]), false),
            (GateOutcome::Failed, serde_json::json!([]), false),
            (GateOutcome::Passed, serde_json::json!([]), false),
            (GateOutcome::Failed, serde_json::json!(["r"]), true),
        ] {
            let template = template_for();
            let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
            let shutdown = AtomicBool::new(false);
            let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
                let mut results = BTreeMap::new();
                for name in gates.keys() {
                    results.insert(
                        name.clone(),
                        StructuredGateResult {
                            outcome: outcome.clone(),
                            output: serde_json::json!({
                                "failed": failed.clone(),
                                "unanswered": ["u"],
                                "error": "",
                            }),
                            ..Default::default()
                        },
                    );
                }
                Ok(results)
            };
            let result = advance_until_stop(
                "review",
                &template,
                &BTreeMap::new(),
                &[],
                &mut append,
                &gate_eval,
                &unavailable_integration,
                &noop_action,
                &VariableOverlay::new(),
                &shutdown,
            )
            .unwrap();
            assert_eq!(
                matches!(result.stop_reason, StopReason::GateBlocked(_)),
                blocks,
                "{:?} {}",
                outcome,
                failed
            );
            let expected = if blocks { "review" } else { "done" };
            assert_eq!(result.final_state, expected, "{:?} {}", outcome, failed);
        }
    }

    #[test]
    fn evidence_required_stops_loop() {
        let template = make_template(vec![(
            "review",
            TemplateState {
                directive: "Review.".to_string(),
                details: String::new(),
                transitions: vec![
                    conditional("approved", vec![("decision", serde_json::json!("approve"))]),
                    conditional("rejected", vec![("decision", serde_json::json!("reject"))]),
                ],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: make_accepts(vec!["decision"]),
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "review",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "review");
        assert!(!result.advanced);
        assert!(matches!(
            result.stop_reason,
            StopReason::EvidenceRequired { .. }
        ));
    }

    #[test]
    fn evidence_required_no_gates_has_none_failed_gates() {
        // When no gates are defined, failed_gates should be None.
        let template = make_template(vec![(
            "review",
            TemplateState {
                directive: "Review.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "approved",
                    vec![("decision", serde_json::json!("approve"))],
                )],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: make_accepts(vec!["decision"]),
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "review",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        match &result.stop_reason {
            StopReason::EvidenceRequired { failed_gates } => {
                assert!(
                    failed_gates.is_none(),
                    "expected None when no gates defined"
                );
            }
            other => panic!("expected EvidenceRequired, got {:?}", other),
        }
    }

    #[test]
    fn gate_with_evidence_fallback_carries_gate_data() {
        use crate::template::types::Gate;

        // State with gates + accepts: when gates fail, engine returns
        // EvidenceRequired with failed_gates populated.
        let mut gates = BTreeMap::new();
        gates.insert(
            "ci_check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "false".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![(
            "verify",
            TemplateState {
                directive: "Verify.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "done",
                    vec![("result", serde_json::json!("pass"))],
                )],
                terminal: false,
                gates,
                accepts: make_accepts(vec!["result"]),
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "verify",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "verify");
        assert!(!result.advanced);
        match &result.stop_reason {
            StopReason::EvidenceRequired { failed_gates } => {
                let gates = failed_gates
                    .as_ref()
                    .expect("failed_gates should be Some when gates failed");
                assert_eq!(gates.len(), 1);
                assert!(gates.contains_key("ci_check"));
                assert_eq!(gates["ci_check"].outcome, GateOutcome::Failed);
                assert_eq!(gates["ci_check"].output["exit_code"], 1);
            }
            other => panic!("expected EvidenceRequired, got {:?}", other),
        }
    }

    // -----------------------------------------------------------------------
    // Gate evidence merging tests (scenario-10, scenario-11)
    // -----------------------------------------------------------------------

    /// scenario-10: Gate output is injected into the merged evidence map under
    /// "gates" so that when clauses referencing gates.* route correctly.
    #[test]
    fn gate_output_injected_into_evidence_for_routing() {
        use crate::template::types::Gate;

        // State has a passing gate and routes based on gates.ci.exit_code.
        let mut gates = BTreeMap::new();
        gates.insert(
            "ci".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "exit 0".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![
            (
                "check",
                TemplateState {
                    directive: "Check.".to_string(),
                    details: String::new(),
                    transitions: vec![
                        conditional(
                            "success",
                            vec![("gates.ci.exit_code", serde_json::json!(0))],
                        ),
                        conditional(
                            "failure",
                            vec![("gates.ci.exit_code", serde_json::json!(1))],
                        ),
                    ],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "success",
                TemplateState {
                    directive: "Success.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "failure",
                TemplateState {
                    directive: "Failure.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Gate evaluator returns passing gate with exit_code 0.
        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Passed,
                        output: serde_json::json!({"exit_code": 0, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "check",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Gate passed (exit_code 0), so the engine routes to "success".
        assert_eq!(result.final_state, "success");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);
    }

    /// scenario-10 (failure path): Gate fails and routes via gates.* when clause.
    /// The state must have an accepts block so the engine falls through to
    /// transition resolution instead of returning GateBlocked immediately.
    #[test]
    fn gate_output_routes_to_failure_state() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "ci".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "exit 1".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        // The state has an accepts block so that when gates fail, the engine
        // falls through to transition resolution (gate_failed=true). The
        // conditional transitions route on gate output; the matching one fires.
        let template = make_template(vec![
            (
                "check",
                TemplateState {
                    directive: "Check.".to_string(),
                    details: String::new(),
                    transitions: vec![
                        conditional(
                            "success",
                            vec![("gates.ci.exit_code", serde_json::json!(0))],
                        ),
                        conditional("fix", vec![("gates.ci.exit_code", serde_json::json!(1))]),
                    ],
                    terminal: false,
                    gates,
                    accepts: make_accepts(vec!["override"]),
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "success",
                TemplateState {
                    directive: "Success.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "fix",
                TemplateState {
                    directive: "Fix.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Gate evaluator returns a failing gate with exit_code 1.
        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "check",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Gate failed with exit_code 1, so the engine routes to "fix" via the
        // matching gates.ci.exit_code == 1 conditional transition.
        assert_eq!(result.final_state, "fix");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);
    }

    /// scenario-10: Agent evidence keys appear at the top level alongside
    /// gate output nested under "gates". Engine data (gates) takes precedence
    /// if both define the same top-level key.
    #[test]
    fn gate_evidence_merged_after_agent_evidence() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "lint".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "exit 0".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        // Transition requires both gate output and agent evidence.
        let template = make_template(vec![
            (
                "verify",
                TemplateState {
                    directive: "Verify.".to_string(),
                    details: String::new(),
                    transitions: vec![conditional(
                        "done",
                        vec![
                            ("gates.lint.exit_code", serde_json::json!(0)),
                            ("decision", serde_json::json!("approve")),
                        ],
                    )],
                    terminal: false,
                    gates,
                    accepts: make_accepts(vec!["decision"]),
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        // Agent evidence has the decision field.
        let mut agent_evidence = BTreeMap::new();
        agent_evidence.insert("decision".to_string(), serde_json::json!("approve"));

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Passed,
                        output: serde_json::json!({"exit_code": 0, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "verify",
            &template,
            &agent_evidence,
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Both gate output and agent evidence match the transition condition.
        assert_eq!(result.final_state, "done");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);
    }

    /// scenario-11: any_failed is derived from GateOutcome. Passed gates do not
    /// contribute to any_failed; Failed/TimedOut/Error outcomes do.
    #[test]
    fn gate_pass_fail_from_outcome() {
        use crate::template::types::Gate;

        // State has a gate and an unconditional fallback. When the gate passes,
        // the engine auto-advances via the unconditional fallback (gate_failed=false).
        // When the gate fails, the unconditional fallback is suppressed and the
        // engine returns GateBlocked.
        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "exit 0".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![
            (
                "guarded",
                TemplateState {
                    directive: "Guarded.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("next")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "next",
                TemplateState {
                    directive: "Next.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Passing gate: outcome Passed -- any_failed should be false.
        let passing_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Passed,
                        output: serde_json::json!({"exit_code": 0, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "guarded",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &passing_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Gate passed: engine should auto-advance via unconditional to "next".
        assert_eq!(result.final_state, "next");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);

        // Failing gate: outcome Failed -- any_failed should be true.
        let failing_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let mut append2 = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown2 = AtomicBool::new(false);

        let result2 = advance_until_stop(
            "guarded",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append2,
            &failing_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown2,
        )
        .unwrap();

        // Gate failed: engine should return GateBlocked (no accepts block).
        assert_eq!(result2.final_state, "guarded");
        assert!(!result2.advanced);
        assert!(matches!(result2.stop_reason, StopReason::GateBlocked(_)));

        // TimedOut gate: outcome TimedOut also contributes to any_failed.
        let timeout_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::TimedOut,
                        output: serde_json::json!({"exit_code": -1, "error": "timed_out"}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let mut append3 = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown3 = AtomicBool::new(false);

        let result3 = advance_until_stop(
            "guarded",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append3,
            &timeout_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown3,
        )
        .unwrap();

        assert!(matches!(result3.stop_reason, StopReason::GateBlocked(_)));

        // Error gate: outcome Error also contributes to any_failed.
        let error_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Error,
                        output: serde_json::json!({"exit_code": -1, "error": "spawn failed"}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let mut append4 = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown4 = AtomicBool::new(false);

        let result4 = advance_until_stop(
            "guarded",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append4,
            &error_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown4,
        )
        .unwrap();

        assert!(matches!(result4.stop_reason, StopReason::GateBlocked(_)));
    }

    #[test]
    fn cycle_detection() {
        // a -> b -> a -> b (cycle detected on second visit to b)
        // Starting state (a) is not in the visited set, so a -> b -> a is allowed.
        // The cycle is detected when trying to visit b a second time.
        let template = make_template(vec![
            (
                "a",
                TemplateState {
                    directive: "A.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("b")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "b",
                TemplateState {
                    directive: "B.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("a")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "a",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // a -> b (b added to visited), b -> a (a added to visited),
        // a -> b (b already visited: cycle detected)
        assert_eq!(result.final_state, "a");
        assert!(result.advanced); // a -> b -> a happened
        assert_eq!(
            result.stop_reason,
            StopReason::CycleDetected {
                state: "b".to_string()
            }
        );
    }

    #[test]
    fn integration_stops_loop() {
        let template = make_template(vec![(
            "integrate",
            TemplateState {
                directive: "Integrate.".to_string(),
                details: String::new(),
                transitions: vec![unconditional("next")],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: Some("my-runner".to_string()),
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let integration = |name: &str| -> Result<serde_json::Value, IntegrationError> {
            Ok(serde_json::json!({"runner": name, "status": "ok"}))
        };

        let result = advance_until_stop(
            "integrate",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "integrate");
        assert!(!result.advanced);
        assert!(matches!(result.stop_reason, StopReason::Integration { .. }));
    }

    #[test]
    fn chain_limit_reached() {
        // Build a template with 101+ linearly chaining states.
        let mut states: Vec<(&str, TemplateState)> = Vec::new();
        let names: Vec<String> = (0..=MAX_CHAIN_LENGTH + 1)
            .map(|i| format!("s{}", i))
            .collect();

        // Leak the names so we can use &str references.
        // This is fine in tests.
        let names: Vec<&str> = names.iter().map(|s| &**s).collect();

        for i in 0..names.len() - 1 {
            states.push((
                names[i],
                TemplateState {
                    directive: format!("State {}.", i),
                    details: String::new(),
                    transitions: vec![unconditional(names[i + 1])],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ));
        }
        // Terminal state at the end
        states.push((
            *names.last().unwrap(),
            TemplateState {
                directive: "Final.".to_string(),
                details: String::new(),
                transitions: vec![],
                terminal: true,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        ));

        let template = make_template(states);
        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "s0",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::ChainLimitReached);
    }

    #[test]
    fn terminal_state_stops_immediately() {
        let template = make_template(vec![(
            "done",
            TemplateState {
                directive: "Done.".to_string(),
                details: String::new(),
                transitions: vec![],
                terminal: true,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "done",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "done");
        assert!(!result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);
    }

    #[test]
    fn signal_received_stops_loop() {
        let template = make_template(vec![
            (
                "a",
                TemplateState {
                    directive: "A.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("b")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "b",
                TemplateState {
                    directive: "B.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("c")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "c",
                TemplateState {
                    directive: "C.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        // Set shutdown before starting
        let shutdown = AtomicBool::new(true);
        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };

        let result = advance_until_stop(
            "a",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "a");
        assert!(!result.advanced);
        assert_eq!(result.stop_reason, StopReason::SignalReceived);
    }

    #[test]
    fn auto_advance_clears_evidence_for_new_states() {
        // State "start" has evidence matching condition, advances to "middle".
        // "middle" has a conditional transition that should NOT match (fresh epoch).
        let template = make_template(vec![
            (
                "start",
                TemplateState {
                    directive: "Start.".to_string(),
                    details: String::new(),
                    transitions: vec![conditional("middle", vec![("go", serde_json::json!(true))])],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "middle",
                TemplateState {
                    directive: "Middle.".to_string(),
                    details: String::new(),
                    transitions: vec![conditional("end", vec![("go", serde_json::json!(true))])],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "end",
                TemplateState {
                    directive: "End.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut evidence = BTreeMap::new();
        evidence.insert("go".to_string(), serde_json::json!(true));

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "start",
            &template,
            &evidence,
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Should stop at "middle" because evidence is cleared after auto-advance.
        // "middle" has conditionals but no accepts block, so the engine returns
        // UnresolvableTransition (not EvidenceRequired).
        assert_eq!(result.final_state, "middle");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::UnresolvableTransition);
    }

    // -----------------------------------------------------------------------
    // action closure tests
    // -----------------------------------------------------------------------

    fn make_action_decl(command: &str) -> ActionDecl {
        ActionDecl {
            command: command.to_string(),
            working_dir: String::new(),
            requires_confirmation: false,
            polling: None,
            fallback: None,
            capture_stdout_as: None,
            capture_allow_empty: false,
            pool: None,
            background: false,
            timeout_secs: None,
        }
    }

    // -----------------------------------------------------------------------
    // capture delivery
    // -----------------------------------------------------------------------

    #[test]
    fn prepare_capture_trims_surrounding_whitespace() {
        // `echo` ends with a newline, so trimming is what makes the ordinary
        // case work at all rather than failing the allowlist.
        assert_eq!(prepare_capture("BRANCH", "  main\n").unwrap(), "main");
    }

    #[test]
    fn prepare_capture_rejects_output_that_is_only_whitespace() {
        assert_eq!(
            prepare_capture("BRANCH", " \n\t "),
            Err(CaptureError::Empty {
                key: "BRANCH".to_string()
            })
        );
    }

    #[test]
    fn prepare_capture_refuses_a_redacted_value_naming_the_source() {
        let err = prepare_capture("TOKEN", " [REDACTED:GH_TOKEN]\n").unwrap_err();
        assert_eq!(
            err,
            CaptureError::Redacted {
                key: "TOKEN".to_string(),
                source: "GH_TOKEN".to_string()
            }
        );
        assert_eq!(
            err.to_json(),
            serde_json::json!({"key": "TOKEN", "case": "redacted", "source": "GH_TOKEN"})
        );
    }

    #[test]
    fn prepare_capture_accepts_output_at_the_bound() {
        let value = "a".repeat(MAX_CAPTURE_BYTES);
        assert_eq!(
            prepare_capture("BRANCH", &value).unwrap().len(),
            MAX_CAPTURE_BYTES
        );
    }

    #[test]
    fn prepare_capture_rejects_output_over_the_bound() {
        let value = "a".repeat(MAX_CAPTURE_BYTES + 1);
        assert_eq!(
            prepare_capture("BRANCH", &value),
            Err(CaptureError::TooLarge {
                key: "BRANCH".to_string(),
                bytes: MAX_CAPTURE_BYTES + 1
            })
        );
    }

    #[test]
    fn prepare_capture_names_the_first_rejected_character() {
        // An interior newline is why multi-line output is not representable:
        // trimming cannot reach it, and the allowlist refuses it.
        assert_eq!(
            prepare_capture("BRANCH", "main\nsecond"),
            Err(CaptureError::DisallowedCharacter {
                key: "BRANCH".to_string(),
                position: 4,
                character: "\n".to_string()
            })
        );
    }

    #[test]
    fn prepare_capture_delivers_a_value_holding_a_plus() {
        // Capture delivery checks the same allowlist as `--var`, so a path
        // under a `workspace+instance` directory is delivered (Issue #266),
        // and the position scan still finds a refused character after it.
        assert_eq!(
            prepare_capture("ROOT", "/ws/workspace+inst\n").unwrap(),
            "/ws/workspace+inst"
        );
        assert_eq!(
            prepare_capture("K", "a+b;c"),
            Err(CaptureError::DisallowedCharacter {
                key: "K".to_string(),
                position: 3,
                character: ";".to_string()
            })
        );
    }

    /// A one-state template whose action declares a capture name.
    fn capturing_template(key: &str) -> CompiledTemplate {
        let mut action = make_action_decl("echo main");
        action.capture_stdout_as = Some(key.to_string());
        make_template(vec![(
            "detect",
            TemplateState {
                directive: "Detect.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "done",
                    vec![("result", serde_json::json!("ok"))],
                )],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: Some(action),
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )])
    }

    fn executed(stdout: &str) -> ActionResult {
        ActionResult::Executed {
            command: "echo main".to_string(),
            exit_code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
            truncated: false,
            check: Default::default(),
            duration_ms: 0,
        }
    }

    #[test]
    fn a_delivered_capture_appends_an_event_and_writes_the_overlay() {
        let template = capturing_template("BRANCH");
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);
        let overlay = VariableOverlay::new();
        let action = |_: &str, _: &ActionDecl, _: bool| executed("main\n");

        advance_until_stop(
            "detect",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &overlay,
            &shutdown,
        )
        .unwrap();

        assert_eq!(overlay.get("BRANCH").as_deref(), Some("main"));
        assert!(
            appended.borrow().iter().any(|p| matches!(
                p,
                EventPayload::VariableCaptured { key, value } if key == "BRANCH" && value == "main"
            )),
            "the event and the overlay are written in the same step; got {:?}",
            appended.borrow()
        );
    }

    #[test]
    fn a_failed_capture_stops_the_tick_as_an_action_failure() {
        let template = capturing_template("BRANCH");
        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);
        let overlay = VariableOverlay::new();
        let action = |_: &str, _: &ActionDecl, _: bool| executed("   ");

        let result = advance_until_stop(
            "detect",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &overlay,
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "detect");
        assert!(!result.advanced);
        let StopReason::GateBlocked(conditions) = result.stop_reason else {
            panic!("expected a gate-blocked stop, got {:?}", result.stop_reason);
        };
        let output = &conditions[ACTION_CONDITION_NAME].output;
        assert_eq!(output["failure_kind"], "capture_failed");
        assert_eq!(output["command"], "echo main");
        assert_eq!(output["capture_error"]["key"], "BRANCH");
        assert_eq!(output["capture_error"]["case"], "empty");
        assert!(
            output["exit_code"].is_null(),
            "the command exited zero, so there is no failing status to report"
        );
        assert!(overlay.is_empty(), "a failed capture writes nothing");
    }

    /// Run `capturing_template("NOTE")` with `capture_allow_empty` set, its
    /// action printing `stdout`; returns the stop, the overlay's `NOTE` and
    /// the appended events.
    fn run_allow_empty(stdout: &'static str) -> (AdvanceResult, Option<String>, Vec<EventPayload>) {
        let mut template = capturing_template("NOTE");
        template
            .states
            .get_mut("detect")
            .unwrap()
            .default_action
            .as_mut()
            .unwrap()
            .capture_allow_empty = true;
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);
        let overlay = VariableOverlay::new();
        let action = move |_: &str, _: &ActionDecl, _: bool| executed(stdout);
        let result = advance_until_stop(
            "detect",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &overlay,
            &shutdown,
        )
        .unwrap();
        let note = overlay.get("NOTE");
        (result, note, appended.into_inner())
    }

    #[test]
    fn capture_allow_empty_delivers_empty_output_as_the_empty_string() {
        let (result, note, appended) = run_allow_empty(" \n\t ");
        assert!(
            !matches!(result.stop_reason, StopReason::GateBlocked(_)),
            "an allowed empty capture doesn't fail the tick: {:?}",
            result.stop_reason
        );
        assert_eq!(note.as_deref(), Some(""));
        assert!(appended.iter().any(|p| matches!(
            p,
            EventPayload::VariableCaptured { key, value } if key == "NOTE" && value.is_empty()
        )));
    }

    #[test]
    fn capture_allow_empty_still_checks_a_non_empty_output() {
        let (_, note, _) = run_allow_empty("  ready\n");
        assert_eq!(note.as_deref(), Some("ready"));

        let (result, note, _) = run_allow_empty("a;b\n");
        let StopReason::GateBlocked(conditions) = result.stop_reason else {
            panic!("expected a gate-blocked stop, got {:?}", result.stop_reason);
        };
        let output = &conditions[ACTION_CONDITION_NAME].output;
        assert_eq!(output["capture_error"]["case"], "disallowed_character");
        assert_eq!(note, None);
    }

    #[test]
    fn a_state_without_a_capture_name_writes_no_overlay_entry() {
        let template = make_template(vec![(
            "detect",
            TemplateState {
                directive: "Detect.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "done",
                    vec![("result", serde_json::json!("ok"))],
                )],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: Some(make_action_decl("echo main")),
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);
        let overlay = VariableOverlay::new();
        let action = |_: &str, _: &ActionDecl, _: bool| executed("main\n");

        advance_until_stop(
            "detect",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &overlay,
            &shutdown,
        )
        .unwrap();

        assert!(overlay.is_empty());
        assert!(!appended
            .borrow()
            .iter()
            .any(|p| matches!(p, EventPayload::VariableCaptured { .. })));
    }

    #[test]
    fn action_closure_called_when_state_has_default_action() {
        use std::sync::atomic::AtomicUsize;

        let call_count = AtomicUsize::new(0);

        let template = make_template(vec![(
            "act",
            TemplateState {
                directive: "Act.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "done",
                    vec![("result", serde_json::json!("ok"))],
                )],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: Some(make_action_decl("echo hello")),
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let action = |_state: &str, _action: &ActionDecl, _has_evidence: bool| -> ActionResult {
            call_count.fetch_add(1, Ordering::Relaxed);
            ActionResult::Executed {
                command: "echo hello".to_string(),
                exit_code: 0,
                stdout: "hello".to_string(),
                stderr: String::new(),
                truncated: false,
                check: Default::default(),
                duration_ms: 0,
            }
        };

        let _result = advance_until_stop(
            "act",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(call_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn action_closure_not_called_when_no_default_action() {
        use std::sync::atomic::AtomicUsize;

        let call_count = AtomicUsize::new(0);

        let template = make_template(vec![(
            "plain",
            TemplateState {
                directive: "Plain.".to_string(),
                details: String::new(),
                transitions: vec![conditional(
                    "done",
                    vec![("result", serde_json::json!("ok"))],
                )],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: None,
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let action = |_state: &str, _action: &ActionDecl, _has_evidence: bool| -> ActionResult {
            call_count.fetch_add(1, Ordering::Relaxed);
            ActionResult::Skipped
        };

        let _result = advance_until_stop(
            "plain",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(call_count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn action_requires_confirmation_stops_loop() {
        let template = make_template(vec![(
            "confirm",
            TemplateState {
                directive: "Confirm.".to_string(),
                details: String::new(),
                transitions: vec![unconditional("next")],
                terminal: false,
                gates: BTreeMap::new(),
                accepts: None,
                integration: None,
                default_action: Some(make_action_decl("create-pr")),
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let action = |_state: &str, _action: &ActionDecl, _has_evidence: bool| -> ActionResult {
            ActionResult::RequiresConfirmation {
                command: "gh pr create".to_string(),
                exit_code: 0,
                stdout: "PR #42 created".to_string(),
                stderr: String::new(),
                truncated: false,
                check: Default::default(),
                duration_ms: 0,
            }
        };

        let result = advance_until_stop(
            "confirm",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(result.final_state, "confirm");
        assert!(!result.advanced);
        match &result.stop_reason {
            StopReason::ActionRequiresConfirmation {
                state,
                command,
                exit_code,
                stdout,
                ..
            } => {
                assert_eq!(state, "confirm");
                assert_eq!(command, "gh pr create");
                assert_eq!(*exit_code, 0);
                assert_eq!(stdout, "PR #42 created");
            }
            other => panic!("expected ActionRequiresConfirmation, got {:?}", other),
        }
    }

    // -----------------------------------------------------------------------
    // action failure short-circuit
    // -----------------------------------------------------------------------

    fn failed_action(kind: FailureKind, exit_code: i32) -> ActionResult {
        ActionResult::Failed {
            command: "check.sh".to_string(),
            failure_kind: kind,
            exit_code,
            stdout: "partial".to_string(),
            stderr: "boom".to_string(),
            truncated: false,
            check: Default::default(),
            duration_ms: 0,
            spawned: true,
        }
    }

    /// Build a one-state template whose action is followed by an
    /// unconditional transition to a terminal state. Without the
    /// short-circuit, a tick on `run` walks straight through to `done`.
    fn action_failure_template(
        gates: BTreeMap<String, crate::template::types::Gate>,
    ) -> CompiledTemplate {
        make_template(vec![
            (
                "run",
                TemplateState {
                    directive: "Run it.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: Some(make_action_decl("check.sh")),
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ])
    }

    fn run_failing_action(
        template: &CompiledTemplate,
        result: ActionResult,
        gate_calls: &std::sync::atomic::AtomicUsize,
    ) -> AdvanceResult {
        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);
        let gates_closure = |_: &BTreeMap<String, crate::template::types::Gate>| {
            gate_calls.fetch_add(1, Ordering::Relaxed);
            let mut out = BTreeMap::new();
            out.insert(
                "check".to_string(),
                StructuredGateResult {
                    outcome: GateOutcome::Passed,
                    output: serde_json::json!({"exit_code": 0}),
                    ..Default::default()
                },
            );
            Ok(out)
        };
        let action = |_: &str, _: &ActionDecl, _: bool| -> ActionResult { result.clone() };

        advance_until_stop(
            "run",
            template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gates_closure,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap()
    }

    fn action_condition(result: &AdvanceResult) -> &serde_json::Value {
        match &result.stop_reason {
            StopReason::GateBlocked(conditions) => {
                &conditions
                    .get(ACTION_CONDITION_NAME)
                    .expect("failure should be reported under the reserved name")
                    .output
            }
            other => panic!("expected GateBlocked, got {:?}", other),
        }
    }

    #[test]
    fn failing_action_stops_at_the_state_that_ran_it() {
        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(BTreeMap::new());
        let result = run_failing_action(
            &template,
            failed_action(FailureKind::NonzeroExit, 3),
            &gate_calls,
        );

        assert_eq!(result.final_state, "run");
        assert!(!result.advanced);
        let output = action_condition(&result);
        assert_eq!(output["state"], "run");
        assert_eq!(output["command"], "check.sh");
        assert_eq!(output["failure_kind"], "nonzero_exit");
        assert_eq!(output["exit_code"], 3);
        assert_eq!(output["stdout"], "partial");
        assert_eq!(output["stderr"], "boom");
        assert_eq!(output["truncated"], false);
    }

    #[test]
    fn failing_action_does_not_evaluate_the_states_own_gates() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "true".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(gates);
        let result = run_failing_action(
            &template,
            failed_action(FailureKind::NonzeroExit, 1),
            &gate_calls,
        );

        // The gate would have passed. Running it would have let the tick
        // advance past a command that failed -- the silent advance R6 forbids.
        assert_eq!(gate_calls.load(Ordering::Relaxed), 0);
        assert_eq!(result.final_state, "run");
        assert!(!result.advanced);
        assert_eq!(action_condition(&result)["failure_kind"], "nonzero_exit");
    }

    #[test]
    fn refused_action_stops_before_the_gates_and_carries_no_action_condition() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "true".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(gates);
        let result = run_failing_action(
            &template,
            ActionResult::Refused {
                field: ActionField::Command,
                key: "TOKEN".to_string(),
                producer: "producer".to_string(),
            },
            &gate_calls,
        );

        // The gate would have passed. A refusal has to short-circuit it for the
        // same reason a failure does -- a passing gate would advance the tick
        // past a command that never ran.
        assert_eq!(gate_calls.load(Ordering::Relaxed), 0);
        assert_eq!(result.final_state, "run");
        assert!(!result.advanced);
        match result.stop_reason {
            // Deliberately not a `GateBlocked` under `__action__`: nothing ran,
            // so there is no command, exit code, or output to report and no
            // condition for the author's `fallback` prose to explain.
            StopReason::ActionRefusedUnsetCapture {
                state,
                field,
                key,
                producer,
            } => {
                assert_eq!(state, "run");
                assert_eq!(field, ActionField::Command);
                assert_eq!(key, "TOKEN");
                assert_eq!(producer, "producer");
            }
            other => panic!("expected ActionRefusedUnsetCapture, got {:?}", other),
        }
    }

    #[test]
    fn spawn_failure_omits_exit_code() {
        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(BTreeMap::new());
        let result = run_failing_action(
            &template,
            failed_action(FailureKind::SpawnFailed, -1),
            &gate_calls,
        );

        let output = action_condition(&result);
        assert_eq!(output["failure_kind"], "spawn_failed");
        assert!(
            output.get("exit_code").is_none(),
            "a command that never ran has no exit status to report"
        );
    }

    #[test]
    fn timeout_omits_exit_code() {
        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(BTreeMap::new());
        let result = run_failing_action(
            &template,
            failed_action(FailureKind::TimedOut, -1),
            &gate_calls,
        );

        let output = action_condition(&result);
        assert_eq!(output["failure_kind"], "timed_out");
        assert!(output.get("exit_code").is_none());
    }

    #[test]
    fn wait_failure_is_an_action_failure_like_the_others() {
        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(BTreeMap::new());
        let result = run_failing_action(
            &template,
            failed_action(FailureKind::WaitFailed, -1),
            &gate_calls,
        );

        assert_eq!(result.final_state, "run");
        let output = action_condition(&result);
        assert_eq!(output["failure_kind"], "wait_failed");
        assert!(output.get("exit_code").is_none());
    }

    #[test]
    fn action_failure_status_follows_the_failure_kind() {
        let gate_calls = std::sync::atomic::AtomicUsize::new(0);
        let template = action_failure_template(BTreeMap::new());
        for (kind, expected) in [
            (FailureKind::NonzeroExit, GateOutcome::Failed),
            (FailureKind::TimedOut, GateOutcome::TimedOut),
            (FailureKind::SpawnFailed, GateOutcome::Error),
            (FailureKind::WaitFailed, GateOutcome::Error),
        ] {
            let result = run_failing_action(&template, failed_action(kind, -1), &gate_calls);
            match &result.stop_reason {
                StopReason::GateBlocked(conditions) => {
                    assert_eq!(
                        conditions[ACTION_CONDITION_NAME].outcome, expected,
                        "unexpected outcome for {:?}",
                        kind
                    );
                }
                other => panic!("expected GateBlocked, got {:?}", other),
            }
        }
    }

    #[test]
    fn action_skipped_continues_to_gate_evaluation() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "false".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![(
            "gated_action",
            TemplateState {
                directive: "Gated action.".to_string(),
                details: String::new(),
                transitions: vec![unconditional("next")],
                terminal: false,
                gates,
                accepts: None,
                integration: None,
                default_action: Some(make_action_decl("echo skip-me")),
                materialize_children: None,
                failure: false,
                skipped_marker: false,
                skip_if: None,
                result: None,
                clear_on_entry: Vec::new(),
                directive_rules: Vec::new(),
                wait: Vec::new(),
                title: None,
            },
        )]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Action returns Skipped; gate blocks
        let action = |_state: &str, _action: &ActionDecl, _has_evidence: bool| -> ActionResult {
            ActionResult::Skipped
        };

        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "gated_action",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Action was skipped, but gate blocked
        assert_eq!(result.final_state, "gated_action");
        assert!(!result.advanced);
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));
    }

    #[test]
    fn action_executed_continues_to_gate_evaluation() {
        let template = make_template(vec![
            (
                "act",
                TemplateState {
                    directive: "Act.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: Some(make_action_decl("echo ok")),
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let action = |_state: &str, _action: &ActionDecl, _has_evidence: bool| -> ActionResult {
            ActionResult::Executed {
                command: "true".to_string(),
                exit_code: 0,
                stdout: "ok".to_string(),
                stderr: String::new(),
                truncated: false,
                check: Default::default(),
                duration_ms: 0,
            }
        };

        let result = advance_until_stop(
            "act",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Action executed, gates passed, transitioned to terminal
        assert_eq!(result.final_state, "done");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);
    }

    #[test]
    fn action_closure_receives_true_when_evidence_exists() {
        use std::sync::atomic::AtomicBool as AB;

        let received_has_evidence = AB::new(false);

        let template = make_template(vec![
            (
                "check",
                TemplateState {
                    directive: "Check.".to_string(),
                    details: String::new(),
                    transitions: vec![conditional(
                        "done",
                        vec![("result", serde_json::json!("ok"))],
                    )],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: Some(make_action_decl("echo check")),
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut evidence = BTreeMap::new();
        evidence.insert("result".to_string(), serde_json::json!("ok"));

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        let action = |_state: &str, _action: &ActionDecl, has_evidence: bool| -> ActionResult {
            received_has_evidence.store(has_evidence, Ordering::Relaxed);
            ActionResult::Skipped
        };

        let _result = advance_until_stop(
            "check",
            &template,
            &evidence,
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert!(received_has_evidence.load(Ordering::Relaxed));
    }

    // -----------------------------------------------------------------------
    // Gate override pre-check tests
    // -----------------------------------------------------------------------

    fn make_event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: "2026-04-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn make_gate_def(gate_type: &str) -> crate::template::types::Gate {
        crate::template::types::Gate {
            gate_type: gate_type.to_string(),
            command: String::new(),
            timeout: 0,
            key: String::new(),
            pattern: String::new(),
            override_default: None,
            completion: None,
            name_filter: None,
            overridable: true,
            request: String::new(),
            leg: String::new(),
            expect: None,
            poll: None,
            decider_check: None,
            not_ready_exit_codes: Vec::new(),
        }
    }

    /// Build a minimal event log that puts `derive_overrides` in the correct epoch:
    /// a Transitioned event to `state` followed by the given GateOverrideRecorded events.
    fn override_events(state: &str, gate: &str, override_applied: serde_json::Value) -> Vec<Event> {
        vec![
            make_event(
                1,
                EventPayload::Transitioned {
                    from: None,
                    to: state.to_string(),
                    condition_type: "auto".to_string(),
                    skip_if_matched: None,
                    context_assignments: None,
                    vars_matched: None,
                },
            ),
            make_event(
                2,
                EventPayload::GateOverrideRecorded {
                    state: state.to_string(),
                    gate: gate.to_string(),
                    rationale: "test override".to_string(),
                    override_applied,
                    actual_output: serde_json::json!({"exit_code": 1, "error": ""}),
                    timestamp: "2026-04-01T00:00:00Z".to_string(),
                    decision: None,
                },
            ),
        ]
    }

    // Test 1: one gate with an active GateOverrideRecorded; assert the gate appears
    // in gate_evidence_map with override_applied, gate_results shows Passed, and
    // no GateEvaluated event is emitted for the overridden gate.
    #[test]
    fn override_injects_passed_result_and_no_gate_evaluated_event() {
        use crate::template::types::Gate;

        let override_val = serde_json::json!({"exit_code": 0, "error": ""});
        let all_events = override_events("gated", "ci", override_val.clone());

        let mut gates = BTreeMap::new();
        gates.insert("ci".to_string(), make_gate_def("command"));

        let template = make_template(vec![
            (
                "gated",
                TemplateState {
                    directive: "Gated.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        // evaluate_gates should never be called for the overridden gate.
        let gate_eval = |_gates: &BTreeMap<String, Gate>| {
            // If called, this is a test failure (overridden gate should skip evaluate_gates).
            Ok(BTreeMap::new())
        };

        let result = advance_until_stop(
            "gated",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // The override causes the gate to pass, so the loop advances to "done" (terminal).
        assert_eq!(result.final_state, "done");
        assert!(result.advanced);
        assert!(matches!(result.stop_reason, StopReason::Terminal));

        // GateEvaluated event must NOT appear for the overridden gate "ci".
        let gate_evaluated_for_ci = appended
            .iter()
            .any(|p| matches!(p, EventPayload::GateEvaluated { gate, .. } if gate == "ci"));
        assert!(
            !gate_evaluated_for_ci,
            "GateEvaluated must not be emitted for an overridden gate"
        );
    }

    // Test 2: two gates, one overridden one not. The non-overridden gate fails.
    // Verify: overridden gate has Passed (no GateEvaluated), non-overridden gate
    // produces GateEvaluated, and any_failed reflects only the non-overridden gate.
    #[test]
    fn partial_override_only_non_overridden_gate_contributes_to_failure() {
        use crate::template::types::Gate;

        let override_val = serde_json::json!({"exit_code": 0, "error": ""});
        let all_events = override_events("review", "ci", override_val.clone());

        let mut gates = BTreeMap::new();
        gates.insert("ci".to_string(), make_gate_def("command"));
        gates.insert("lint".to_string(), make_gate_def("command"));

        let template = make_template(vec![
            (
                "review",
                TemplateState {
                    directive: "Review.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        // Only "lint" gate is evaluated; "ci" is overridden.
        let gate_eval = |gates: &BTreeMap<String, Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                if name == "lint" {
                    results.insert(
                        name.clone(),
                        StructuredGateResult {
                            outcome: GateOutcome::Failed,
                            output: serde_json::json!({"exit_code": 1, "error": ""}),
                            ..Default::default()
                        },
                    );
                }
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "review",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // The "lint" gate failed, so the loop is blocked.
        assert_eq!(result.final_state, "review");
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));

        if let StopReason::GateBlocked(gate_results) = &result.stop_reason {
            // Overridden gate "ci" appears with Passed outcome (override injected).
            assert!(
                gate_results
                    .get("ci")
                    .map(|r| r.outcome == GateOutcome::Passed)
                    .unwrap_or(false),
                "ci gate was overridden; must appear with Passed outcome in gate_results"
            );
            // Non-overridden "lint" gate should be failed.
            assert_eq!(
                gate_results["lint"].outcome,
                GateOutcome::Failed,
                "lint gate should have Failed outcome"
            );
        }

        // GateEvaluated should exist for "lint" but NOT for "ci".
        let evaluated_ci = appended
            .iter()
            .any(|p| matches!(p, EventPayload::GateEvaluated { gate, .. } if gate == "ci"));
        let evaluated_lint = appended
            .iter()
            .any(|p| matches!(p, EventPayload::GateEvaluated { gate, .. } if gate == "lint"));
        assert!(
            !evaluated_ci,
            "GateEvaluated must not be emitted for overridden gate 'ci'"
        );
        assert!(
            evaluated_lint,
            "GateEvaluated must be emitted for non-overridden gate 'lint'"
        );
    }

    // Issue #251: which gates a `koto next --to` must evaluate, and which of
    // them refuse it. The rules mirror the advance loop's, so each test pairs
    // an edge shape with the loop behaviour it copies.

    fn locked_gate() -> crate::template::types::Gate {
        let mut gate = make_gate_def("command");
        gate.overridable = false;
        gate
    }

    fn gate_result(passed: bool, exit_code: i64) -> StructuredGateResult {
        StructuredGateResult {
            outcome: if passed {
                GateOutcome::Passed
            } else {
                GateOutcome::Failed
            },
            output: serde_json::json!({"exit_code": exit_code, "error": ""}),
            ..Default::default()
        }
    }

    fn results(entries: &[(&str, StructuredGateResult)]) -> BTreeMap<String, StructuredGateResult> {
        entries
            .iter()
            .map(|(name, result)| (name.to_string(), result.clone()))
            .collect()
    }

    #[test]
    fn directed_guard_ignores_overridable_gates() {
        let mut state = make_state(vec![unconditional("done")]);
        state.gates.insert("open".into(), make_gate_def("command"));
        assert!(directed_target_guard_gates(&state, "done").is_empty());
        assert!(directed_target_blockers(&state, "done", &results(&[])).is_empty());
    }

    #[test]
    fn directed_guard_unconditional_edge_blocked_by_failing_gate() {
        let mut state = make_state(vec![unconditional("done")]);
        state.gates.insert("locked".into(), locked_gate());
        state.gates.insert("open".into(), make_gate_def("command"));
        let guards = directed_target_guard_gates(&state, "done");
        assert_eq!(guards.keys().collect::<Vec<_>>(), vec!["locked"]);
        assert_eq!(
            directed_target_blockers(
                &state,
                "done",
                &results(&[("locked", gate_result(false, 1))])
            ),
            vec!["locked".to_string()]
        );
        assert!(directed_target_blockers(
            &state,
            "done",
            &results(&[("locked", gate_result(true, 0))])
        )
        .is_empty());
    }

    #[test]
    fn directed_guard_routes_on_output_so_failure_edge_stays_open() {
        let mut state = make_state(vec![
            conditional("merge", vec![("gates.ci.exit_code", serde_json::json!(0))]),
            conditional("fix", vec![("gates.ci.exit_code", serde_json::json!(1))]),
        ]);
        state.gates.insert("ci".into(), locked_gate());
        let failing = results(&[("ci", gate_result(false, 1))]);
        assert_eq!(
            directed_target_blockers(&state, "merge", &failing),
            vec!["ci".to_string()]
        );
        assert!(
            directed_target_blockers(&state, "fix", &failing).is_empty(),
            "an edge routing on the gate failing must stay open while it fails"
        );
        let passing = results(&[("ci", gate_result(true, 0))]);
        assert!(directed_target_blockers(&state, "merge", &passing).is_empty());
        assert_eq!(
            directed_target_blockers(&state, "fix", &passing),
            vec!["ci".to_string()]
        );
    }

    #[test]
    fn directed_guard_evidence_edge_with_accepts_is_not_gated() {
        // Legacy state with accepts: the loop falls through a failing gate and
        // lets an evidence-conditioned edge fire, so `--to` may too.
        let mut state = make_state(vec![
            conditional("retry", vec![("decision", serde_json::json!("retry"))]),
            unconditional("done"),
        ]);
        state.accepts = make_accepts(vec!["decision"]);
        state.gates.insert("locked".into(), locked_gate());
        let failing = results(&[("locked", gate_result(false, 1))]);
        assert!(!directed_target_guard_gates(&state, "done").is_empty());
        assert!(directed_target_guard_gates(&state, "retry").is_empty());
        assert!(directed_target_blockers(&state, "retry", &failing).is_empty());
        assert_eq!(
            directed_target_blockers(&state, "done", &failing),
            vec!["locked".to_string()]
        );
    }

    #[test]
    fn directed_guard_legacy_state_without_accepts_blocks_every_edge() {
        let mut state = make_state(vec![conditional(
            "done",
            vec![("vars.MODE", serde_json::json!("x"))],
        )]);
        state.gates.insert("locked".into(), locked_gate());
        assert_eq!(
            directed_target_blockers(
                &state,
                "done",
                &results(&[("locked", gate_result(false, 1))])
            ),
            vec!["locked".to_string()]
        );
    }

    #[test]
    fn directed_guard_refuses_only_when_every_edge_to_target_is_blocked() {
        let mut state = make_state(vec![
            conditional("done", vec![("gates.ci.exit_code", serde_json::json!(0))]),
            conditional("done", vec![("decision", serde_json::json!("skip"))]),
        ]);
        state.accepts = make_accepts(vec!["decision"]);
        state.gates.insert("ci".into(), locked_gate());
        assert!(
            directed_target_guard_gates(&state, "done").is_empty(),
            "an ungated edge to the target means no gate needs to run"
        );
        assert!(directed_target_blockers(
            &state,
            "done",
            &results(&[("ci", gate_result(false, 1))])
        )
        .is_empty());
    }

    // A gate declared `overridable: false` ignores an override record already
    // in the log (written by an older koto, or appended by hand): the gate is
    // evaluated for real, a GateEvaluated event is emitted, and the real
    // output -- not the override value -- drives `gates.<name>.*` routing.
    #[test]
    fn non_overridable_gate_ignores_logged_override_and_routes_on_real_output() {
        use crate::template::types::Gate;

        // The override claims exit_code 0, which would route to "merged".
        let override_val = serde_json::json!({"exit_code": 0, "error": ""});
        let all_events = override_events("route", "verdict", override_val);

        let mut gate = make_gate_def("command");
        gate.command = "exit 1".to_string();
        gate.overridable = false;
        let mut gates = BTreeMap::new();
        gates.insert("verdict".to_string(), gate);

        let terminal = |directive: &str| TemplateState {
            directive: directive.to_string(),
            details: String::new(),
            transitions: vec![],
            terminal: true,
            gates: BTreeMap::new(),
            accepts: None,
            integration: None,
            default_action: None,
            materialize_children: None,
            failure: false,
            skipped_marker: false,
            skip_if: None,
            result: None,
            clear_on_entry: Vec::new(),
            directive_rules: Vec::new(),
            wait: Vec::new(),
            title: None,
        };
        let template = make_template(vec![
            (
                "route",
                TemplateState {
                    directive: "Route.".to_string(),
                    details: String::new(),
                    transitions: vec![
                        conditional(
                            "merged",
                            vec![("gates.verdict.exit_code", serde_json::json!(0))],
                        ),
                        conditional(
                            "waiting",
                            vec![("gates.verdict.exit_code", serde_json::json!(1))],
                        ),
                    ],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            ("merged", terminal("Merged.")),
            ("waiting", terminal("Waiting.")),
        ]);

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        let evaluated_names = std::cell::RefCell::new(Vec::<String>::new());
        let gate_eval = |gates: &BTreeMap<String, Gate>| {
            let mut out = BTreeMap::new();
            for name in gates.keys() {
                evaluated_names.borrow_mut().push(name.clone());
                out.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(out)
        };

        let result = advance_until_stop(
            "route",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        assert_eq!(
            evaluated_names.borrow().as_slice(),
            ["verdict".to_string()],
            "the non-overridable gate must go through evaluate_gates"
        );
        assert_eq!(
            result.final_state, "waiting",
            "the real gate output (exit_code 1) must drive routing, not the override"
        );
        let evaluated = appended.iter().any(|p| {
            matches!(p, EventPayload::GateEvaluated { gate, output, .. }
                if gate == "verdict" && output["exit_code"] == 1)
        });
        assert!(
            evaluated,
            "a GateEvaluated event must be emitted for the gate"
        );
    }

    // The same log on an overridable gate still applies the override: the
    // defense only engages for gates that opt out.
    #[test]
    fn overridable_gate_still_applies_logged_override() {
        use crate::template::types::Gate;

        let override_val = serde_json::json!({"exit_code": 0, "error": ""});
        let all_events = override_events("route", "verdict", override_val);

        let mut gates = BTreeMap::new();
        gates.insert("verdict".to_string(), make_gate_def("command"));
        let terminal = |directive: &str| TemplateState {
            directive: directive.to_string(),
            details: String::new(),
            transitions: vec![],
            terminal: true,
            gates: BTreeMap::new(),
            accepts: None,
            integration: None,
            default_action: None,
            materialize_children: None,
            failure: false,
            skipped_marker: false,
            skip_if: None,
            result: None,
            clear_on_entry: Vec::new(),
            directive_rules: Vec::new(),
            wait: Vec::new(),
            title: None,
        };
        let template = make_template(vec![
            (
                "route",
                TemplateState {
                    directive: "Route.".to_string(),
                    details: String::new(),
                    transitions: vec![
                        conditional(
                            "merged",
                            vec![("gates.verdict.exit_code", serde_json::json!(0))],
                        ),
                        conditional(
                            "waiting",
                            vec![("gates.verdict.exit_code", serde_json::json!(1))],
                        ),
                    ],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            ("merged", terminal("Merged.")),
            ("waiting", terminal("Waiting.")),
        ]);

        let mut append = |_p: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);
        let gate_eval = |_gates: &BTreeMap<String, Gate>| Ok(BTreeMap::new());

        let result = advance_until_stop(
            "route",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();
        assert_eq!(result.final_state, "merged");
    }

    // Test 3: one command gate, no active override, evaluation returns non-passing.
    // The blocking condition in GateBlocked must have agent_actionable checked
    // via blocking_conditions_from_gates (tested in next_types.rs). This test
    // verifies the advance loop produces a GateBlocked stop reason for a failing gate.
    #[test]
    fn failing_command_gate_without_override_produces_gate_blocked() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "build".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: String::new(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![
            (
                "build-state",
                TemplateState {
                    directive: "Build.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        // No overrides in the event log.
        let all_events: Vec<Event> = vec![make_event(
            1,
            EventPayload::Transitioned {
                from: None,
                to: "build-state".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
        )];

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        let gate_eval = |gates: &BTreeMap<String, Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "build-state",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Gate blocked.
        assert_eq!(result.final_state, "build-state");
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));

        // GateEvaluated event was emitted for "build".
        let evaluated_build = appended.iter().any(|p| {
            matches!(p, EventPayload::GateEvaluated { gate, outcome, .. }
                if gate == "build" && outcome == "failed")
        });
        assert!(
            evaluated_build,
            "GateEvaluated must be emitted for non-overridden failing gate"
        );
    }

    // Test 4: one gate with active override. The loop must advance past the gate
    // (blocking_conditions empty, status is not gate_blocked).
    #[test]
    fn active_override_causes_gate_to_pass_and_loop_advances() {
        use crate::template::types::Gate;

        let override_val = serde_json::json!({"exit_code": 0, "error": ""});
        let all_events = override_events("blocked", "ci", override_val.clone());

        let mut gates = BTreeMap::new();
        gates.insert(
            "ci".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: String::new(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![
            (
                "blocked",
                TemplateState {
                    directive: "Blocked.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // evaluate_gates would make the gate fail if called, but it shouldn't be.
        let gate_eval = |gates: &BTreeMap<String, Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Failed,
                        output: serde_json::json!({"exit_code": 1, "error": ""}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "blocked",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // The override caused the gate to pass; the loop advanced to terminal state.
        assert_eq!(result.final_state, "done");
        assert!(result.advanced);
        assert!(matches!(result.stop_reason, StopReason::Terminal));
        // Status is NOT gate_blocked.
        assert!(!matches!(result.stop_reason, StopReason::GateBlocked(_)));
    }

    // Test 5: one gate with unknown type and no override_default; evaluation fails.
    // Verifies that the GateEvaluated event is still emitted for unknown-type gates
    // (no override path), and the loop produces GateBlocked.
    #[test]
    fn unknown_gate_type_no_override_default_produces_gate_blocked() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "custom-check".to_string(),
            Gate {
                gate_type: "custom-unknown".to_string(),
                command: String::new(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        let template = make_template(vec![
            (
                "check-state",
                TemplateState {
                    directive: "Check.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let all_events: Vec<Event> = vec![make_event(
            1,
            EventPayload::Transitioned {
                from: None,
                to: "check-state".to_string(),
                condition_type: "auto".to_string(),
                skip_if_matched: None,
                context_assignments: None,
                vars_matched: None,
            },
        )];

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        // Gate evaluator returns an Error outcome for the unknown type.
        let gate_eval = |gates: &BTreeMap<String, Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Error,
                        output: serde_json::json!({"exit_code": -1, "error": "unsupported gate type"}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "check-state",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Gate blocked.
        assert_eq!(result.final_state, "check-state");
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));

        // GateEvaluated was emitted (no override; the gate was actually evaluated).
        let evaluated = appended.iter().any(
            |p| matches!(p, EventPayload::GateEvaluated { gate, .. } if gate == "custom-check"),
        );
        assert!(
            evaluated,
            "GateEvaluated must be emitted for non-overridden gate with unknown type"
        );
    }

    // -----------------------------------------------------------------------
    // Gate backward compatibility: evidence map exclusion for legacy states
    // -----------------------------------------------------------------------

    /// A legacy state (gates present, no gates.* when-clause references) should
    /// advance via an unconditional transition when the gate passes. The gate
    /// output is NOT injected into the resolver evidence map, but the advance
    /// succeeds because the unconditional transition fires.
    #[test]
    fn legacy_state_no_gates_evidence() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "ci_check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "true".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        // Legacy state: transitions do NOT reference gates.* keys.
        let template = make_template(vec![
            (
                "verify",
                TemplateState {
                    directive: "Verify.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("complete")],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            ("complete", {
                let mut s = make_state(vec![]);
                s.terminal = true;
                s
            }),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Gate always passes.
        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Passed,
                        output: serde_json::json!({"passed": true, "exit_code": 0}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "verify",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Advances to terminal state: gate passed, unconditional transition fired.
        assert_eq!(result.final_state, "complete");
        assert!(result.advanced);
        assert!(matches!(result.stop_reason, StopReason::Terminal));
    }

    /// A structured-mode state (gate present, with at least one gates.* when-clause
    /// reference) should inject gate output into the resolver evidence map and
    /// advance when the gate-output condition matches.
    #[test]
    fn structured_state_gates_evidence_present() {
        use crate::template::types::Gate;

        let mut gates = BTreeMap::new();
        gates.insert(
            "ci_check".to_string(),
            Gate {
                gate_type: "command".to_string(),
                command: "true".to_string(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: None,
                completion: None,
                name_filter: None,
                overridable: true,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            },
        );

        // Structured state: transition references gates.ci_check.passed.
        let template = make_template(vec![
            (
                "verify",
                TemplateState {
                    directive: "Verify.".to_string(),
                    details: String::new(),
                    transitions: vec![conditional(
                        "complete",
                        vec![("gates.ci_check.passed", serde_json::json!(true))],
                    )],
                    terminal: false,
                    gates,
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            ("complete", {
                let mut s = make_state(vec![]);
                s.terminal = true;
                s
            }),
        ]);

        let mut append = |_: &EventPayload| -> Result<(), String> { Ok(()) };
        let shutdown = AtomicBool::new(false);

        // Gate always passes with structured output.
        let gate_eval = |gates: &BTreeMap<String, crate::template::types::Gate>| {
            let mut results = BTreeMap::new();
            for name in gates.keys() {
                results.insert(
                    name.clone(),
                    StructuredGateResult {
                        outcome: GateOutcome::Passed,
                        output: serde_json::json!({"passed": true, "exit_code": 0}),
                        ..Default::default()
                    },
                );
            }
            Ok(results)
        };

        let result = advance_until_stop(
            "verify",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gate_eval,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // Advances: gate output injected as gates.ci_check.{passed: true}, matches when clause.
        assert_eq!(result.final_state, "complete");
        assert!(result.advanced);
        assert!(matches!(result.stop_reason, StopReason::Terminal));
    }

    // -----------------------------------------------------------------------
    // conditions_satisfied tests (skip_if runtime evaluator)
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Value routing: `vars.NAME: <string>` conditions
    // (DESIGN-koto-value-routing.md)
    // -----------------------------------------------------------------------

    fn vars_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn mode_routes() -> TemplateState {
        make_state(vec![
            conditional("fast", vec![("vars.MODE", serde_json::json!("auto"))]),
            conditional(
                "slow",
                vec![("vars.MODE", serde_json::json!("interactive"))],
            ),
        ])
    }

    #[test]
    fn value_route_resolves_on_entry_without_evidence() {
        let state = mode_routes();
        let none = serde_json::json!({});
        assert_eq!(
            resolve_transition(&state, &none, false, false, &vars_of(&[("MODE", "auto")])),
            TransitionResolution::Resolved("fast".to_string())
        );
        assert_eq!(
            resolve_transition(
                &state,
                &none,
                false,
                false,
                &vars_of(&[("MODE", "interactive")])
            ),
            TransitionResolution::Resolved("slow".to_string())
        );
    }

    #[test]
    fn value_match_is_exact() {
        let routes = |value: &str| {
            make_state(vec![conditional(
                "hit",
                vec![("vars.V", serde_json::json!(value))],
            )])
        };
        let none = serde_json::json!({});
        let hits = |value: &str, have: &str| {
            resolve_transition(
                &routes(value),
                &none,
                false,
                false,
                &vars_of(&[("V", have)]),
            ) == TransitionResolution::Resolved("hit".to_string())
        };
        assert!(!hits("Auto", "auto"), "case-sensitive");
        assert!(!hits("a", "ab"), "no prefix match");
        assert!(!hits("a", " a"), "no trimming");
        assert!(!hits("a", "a "), "no trimming");
        for ch in [" ", ".", "_", "/", ":", "@", "+", "-", "7"] {
            let value = format!("x{}y", ch);
            assert!(hits(&value, &value), "{:?} matches itself", value);
            assert!(!hits(&value, "xy"), "{:?} matches only itself", value);
        }
    }

    #[test]
    fn empty_variable_matches_no_value_but_is_set_false() {
        let state = make_state(vec![
            conditional("valued", vec![("vars.MODE", serde_json::json!("auto"))]),
            conditional(
                "unset",
                vec![("vars.MODE", serde_json::json!({"is_set": false}))],
            ),
        ]);
        let none = serde_json::json!({});
        for vars in [vars_of(&[("MODE", "")]), HashMap::new()] {
            assert_eq!(
                resolve_transition(&state, &none, false, false, &vars),
                TransitionResolution::Resolved("unset".to_string())
            );
        }
    }

    #[test]
    fn value_condition_ands_with_evidence() {
        let mut state = make_state(vec![conditional(
            "go",
            vec![
                ("vars.MODE", serde_json::json!("auto")),
                ("verdict", serde_json::json!("approve")),
            ],
        )]);
        state.accepts = make_accepts(vec!["verdict"]);
        let vars = vars_of(&[("MODE", "auto")]);
        let approve = serde_json::json!({"verdict": "approve"});
        let reject = serde_json::json!({"verdict": "reject"});
        assert_eq!(
            resolve_transition(&state, &approve, false, true, &vars),
            TransitionResolution::Resolved("go".to_string())
        );
        assert_eq!(
            resolve_transition(&state, &reject, false, true, &vars),
            TransitionResolution::NeedsEvidence
        );
        assert_eq!(
            resolve_transition(
                &state,
                &approve,
                false,
                true,
                &vars_of(&[("MODE", "interactive")])
            ),
            TransitionResolution::NeedsEvidence
        );
    }

    #[test]
    fn unmatched_value_routes_ask_for_evidence_or_take_the_fallback() {
        let none = serde_json::json!({});
        let vars = vars_of(&[("MODE", "interactive")]);
        let only_auto = make_state(vec![conditional(
            "fast",
            vec![("vars.MODE", serde_json::json!("auto"))],
        )]);
        assert_eq!(
            resolve_transition(&only_auto, &none, false, false, &vars),
            TransitionResolution::NeedsEvidence
        );
        let with_fallback = make_state(vec![
            conditional("fast", vec![("vars.MODE", serde_json::json!("auto"))]),
            unconditional("slow"),
        ]);
        // Entered by auto-advance: the directive still gets its turn.
        assert_eq!(
            resolve_transition(&with_fallback, &none, false, false, &vars),
            TransitionResolution::NeedsEvidence
        );
        // Entered with fresh evidence: the fallback fires.
        let submitted = serde_json::json!({"note": "x"});
        assert_eq!(
            resolve_transition(&with_fallback, &submitted, false, true, &vars),
            TransitionResolution::Resolved("slow".to_string())
        );
    }

    #[test]
    fn a_vars_condition_never_reads_submitted_evidence() {
        let state = mode_routes();
        let forged = serde_json::json!({"vars": {"MODE": "auto"}});
        assert_eq!(
            resolve_transition(&state, &forged, false, true, &HashMap::new()),
            TransitionResolution::NeedsEvidence
        );
        let mut conditions = BTreeMap::new();
        conditions.insert("vars.MODE".to_string(), serde_json::json!("auto"));
        assert!(!conditions_satisfied(&conditions, &forged, &HashMap::new()));
    }

    #[test]
    fn skip_if_value_condition_matches_by_value() {
        let mut conditions = BTreeMap::new();
        conditions.insert("vars.MODE".to_string(), serde_json::json!("auto"));
        let none = serde_json::json!({});
        assert!(conditions_satisfied(
            &conditions,
            &none,
            &vars_of(&[("MODE", "auto")])
        ));
        assert!(!conditions_satisfied(
            &conditions,
            &none,
            &vars_of(&[("MODE", "interactive")])
        ));
        assert!(!conditions_satisfied(&conditions, &none, &HashMap::new()));
    }

    #[test]
    fn vars_matched_records_value_conditions_only() {
        let state = make_state(vec![
            conditional(
                "both",
                vec![
                    ("vars.MODE", serde_json::json!("auto")),
                    ("vars.ARM", serde_json::json!("with-rule")),
                    ("vars.OPT", serde_json::json!({"is_set": true})),
                    ("verdict", serde_json::json!("approve")),
                ],
            ),
            conditional(
                "presence",
                vec![("vars.OPT", serde_json::json!({"is_set": false}))],
            ),
            unconditional("fallback"),
        ]);
        let matched = vars_matched_for(&state, Some(0), None).unwrap();
        assert_eq!(matched.len(), 2);
        assert_eq!(matched["MODE"], "auto");
        assert_eq!(matched["ARM"], "with-rule");
        assert_eq!(vars_matched_for(&state, Some(1), None), None);
        assert_eq!(vars_matched_for(&state, Some(2), None), None);
        assert_eq!(vars_matched_for(&state, None, None), None);
        // A skip_if value condition is recorded even when the edge has none.
        let mut skip = BTreeMap::new();
        skip.insert(
            "vars.ISSUE_SOURCE".to_string(),
            serde_json::json!("plan_outline"),
        );
        skip.insert("mode".to_string(), serde_json::json!("plan_backed"));
        let from_skip = vars_matched_for(&state, Some(2), Some(&skip)).unwrap();
        assert_eq!(from_skip.len(), 1);
        assert_eq!(from_skip["ISSUE_SOURCE"], "plan_outline");
    }

    #[test]
    fn skip_if_conditions_satisfied_vars_set() {
        // vars.NAME: {is_set: true} must return true when the variable is present
        // and non-empty.
        let mut conditions = BTreeMap::new();
        conditions.insert(
            "vars.MY_VAR".to_string(),
            serde_json::json!({"is_set": true}),
        );

        let evidence = serde_json::json!({});
        let mut vars = HashMap::new();
        vars.insert("MY_VAR".to_string(), "some-value".to_string());

        assert!(
            conditions_satisfied(&conditions, &evidence, &vars),
            "conditions_satisfied should return true when variable is set"
        );
    }

    #[test]
    fn skip_if_conditions_satisfied_vars_unset() {
        // vars.NAME: {is_set: true} must return false when the variable is absent.
        let mut conditions = BTreeMap::new();
        conditions.insert(
            "vars.MY_VAR".to_string(),
            serde_json::json!({"is_set": true}),
        );

        let evidence = serde_json::json!({});
        let vars = HashMap::new(); // variable not present

        assert!(
            !conditions_satisfied(&conditions, &evidence, &vars),
            "conditions_satisfied should return false when variable is absent"
        );
    }

    #[test]
    fn skip_if_conditions_satisfied_vars_is_set_false_matches_absent() {
        // vars.NAME: {is_set: false} must return true when the variable is absent.
        let mut conditions = BTreeMap::new();
        conditions.insert(
            "vars.MY_VAR".to_string(),
            serde_json::json!({"is_set": false}),
        );

        let evidence = serde_json::json!({});
        let vars = HashMap::new(); // variable not present

        assert!(
            conditions_satisfied(&conditions, &evidence, &vars),
            "conditions_satisfied should return true when is_set: false and variable is absent"
        );
    }

    #[test]
    fn skip_if_conditions_satisfied_scalar_equality() {
        // Non-vars keys use dot-path equality against the merged evidence.
        let mut conditions = BTreeMap::new();
        conditions.insert("status".to_string(), serde_json::json!("ready"));

        let evidence = serde_json::json!({"status": "ready"});

        assert!(
            conditions_satisfied(&conditions, &evidence, &HashMap::new()),
            "conditions_satisfied should return true when scalar evidence matches"
        );
    }

    #[test]
    fn skip_if_conditions_satisfied_scalar_mismatch_returns_false() {
        let mut conditions = BTreeMap::new();
        conditions.insert("status".to_string(), serde_json::json!("ready"));

        let evidence = serde_json::json!({"status": "pending"});

        assert!(
            !conditions_satisfied(&conditions, &evidence, &HashMap::new()),
            "conditions_satisfied should return false when scalar evidence does not match"
        );
    }

    #[test]
    fn skip_if_fires_on_advance() {
        // A state with skip_if: {vars.SKIP: {is_set: true}} and a single unconditional
        // transition should auto-advance via skip_if when the variable is set.
        // The WorkflowInitialized event supplies the variable.
        let template = make_template(vec![
            (
                "skippable",
                TemplateState {
                    directive: "Skippable.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: {
                        let mut m = BTreeMap::new();
                        m.insert("vars.SKIP".to_string(), serde_json::json!({"is_set": true}));
                        Some(m)
                    },
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        // Provide a WorkflowInitialized event that sets SKIP.
        let all_events = vec![Event {
            seq: 1,
            timestamp: "2026-04-01T00:00:00Z".to_string(),
            event_type: "workflow_initialized".to_string(),
            payload: EventPayload::WorkflowInitialized {
                template_path: "test.md".to_string(),
                variables: {
                    let mut m = HashMap::new();
                    m.insert("SKIP".to_string(), "true".to_string());
                    m
                },
                spawn_entry: None,
                machine: None,
            },
            idempotency_hash: None,
        }];

        let mut appended: Vec<EventPayload> = Vec::new();
        let mut append = |payload: &EventPayload| -> Result<(), String> {
            appended.push(payload.clone());
            Ok(())
        };
        let shutdown = AtomicBool::new(false);

        let result = advance_until_stop(
            "skippable",
            &template,
            &BTreeMap::new(),
            &all_events,
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &shutdown,
        )
        .unwrap();

        // skip_if fired: auto-advanced to terminal "done".
        assert_eq!(result.final_state, "done");
        assert!(result.advanced);
        assert_eq!(result.stop_reason, StopReason::Terminal);

        // The Transitioned event must have condition_type = "skip_if".
        let skip_event = appended.iter().find(|p| {
            matches!(p, EventPayload::Transitioned { condition_type, .. }
                if condition_type == "skip_if")
        });
        assert!(
            skip_event.is_some(),
            "expected a Transitioned event with condition_type 'skip_if'"
        );

        // The Transitioned event must carry skip_if_matched.
        if let Some(EventPayload::Transitioned {
            skip_if_matched, ..
        }) = skip_event
        {
            assert!(
                skip_if_matched.is_some(),
                "skip_if_matched should be Some in the Transitioned event"
            );
        }
    }

    #[test]
    fn vars_when_clause_reads_the_overlay() {
        // The `vars.*` staleness site. The log carries no variables at all, so
        // the base map built before the first iteration cannot satisfy
        // `vars.SKIP`. Only the overlay can -- and the loop re-reads it per
        // iteration, which is what a value produced mid-tick depends on.
        let template = make_template(vec![
            (
                "skippable",
                TemplateState {
                    directive: "Skippable.".to_string(),
                    details: String::new(),
                    transitions: vec![unconditional("done")],
                    terminal: false,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: {
                        let mut m = BTreeMap::new();
                        m.insert("vars.SKIP".to_string(), serde_json::json!({"is_set": true}));
                        Some(m)
                    },
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
            (
                "done",
                TemplateState {
                    directive: "Done.".to_string(),
                    details: String::new(),
                    transitions: vec![],
                    terminal: true,
                    gates: BTreeMap::new(),
                    accepts: None,
                    integration: None,
                    default_action: None,
                    materialize_children: None,
                    failure: false,
                    skipped_marker: false,
                    skip_if: None,
                    result: None,
                    clear_on_entry: Vec::new(),
                    directive_rules: Vec::new(),
                    wait: Vec::new(),
                    title: None,
                },
            ),
        ]);

        let fired_via_skip_if = |overlay: &VariableOverlay| -> bool {
            let mut appended: Vec<EventPayload> = Vec::new();
            let mut append = |payload: &EventPayload| -> Result<(), String> {
                appended.push(payload.clone());
                Ok(())
            };
            let shutdown = AtomicBool::new(false);

            advance_until_stop(
                "skippable",
                &template,
                &BTreeMap::new(),
                &[],
                &mut append,
                &noop_gates,
                &unavailable_integration,
                &noop_action,
                overlay,
                &shutdown,
            )
            .unwrap();

            appended.iter().any(|p| {
                matches!(p, EventPayload::Transitioned { condition_type, .. }
                    if condition_type == "skip_if")
            })
        };

        let overlay = VariableOverlay::new();
        overlay.insert("SKIP", "true");
        assert!(
            fired_via_skip_if(&overlay),
            "a name written to the overlay must satisfy a vars.* when-clause"
        );

        // Control: the same template, the same empty log, an empty overlay.
        // Nothing satisfies `vars.SKIP`, so the skip_if branch must not fire.
        assert!(
            !fired_via_skip_if(&VariableOverlay::new()),
            "an empty overlay must leave vars.* evaluation exactly as it was"
        );
    }

    #[test]
    fn resolve_value_walks_a_request_leg_payload() {
        // Mirrors `resolve_gates_path_walks_a_request_leg_payload` in
        // src/template/types.rs: same inputs, same answers.
        let evidence = serde_json::json!({"gates": {"leg": {
            "outcome": "scoped",
            "payload": {"outcome": "scoped", "detail": {"kind": "split"}}
        }}});
        assert_eq!(
            resolve_value(&evidence, "gates.leg.payload.outcome"),
            Some(&serde_json::json!("scoped"))
        );
        assert_eq!(
            resolve_value(&evidence, "gates.leg.payload.detail.kind"),
            Some(&serde_json::json!("split"))
        );
        assert_eq!(resolve_value(&evidence, "gates.leg.payload.missing"), None);
    }

    // -----------------------------------------------------------------------
    // request-leg gates driving the advance loop
    // -----------------------------------------------------------------------

    mod request_leg_routing {
        use super::*;
        use crate::engine::request_store::{
            attach_leg, create_request, record_result, AttachLeg, AttachingSession, LegResult,
            LegSpec, NewRequest, RequestBounds, ValidatedRequestId,
        };
        use crate::engine::types::{
            LegDeclaration, LegResultSource, TemplateIdentity, TerminalOutcome, WorkflowResult,
        };
        use std::io::Write;
        use std::path::Path;

        const TS: &str = "2026-01-01T00:00:00.000Z";

        fn seed(root: &Path) -> String {
            let spec = NewRequest {
                requested_by: "deliver".to_string(),
                coordinator_of_record: "deliver".to_string(),
                legs: vec![LegSpec {
                    name: "scope".to_string(),
                    declaration: LegDeclaration {
                        role: "scope".to_string(),
                        template: "scope.md".into(),
                        inputs: serde_json::json!("brief"),
                    },
                }],
                inputs: None,
                created_at: TS.to_string(),
            };
            create_request(root, &spec, &RequestBounds::default())
                .unwrap()
                .as_str()
                .to_string()
        }

        /// Attach a root session to the leg and promote `payload` onto it,
        /// the path `/scope`'s terminal tick takes.
        fn promote(root: &Path, req: &str, payload: serde_json::Value) {
            let id = ValidatedRequestId::new(req).unwrap();
            attach_leg(
                root,
                &id,
                &AttachLeg {
                    leg_name: "scope".to_string(),
                    session: AttachingSession {
                        session_id: "scope-run".to_string(),
                        template: Some(TemplateIdentity {
                            name: Some("scope".to_string()),
                            hash: "h".to_string(),
                            source: "scope.md".to_string(),
                        }),
                        variables: BTreeMap::new(),
                        bindings: HashMap::new(),
                        terminal_state: None,
                        pointer: None,
                    },
                    issued_by: None,
                    timestamp: TS.to_string(),
                    observed: crate::engine::types::LegStamp::observed(None, None),
                },
            )
            .unwrap();
            record_result(
                root,
                &id,
                &LegResult {
                    leg_name: "scope".to_string(),
                    result: WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "scoped".to_string(),
                        payload: Some(payload),
                    },
                    source: LegResultSource::Promoted,
                    issued_by: None,
                    timestamp: TS.to_string(),
                    final_state: Some("done".to_string()),
                    observed: crate::engine::types::LegStamp::observed(None, None),
                },
            )
            .unwrap();
        }

        /// Compile `run_state` (indented under `run:`) as the initial state
        /// of a template with terminals `scoped`, `declined`, and `absent`,
        /// strictly, so the fixture is a template authors can actually ship.
        fn compile_template(run_state: &str) -> CompiledTemplate {
            let src = format!(
                "---\nname: deliver\nversion: \"1.0\"\ninitial_state: run\nstates:\n  run:\n{run_state}  scoped:\n    terminal: true\n  declined:\n    terminal: true\n  absent:\n    terminal: true\n---\n\n## run\n\nRun.\n\n## scoped\n\nScoped.\n\n## declined\n\nDeclined.\n\n## absent\n\nAbsent.\n"
            );
            let mut f = tempfile::NamedTempFile::new().unwrap();
            f.write_all(src.as_bytes()).unwrap();
            crate::template::compile::compile(f.path(), true)
                .unwrap_or_else(|e| panic!("fixture must compile strictly: {e}"))
        }

        /// The `/deliver` `scope_run` shape: a non-overridable leg gate
        /// routed on the payload's outcome, copying `pr` into context.
        fn scope_run(req: &str) -> CompiledTemplate {
            compile_template(&format!(
                "    gates:\n      leg:\n        type: request-leg\n        request: {req}\n        leg: scope\n        overridable: false\n    transitions:\n      - target: scoped\n        when:\n          gates.leg.payload.outcome: scoped\n        context_assignments:\n          pr: \"${{gates.leg.payload.pr}}\"\n          kind: \"${{gates.leg.payload.detail.kind}}\"\n          from: \"${{gates.leg.final_state}}\"\n      - target: declined\n        when:\n          gates.leg.payload.outcome: declined\n"
            ))
        }

        fn run(
            template: &CompiledTemplate,
            root: &Path,
            evidence: BTreeMap<String, serde_json::Value>,
        ) -> (AdvanceResult, Vec<EventPayload>) {
            let dir = tempfile::tempdir().unwrap();
            let mut appended: Vec<EventPayload> = Vec::new();
            let mut append = |payload: &EventPayload| -> Result<(), String> {
                appended.push(payload.clone());
                Ok(())
            };
            let gates = |gates: &BTreeMap<String, crate::template::types::Gate>| {
                Ok(crate::gate::evaluate_gates_with_request_store(
                    gates,
                    dir.path(),
                    &crate::action::CommandEnv::inherit(),
                    None,
                    None,
                    None,
                    Some(root),
                    None,
                ))
            };
            let result = advance_until_stop(
                "run",
                template,
                &evidence,
                &[],
                &mut append,
                &gates,
                &unavailable_integration,
                &noop_action,
                &VariableOverlay::new(),
                &AtomicBool::new(false),
            )
            .unwrap();
            (result, appended)
        }

        fn transitioned_to(
            events: &[EventPayload],
        ) -> Option<(String, Option<BTreeMap<String, String>>)> {
            events.iter().find_map(|e| match e {
                EventPayload::Transitioned {
                    to,
                    context_assignments,
                    ..
                } => Some((to.clone(), context_assignments.clone())),
                _ => None,
            })
        }

        #[test]
        fn an_open_leg_blocks_then_the_resolved_leg_routes_and_assigns() {
            let store = tempfile::tempdir().unwrap();
            let root = store.path();
            let req = seed(root);
            let template = scope_run(&req);

            // Open: blocked on the gate, not an unresolvable transition.
            let (result, events) = run(&template, root, BTreeMap::new());
            assert_eq!(result.final_state, "run");
            assert!(!result.advanced);
            let StopReason::GateBlocked(conditions) = &result.stop_reason else {
                panic!("expected GateBlocked, got {:?}", result.stop_reason);
            };
            assert_eq!(conditions["leg"].outcome, crate::gate::GateOutcome::Failed);
            assert_eq!(conditions["leg"].output["disposition"], "open");
            assert!(transitioned_to(&events).is_none());
            // The blocking condition reads as temporal and not actionable.
            let blocking = crate::cli::next_types::blocking_conditions_from_gates(
                conditions,
                &template.states["run"].gates,
            );
            assert_eq!(blocking.len(), 1);
            assert_eq!(blocking[0].category, "temporal");
            assert_eq!(blocking[0].condition_type, "request-leg");
            assert!(!blocking[0].agent_actionable);

            // Resolved: the same state advances down the matching arm, and
            // the payload values land in the transition's assignments.
            promote(
                root,
                &req,
                serde_json::json!({
                    "outcome": "scoped",
                    "pr": "https://example.test/pr/7",
                    "detail": {"kind": "split"}
                }),
            );
            let (result, events) = run(&template, root, BTreeMap::new());
            assert_eq!(result.final_state, "scoped");
            assert!(matches!(result.stop_reason, StopReason::Terminal));
            let (to, assignments) = transitioned_to(&events).unwrap();
            assert_eq!(to, "scoped");
            let assignments = assignments.expect("the arm assigns context");
            assert_eq!(assignments["pr"], "https://example.test/pr/7");
            assert_eq!(assignments["kind"], "split");
            assert_eq!(assignments["from"], "done");
        }

        #[test]
        fn routing_on_payload_outcome_fires_only_on_that_value() {
            for (payload, expect_state) in [
                (serde_json::json!({"outcome": "declined"}), "declined"),
                (serde_json::json!({"outcome": "something-else"}), "run"),
                (serde_json::json!({"step": "plan"}), "run"),
            ] {
                let store = tempfile::tempdir().unwrap();
                let root = store.path();
                let req = seed(root);
                promote(root, &req, payload.clone());
                let (result, _) = run(&scope_run(&req), root, BTreeMap::new());
                assert_eq!(result.final_state, expect_state, "payload {payload}");
                if expect_state == "run" {
                    // The gate passed but no arm matched: a resolved leg
                    // with an unknown outcome is not silently routed.
                    assert!(
                        matches!(result.stop_reason, StopReason::UnresolvableTransition),
                        "payload {payload}: {:?}",
                        result.stop_reason
                    );
                }
            }
        }

        #[test]
        fn a_missing_leg_can_route_on_disposition_missing() {
            let store = tempfile::tempdir().unwrap();
            let root = store.path();
            let template = compile_template(
                "    gates:\n      leg:\n        type: request-leg\n        request: req-never-created\n        leg: scope\n        overridable: false\n    transitions:\n      - target: absent\n        when:\n          gates.leg.disposition: missing\n      - target: scoped\n        when:\n          gates.leg.disposition: resolved\n",
            );
            let (result, _) = run(&template, root, BTreeMap::new());
            assert_eq!(result.final_state, "absent");
        }

        #[test]
        fn a_mixed_gate_and_evidence_arm_routes_an_unbound_leg() {
            let store = tempfile::tempdir().unwrap();
            let root = store.path();
            let req = seed(root);
            let template = compile_template(&format!(
                "    accepts:\n      child_returned:\n        type: enum\n        values: [\"yes\", \"no\"]\n        required: true\n    gates:\n      scope_leg:\n        type: request-leg\n        request: {req}\n        leg: scope\n        overridable: false\n    transitions:\n      - target: absent\n        when:\n          gates.scope_leg.bound: false\n          child_returned: \"yes\"\n      - target: scoped\n        when:\n          gates.scope_leg.bound: true\n          gates.scope_leg.payload.outcome: scoped\n"
            ));

            // Unbound and no evidence yet: the agent is asked for it.
            let (result, _) = run(&template, root, BTreeMap::new());
            assert_eq!(result.final_state, "run");
            assert!(matches!(
                result.stop_reason,
                StopReason::EvidenceRequired { .. }
            ));

            // The child returned without ever binding: the absent arm fires.
            let mut evidence = BTreeMap::new();
            evidence.insert("child_returned".to_string(), serde_json::json!("yes"));
            let (result, _) = run(&template, root, evidence.clone());
            assert_eq!(result.final_state, "absent");

            // Once bound and resolved, the same evidence no longer matches the
            // absent arm and the outcome arm routes instead.
            promote(root, &req, serde_json::json!({"outcome": "scoped"}));
            let (result, _) = run(&template, root, evidence);
            assert_eq!(result.final_state, "scoped");
        }
    }

    // -----------------------------------------------------------------------
    // check events: attempt stamps, and which appends are fatal
    // -----------------------------------------------------------------------

    fn command_gate(command: &str) -> crate::template::types::Gate {
        serde_json::from_value(serde_json::json!({"type": "command", "command": command})).unwrap()
    }

    /// A failing command-gate result whose script printed `findings`.
    fn failing_gate_result(name: &str, findings: Vec<Finding>) -> StructuredGateResult {
        let check = CheckOutput {
            findings,
            ..Default::default()
        };
        let (findings, failure) = build_failure(name, Some(check), "command exited with status 1");
        StructuredGateResult {
            outcome: GateOutcome::Failed,
            output: serde_json::json!({"exit_code": 1, "error": ""}),
            failure: Some(failure),
            findings,
            duration_ms: Some(7),
            context_reads: Vec::new(),
            poll: None,
            decider_checks: Vec::new(),
            decider_fallbacks: Vec::new(),
            markers: Default::default(),
        }
    }

    #[test]
    fn check_reason_names_why_a_judged_check_did_not_pass() {
        let with = |outcome: GateOutcome, output: serde_json::Value, findings: Vec<Finding>| {
            let mut r = failing_gate_result("g", findings);
            r.outcome = outcome;
            r.output = output;
            r
        };
        let exit = |code: i64| serde_json::json!({"exit_code": code, "error": ""});
        let kind = |k: &str| serde_json::json!({"exit_code": -1, "error": "x", "failure_kind": k});
        let cases = [
            (
                with(
                    GateOutcome::Failed,
                    exit(1),
                    vec![finding("E1", FindingLevel::Error)],
                ),
                Some("rule_failed"),
            ),
            (
                with(
                    GateOutcome::Failed,
                    exit(2),
                    vec![finding("E1", FindingLevel::Error)],
                ),
                Some("rule_failed"),
            ),
            (
                with(
                    GateOutcome::Failed,
                    exit(2),
                    vec![finding("W1", FindingLevel::Warning)],
                ),
                Some("undecided"),
            ),
            (
                with(GateOutcome::Failed, exit(2), vec![]),
                Some("undecided"),
            ),
            (
                with(GateOutcome::Failed, exit(1), vec![]),
                Some("no_finding"),
            ),
            (
                with(GateOutcome::Failed, exit(127), vec![]),
                Some("no_finding"),
            ),
            (
                with(
                    GateOutcome::Failed,
                    serde_json::json!({"exists": false, "error": ""}),
                    vec![],
                ),
                Some("no_finding"),
            ),
            (
                with(GateOutcome::TimedOut, kind("timed_out"), vec![]),
                Some("timed_out"),
            ),
            (
                with(GateOutcome::Error, kind("spawn_failed"), vec![]),
                Some("spawn_failed"),
            ),
            (
                with(GateOutcome::Error, kind("wait_failed"), vec![]),
                Some("error"),
            ),
            (
                with(
                    GateOutcome::Error,
                    serde_json::json!({"error": "decider down"}),
                    vec![],
                ),
                Some("error"),
            ),
            (with(GateOutcome::Passed, exit(0), vec![]), None),
            (with(GateOutcome::Pending, exit(75), vec![]), None),
        ];
        for (i, (result, want)) in cases.iter().enumerate() {
            assert_eq!(check_reason(result), *want, "case {i}");
        }
    }

    #[test]
    fn check_fields_log_the_reason_readiness_and_whether_the_fallback_is_among_the_findings() {
        let stamp = AttemptStamp {
            attempt: 1,
            visit_attempt: 1,
        };
        let mut no_finding = failing_gate_result("g", vec![]);
        no_finding.markers.not_ready = true;
        let fields = check_fields(&no_finding, "g", stamp, &[], "s");
        assert_eq!(fields.reason.as_deref(), Some("no_finding"));
        assert!(fields.not_ready);
        assert!(fields.fallback_logged);
        assert!(fields
            .findings
            .iter()
            .any(|f| f.rule_id == "g" && f.level == FindingLevel::Error));

        let own = failing_gate_result("g", vec![finding("E1", FindingLevel::Error)]);
        let fields = check_fields(&own, "g", stamp, &[], "s");
        assert_eq!(fields.reason.as_deref(), Some("rule_failed"));
        assert!(!fields.not_ready);
        assert!(!fields.fallback_logged);

        // The new fields serialize only when set, so a passing check's
        // event is logged as before.
        let passed = StructuredGateResult {
            outcome: GateOutcome::Passed,
            output: serde_json::json!({"exit_code": 0, "error": ""}),
            ..Default::default()
        };
        let fields = check_fields(&passed, "g", stamp, &[], "s");
        let json = serde_json::to_value(&fields).unwrap();
        for absent in ["reason", "not_ready", "fallback_logged"] {
            assert!(json.get(absent).is_none(), "{absent}: {json}");
        }
    }

    fn finding(rule: &str, level: FindingLevel) -> Finding {
        Finding {
            rule_id: rule.to_string(),
            level,
            message: "m".to_string(),
            path: None,
            line: None,
            column: None,
            rule_ref: None,
            effect_landed: None,
            message_source: crate::findings::MessageSource::Check,
            unit: None,
        }
    }

    fn gated_state(gates: &[&str]) -> TemplateState {
        TemplateState {
            directive: "Check.".to_string(),
            details: String::new(),
            transitions: vec![unconditional("done")],
            terminal: false,
            gates: gates
                .iter()
                .map(|g| (g.to_string(), command_gate("false")))
                .collect(),
            accepts: None,
            integration: None,
            default_action: None,
            materialize_children: None,
            failure: false,
            skipped_marker: false,
            skip_if: None,
            result: None,
            clear_on_entry: Vec::new(),
            directive_rules: Vec::new(),
            wait: Vec::new(),
            title: None,
        }
    }

    fn event(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: String::new(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    /// A failing gate that read `note` (absent) and `other` (present).
    fn gate_with_reads() -> StructuredGateResult {
        let mut result = failing_gate_result("lint", vec![]);
        result.context_reads = vec![
            crate::session::context_log::ContextReadRecord::content("note", None).unwrap(),
            crate::session::context_log::ContextReadRecord::content("other", Some(b"x")).unwrap(),
        ];
        result
    }

    fn run_with_reads(appended: &mut Vec<EventPayload>) -> Result<AdvanceResult, AdvanceError> {
        let template = make_template(vec![("check", gated_state(&["lint"]))]);
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.push(p.clone());
            Ok(())
        };
        let gates = |_: &BTreeMap<String, crate::template::types::Gate>| {
            let mut out = BTreeMap::new();
            out.insert("lint".to_string(), gate_with_reads());
            Ok(out)
        };
        advance_until_stop(
            "check",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn a_gates_reads_are_appended_immediately_before_its_gate_evaluated() {
        let mut appended = Vec::new();
        run_with_reads(&mut appended).unwrap();
        let types: Vec<&str> = appended.iter().map(|p| p.type_name()).collect();
        assert_eq!(
            types,
            vec!["context_read", "context_read", "gate_evaluated"]
        );
        match &appended[0] {
            EventPayload::ContextRead {
                key,
                reader,
                state,
                present,
                hash,
                gate,
                ..
            } => {
                assert_eq!(key, "note");
                assert_eq!(reader, "gate");
                assert_eq!(state, "check");
                assert!(!present);
                assert_eq!(*hash, None);
                assert_eq!(gate.as_deref(), Some("lint"));
            }
            other => panic!("expected a read, got {other:?}"),
        }
    }

    /// With the reads' appends failing, the tick ends exactly as it does
    /// when they land, and the gate's own record is still written.
    #[test]
    fn failing_read_appends_leave_the_tick_unchanged() {
        let mut logged = Vec::new();
        let expected = run_with_reads(&mut logged).unwrap();

        let _hook = crate::session::context_log::fail_best_effort_appends();
        crate::session::context_log::take_warnings();
        let mut appended = Vec::new();
        let result = run_with_reads(&mut appended).unwrap();
        assert_eq!(result, expected);
        let types: Vec<&str> = appended.iter().map(|p| p.type_name()).collect();
        assert_eq!(types, vec!["gate_evaluated"]);
        // Each refused read warns on stderr, naming its key.
        assert_eq!(
            crate::session::context_log::take_warnings(),
            vec![
                "warning: failed to record context_read for context key \"note\": test hook: append refused",
                "warning: failed to record context_read for context key \"other\": test hook: append refused",
            ]
        );
    }

    #[test]
    fn a_failed_gate_evaluated_append_still_fails_the_tick() {
        let template = make_template(vec![("check", gated_state(&["lint"]))]);
        let mut append = |p: &EventPayload| -> Result<(), String> {
            match p {
                EventPayload::GateEvaluated { .. } => Err("disk full".to_string()),
                _ => Ok(()),
            }
        };
        let gates = |_: &BTreeMap<String, crate::template::types::Gate>| {
            let mut out = BTreeMap::new();
            out.insert("lint".to_string(), failing_gate_result("lint", vec![]));
            Ok(out)
        };
        let result = advance_until_stop(
            "check",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &AtomicBool::new(false),
        );
        assert!(
            matches!(result, Err(AdvanceError::PersistenceError(_))),
            "{result:?}"
        );
    }

    #[test]
    fn a_failed_default_action_executed_append_leaves_the_outcome_unchanged() {
        let failing_append = |p: &EventPayload| -> Result<(), String> {
            match p {
                EventPayload::DefaultActionExecuted { .. } => Err("disk full".to_string()),
                _ => Ok(()),
            }
        };

        // A failing action stops at its `__action__` condition either way.
        let template = action_failure_template(BTreeMap::new());
        let mut append = failing_append;
        let action = |_: &str, _: &ActionDecl, _: bool| failed_action(FailureKind::NonzeroExit, 2);
        let result = advance_until_stop(
            "run",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.final_state, "run");
        let StopReason::GateBlocked(conditions) = &result.stop_reason else {
            panic!("expected the action failure, got {:?}", result.stop_reason);
        };
        assert!(conditions.contains_key(ACTION_CONDITION_NAME));

        // A succeeding action still delivers its capture and advances.
        let mut decl = make_action_decl("echo main");
        decl.capture_stdout_as = Some("BRANCH".to_string());
        let mut template = action_failure_template(BTreeMap::new());
        template.states.get_mut("run").unwrap().default_action = Some(decl);
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            failing_append(p)?;
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let overlay = VariableOverlay::new();
        let action = |_: &str, _: &ActionDecl, _: bool| executed("main\n");
        let result = advance_until_stop(
            "run",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &overlay,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.final_state, "done");
        assert_eq!(overlay.get("BRANCH").as_deref(), Some("main"));
        assert!(appended
            .borrow()
            .iter()
            .any(|p| matches!(p, EventPayload::VariableCaptured { .. })));
    }

    #[test]
    fn a_working_dir_rejection_appends_nothing_and_is_no_attempt() {
        let template = action_failure_template(BTreeMap::new());
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let action =
            |_: &str, _: &ActionDecl, _: bool| match failed_action(FailureKind::SpawnFailed, -1) {
                ActionResult::Failed {
                    command,
                    failure_kind,
                    exit_code,
                    stdout,
                    stderr,
                    truncated,
                    check,
                    duration_ms,
                    ..
                } => ActionResult::Failed {
                    command,
                    failure_kind,
                    exit_code,
                    stdout,
                    stderr,
                    truncated,
                    check,
                    duration_ms,
                    spawned: false,
                },
                other => other,
            };
        let result = advance_until_stop(
            "run",
            &template,
            &BTreeMap::new(),
            &[],
            &mut append,
            &noop_gates,
            &unavailable_integration,
            &action,
            &VariableOverlay::new(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(matches!(result.stop_reason, StopReason::GateBlocked(_)));
        assert!(appended.borrow().is_empty(), "{:?}", appended.borrow());
        assert_eq!(result.attempts, None);
    }

    #[test]
    fn gates_of_one_entry_share_a_stamp_and_count_rules_per_check() {
        let template = make_template(vec![("check", gated_state(&["a", "b"]))]);
        let appended = std::cell::RefCell::new(Vec::new());
        let mut append = |p: &EventPayload| -> Result<(), String> {
            appended.borrow_mut().push(p.clone());
            Ok(())
        };
        let gates = |_: &BTreeMap<String, crate::template::types::Gate>| {
            let mut out = BTreeMap::new();
            for name in ["a", "b"] {
                out.insert(
                    name.to_string(),
                    failing_gate_result(
                        name,
                        vec![
                            finding("E501", FindingLevel::Error),
                            finding("E501", FindingLevel::Error),
                            finding("W291", FindingLevel::Warning),
                        ],
                    ),
                );
            }
            Ok(out)
        };
        // One earlier attempt on the state, by gate `a` only.
        let earlier = vec![event(
            1,
            EventPayload::GateEvaluated {
                state: "check".to_string(),
                gate: "a".to_string(),
                output: serde_json::Value::Null,
                outcome: "failed".to_string(),
                timestamp: String::new(),
                check: CheckEventFields {
                    attempt: Some(4),
                    visit_attempt: Some(2),
                    rule_counts: Some(RuleCounts(vec![(
                        "E501".to_string(),
                        RuleCount {
                            visit: 2,
                            session: 4,
                        },
                    )])),
                    ..Default::default()
                },
                streams: None,
                poll: None,
            },
        )];
        let result = advance_until_stop(
            "check",
            &template,
            &BTreeMap::new(),
            &earlier,
            &mut append,
            &gates,
            &unavailable_integration,
            &noop_action,
            &VariableOverlay::new(),
            &AtomicBool::new(false),
        )
        .unwrap();

        let appended = appended.borrow();
        let fields: BTreeMap<&str, &CheckEventFields> = appended
            .iter()
            .filter_map(|p| match p {
                EventPayload::GateEvaluated { gate, check, .. } => Some((gate.as_str(), check)),
                _ => None,
            })
            .collect();
        for f in fields.values() {
            assert_eq!((f.attempt, f.visit_attempt), (Some(5), Some(3)));
            assert_eq!(f.duration_ms, Some(7));
            assert_eq!(f.findings.len(), 3, "warnings are logged too");
        }
        let counts = |g: &str| fields[g].rule_counts.clone().unwrap();
        assert_eq!(
            counts("a").0,
            vec![(
                "E501".to_string(),
                RuleCount {
                    visit: 3,
                    session: 5
                }
            )]
        );
        assert_eq!(
            counts("b").0,
            vec![(
                "E501".to_string(),
                RuleCount {
                    visit: 1,
                    session: 1
                }
            )]
        );

        let attempts = result.attempts.expect("a blocked state has counts");
        assert_eq!((attempts.visit, attempts.session), (3, 5));
        assert_eq!(attempts.rules["a"]["E501"].session, 5);
        assert_eq!(attempts.rules["b"]["E501"].session, 1);
        assert!(!attempts.rules_truncated);
    }

    #[test]
    fn attempt_counts_keep_the_most_recent_100_pairs() {
        let rules = |prefix: &str| {
            RuleCounts(
                (0..50)
                    .map(|i| {
                        (
                            format!("{prefix}{i:02}"),
                            RuleCount {
                                visit: 1,
                                session: 1,
                            },
                        )
                    })
                    .collect(),
            )
        };
        let events: Vec<Event> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, gate)| {
                event(
                    i as u64 + 1,
                    EventPayload::GateEvaluated {
                        state: "check".to_string(),
                        gate: gate.to_string(),
                        output: serde_json::Value::Null,
                        outcome: "failed".to_string(),
                        timestamp: String::new(),
                        check: CheckEventFields {
                            attempt: Some(1),
                            visit_attempt: Some(1),
                            rule_counts: Some(rules("R")),
                            ..Default::default()
                        },
                        streams: None,
                        poll: None,
                    },
                )
            })
            .collect();
        let counts = attempt_counts(&events, "check").unwrap();
        let pairs: usize = counts.rules.values().map(|r| r.len()).sum();
        assert_eq!(pairs, RESPONSE_RULE_PAIRS_CAP);
        assert!(counts.rules_truncated);
        assert!(
            !counts.rules.contains_key("a"),
            "the oldest pairs are the ones dropped"
        );
        assert_eq!(attempt_counts(&[], "check"), None);
    }
}
