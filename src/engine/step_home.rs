//! The koto home a session's steps were taken in, on the steps' own lines in
//! the session log.
//!
//! A step is an event that says a session was started, imported, replaced, or
//! carried on by `koto next` or `koto rewind`, or that an agent session was
//! started or resumed and opened its anchor ([`is_step`]). Its line has two
//! optional fields beside `payload`: `home_id`, the id of the koto home whose
//! koto wrote it ([`crate::home_id`]), and `home_machine`, that machine's
//! name. Both are there or neither is.
//!
//! The fields are on the line and not in [`Event`]: the reader of a session's
//! events drops them, as every older koto does, and whatever copies a log
//! copies its event lines byte for byte. So a step keeps the home it was
//! taken in wherever the log goes.
//!
//! **The id may be missing, never wrong.** A home with no usable id writes the
//! step without the fields and says nothing about it: a step isn't the place
//! for that warning, and never fails for want of an id.
//!
//! `koto init`, `koto next`, `koto rewind` and `koto session import` make the
//! home's id when there is none ([`make_ids`]). Every other command writes the
//! id there is.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::engine::audit::REQUEST_STORE_PREFIX;
use crate::engine::types::{Event, EventPayload};

/// The step's field for the id of the koto home it was taken in.
pub const HOME_ID: &str = "home_id";

/// The step's field for the name of the machine that home is on.
pub const HOME_MACHINE: &str = "home_machine";

/// Whether this process names its koto home on the steps it writes. Off in a
/// process that never said, such as one of koto's own tests of its log, which
/// then neither reads a koto root nor writes a line that differs by host.
const OFF: u8 = 0;
/// The home's id is written when it has one.
const WRITE: u8 = 1;
/// The home's id is made when it has none.
const MAKE: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(OFF);

/// From now on this process's steps name the koto home, when it has an id.
pub fn write_ids() {
    MODE.store(WRITE, Ordering::Relaxed);
}

/// From now on this process's steps name the koto home, and the first one
/// makes the home's id when there is none. A command that writes no step
/// makes none.
pub fn make_ids() {
    MODE.store(MAKE, Ordering::Relaxed);
}

/// Whether an event of type `event_type` is a step. `state` is the state its
/// payload names, when it names one: evidence recorded under a
/// `request_store.` state is koto's own note about a request, which any
/// session can write.
pub fn is_step(event_type: &str, state: Option<&str>) -> bool {
    match event_type {
        "workflow_initialized"
        | "session_imported"
        | "session_absorbed"
        | "anchor_started"
        | "transitioned"
        | "directed_transition"
        | "rewound"
        | "gate_evaluated"
        | "default_action_executed"
        | "instructions_delivered" => true,
        "evidence_submitted" => !state.is_some_and(|s| s.starts_with(REQUEST_STORE_PREFIX)),
        _ => false,
    }
}

/// `event` as its line in the log, without the newline: a step names this
/// koto home, and every other event is as it serializes.
pub fn event_line(event: &Event) -> serde_json::Result<String> {
    let state = match &event.payload {
        EventPayload::EvidenceSubmitted { state, .. } => Some(state.as_str()),
        _ => None,
    };
    name_home(serde_json::to_string(event)?, &event.event_type, state)
}

/// `line`, the JSON object of an event of type `event_type`, as it goes in
/// the log: with this koto home's two fields when it is a step ([`is_step`]).
pub fn name_home(
    line: String,
    event_type: &str,
    state: Option<&str>,
) -> serde_json::Result<String> {
    if !is_step(event_type, state) {
        return Ok(line);
    }
    let make = match MODE.load(Ordering::Relaxed) {
        OFF => return Ok(line),
        mode => mode == MAKE,
    };
    match crate::home_id::for_step(make) {
        Some(id) => with_home(line, &id, &crate::session::version::machine_name_quietly()),
        None => Ok(line),
    }
}

/// `line`, an event's JSON object, with the two fields at its end.
fn with_home(mut line: String, id: &str, machine: &str) -> serde_json::Result<String> {
    let closed = line.pop();
    debug_assert_eq!(closed, Some('}'), "an event serializes to an object");
    for (field, value) in [(HOME_ID, id), (HOME_MACHINE, machine)] {
        line.push_str(&format!(",\"{field}\":{}", serde_json::to_string(value)?));
    }
    line.push('}');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn event() -> Event {
        let payload = EventPayload::Rewound {
            from: "b".to_string(),
            to: "a".to_string(),
            rationale: None,
            opens_epoch: None,
        };
        Event {
            seq: 7,
            timestamp: "2025-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: Some("ab".to_string()),
        }
    }

    /// The fields come after everything an older koto reads, and that part
    /// of the line is the event as it was.
    #[test]
    fn a_step_s_line_is_the_event_with_two_fields_at_its_end() {
        let plain = serde_json::to_string(&event()).unwrap();
        let line = with_home(plain.clone(), ID, "a \"b\"").unwrap();
        assert!(line.starts_with(plain.strip_suffix('}').unwrap()), "{line}");
        let read: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(read[HOME_ID], ID);
        assert_eq!(read[HOME_MACHINE], "a \"b\"");
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), event());
    }

    /// A process that didn't ask for it writes the line as it always was.
    #[test]
    fn a_process_that_never_asked_names_no_home() {
        let plain = serde_json::to_string(&event()).unwrap();
        assert_eq!(event_line(&event()).unwrap(), plain);
    }

    #[test]
    fn a_note_about_a_request_is_no_step() {
        assert!(is_step("evidence_submitted", Some("work")));
        assert!(!is_step("evidence_submitted", Some("request_store.wake")));
        assert!(is_step("session_absorbed", None));
        assert!(is_step("anchor_started", None));
        for other in [
            "context_added",
            "execution_anchor_adopted",
            "wait_started",
            "session_superseded",
        ] {
            assert!(!is_step(other, None), "{other}");
        }
    }

    /// Every event type, put on one side by hand and compared with what
    /// [`is_step`] says of its name. The match has no catch-all arm, so a new
    /// type doesn't compile here until someone decides whether it is a step.
    #[test]
    fn every_event_type_is_decided_to_be_a_step_or_not() {
        macro_rules! decided {
            (steps: [$($step:ident),* $(,)?], others: [$($other:ident),* $(,)?]) => {{
                #[allow(dead_code)]
                fn names_every_type(payload: &EventPayload) {
                    match payload {
                        $(EventPayload::$step { .. } => {})*
                        $(EventPayload::$other { .. } => {})*
                    }
                }
                [
                    $((stringify!($step), true),)*
                    $((stringify!($other), false),)*
                ]
            }};
        }
        let decided = decided!(
            steps: [
                WorkflowInitialized,
                Transitioned,
                // Unless it's a note about a request, as the test above says.
                EvidenceSubmitted,
                DirectedTransition,
                Rewound,
                DefaultActionExecuted,
                GateEvaluated,
                SessionImported,
                AnchorStarted,
                SessionAbsorbed,
                InstructionsDelivered,
            ],
            others: [
                IntegrationInvoked,
                ContextAdded,
                ContextRemoved,
                ContextCleared,
                ContextRead,
                WorkflowCancelled,
                DecisionRecorded,
                GateOverrideRecorded,
                SchedulerRan,
                BatchFinalized,
                ChildCompleted,
                IntentUpdated,
                ExecutionAnchorAdopted,
                EnvironmentAdopted,
                ExecutionAnchorRebound,
                ExecutionDirChanged,
                EnvironmentRefreshed,
                SessionSuperseded,
                VariableCaptured,
                VariablesRebound,
                RequestStoreResult,
                RequestCreated,
                RequestLegBound,
                RequestLegProgress,
                RequestLegResult,
                RequestLegAbandoned,
                RequestClosed,
                DeciderConsulted,
                DeciderChecked,
                DeciderFallback,
                DeciderCheckAnswered,
                RuleDelivered,
                FindingDisputed,
                ReviewRoundStarted,
                ReviewVerdictRecorded,
                ReviewDecisionRecorded,
                DocCheckRecorded,
                DocRuleChecksRecorded,
                DocSectionRecorded,
                DocFixRecorded,
                CodeReviewRoundRecorded,
                OriginUnrecorded,
                DispatcherCorrected,
                AnchorActivity,
                PoolAcquired,
                PoolQueued,
                PoolReleased,
                BackgroundStarted,
                BackgroundFinished,
                ExecutionAnchorReboundWhole,
                HeldByRebound,
                PublishLocationDropped,
                EnvironmentRerecorded,
                CommandEnvOverride,
                StoreExceptionRecorded,
                WaitRecorded,
                WaitEnded,
                ChildRegistered,
                ChildListBegun,
                NameForwarded,
                SealRevoked,
                // A repair of this copy of the log, on whatever machine the
                // next write happens to run. The run didn't move there.
                LogTailCut,
                // Says only that the mark above was shown. The tick that
                // writes it records its own steps.
                LogTailSeen,
                Unknown,
            ]
        );
        for (variant, step) in decided {
            let name = type_name_of(variant);
            assert_eq!(is_step(&name, None), step, "{name}");
        }
    }

    /// The type name of an event, from its variant's name: the same words in
    /// lower case with `_` between them, but for the ones listed. List a new
    /// type whose name differs: under a wrong name a type that isn't a step
    /// passes the test above unchecked.
    fn type_name_of(variant: &str) -> String {
        match variant {
            "ExecutionAnchorReboundWhole" => return "execution_anchor_rebound".to_string(),
            "RequestStoreResult" => return "request_store.result".to_string(),
            _ => {}
        }
        let mut name = String::new();
        for c in variant.chars() {
            if c.is_ascii_uppercase() && !name.is_empty() {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        }
        match name.strip_prefix("request_") {
            Some(rest) => format!("request.{rest}"),
            None => name,
        }
    }
}
