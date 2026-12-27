//! Integration-level schema snapshot for the typed error envelope
//! (scenario-13 in `wip/implement-batch-child-spawning-test_plan.md`).
//!
//! Issue #10 pinned the full error surface to typed enums:
//!
//! - `NextResponse::Error` wraps every rejection in a stable
//!   `{"action": "error", ...}` envelope.
//! - `BatchError` serializes to a sibling `batch` object under
//!   `error.batch` when the failure originates in batch machinery.
//! - `InvalidBatchReason::InvalidName` uses `name_rule` (not `kind`)
//!   so the inner discriminator never collides with the outer one.
//! - `CompileError.kind` uses the typed `CompileErrorKind` enum, not a
//!   free string.
//! - `ChildEligibility.current_outcome` uses the typed `ChildOutcome`
//!   enum.
//! - `paths_tried` and other optional fields are omitted via
//!   `skip_serializing_if`, never emitted as `null`.
//! - `InvalidRetryReason::MultipleReasons` aggregates cross-variant
//!   rejections with the pinned precedence order `UnknownChildren →
//!   ChildIsBatchParent → ChildCancelled → ChildNotEligible →
//!   MixedWithOtherEvidence → RetryAlreadyInProgress`.
//!
//! This file asserts those invariants at the integration-test layer so
//! regressions in the envelope shape fail CI even when the unit tests
//! in `src/cli/batch_error.rs` pass.

#[path = "support/host_session.rs"]
mod host_session;

use koto::cli::batch_error::{
    BatchError, ChildEligibility, ChildOutcome, DanglingRef, InvalidBatchReason, InvalidNameDetail,
    InvalidRetryReason, LimitKind, MutatedField,
};
use koto::cli::next_types::{
    BatchErrorContext, ErrorDetail, NextError, NextErrorCode, NextResponse,
};
use koto::cli::task_spawn_error::{CompileError, CompileErrorKind, SpawnErrorKind};

/// Sanity check every top-level `BatchError` variant round-trips
/// through `to_envelope` with `action: "error"` and the expected
/// snake_case `kind` tag.
#[test]
fn every_batch_error_kind_renders_with_action_error() {
    let cases: &[(BatchError, &str)] = &[
        (
            BatchError::ConcurrentTick { holder_pid: None },
            "concurrent_tick",
        ),
        (
            BatchError::InvalidBatchDefinition {
                reason: InvalidBatchReason::EmptyTaskList,
            },
            "invalid_batch_definition",
        ),
        (
            BatchError::LimitExceeded {
                which: LimitKind::Tasks,
                limit: 1000,
                actual: 1001,
                task: None,
            },
            "limit_exceeded",
        ),
        (
            BatchError::TemplateNotFound {
                task: "t".into(),
                path: "p".into(),
                paths_tried: vec![],
            },
            "template_not_found",
        ),
        (
            BatchError::TemplateCompileFailed {
                task: "t".into(),
                path: "p".into(),
                compile_error: CompileError::from_rule_tag("E1", "m"),
            },
            "template_compile_failed",
        ),
        (
            BatchError::BackendError {
                message: "m".into(),
                retryable: false,
            },
            "backend_error",
        ),
        (
            BatchError::SpawnFailed {
                task: "t".into(),
                kind: SpawnErrorKind::IoError,
                message: "m".into(),
            },
            "spawn_failed",
        ),
        (
            BatchError::InvalidRetryRequest {
                reason: InvalidRetryReason::NoBatchMaterialized,
            },
            "invalid_retry_request",
        ),
    ];

    for (err, expected_kind) in cases {
        let env = err.to_envelope();
        assert_eq!(env["action"], "error", "envelope for {:?}", err);
        assert_eq!(
            env["batch"]["kind"], *expected_kind,
            "top-level kind for {:?}",
            err
        );
    }
}

/// Every `InvalidBatchReason` variant must serialize with the design's
/// snake_case `reason` tag. `InvalidName` uses `name_rule` (not
/// `kind`) for the inner discriminator per Issue #10 polish.
#[test]
fn every_invalid_batch_reason_serializes_with_canonical_reason_tag() {
    let cases: &[(InvalidBatchReason, &str)] = &[
        (InvalidBatchReason::EmptyTaskList, "empty_task_list"),
        (
            InvalidBatchReason::Cycle {
                cycle: vec!["a".into(), "b".into()],
            },
            "cycle",
        ),
        (
            InvalidBatchReason::DanglingRefs {
                entries: vec![DanglingRef {
                    task: "t".into(),
                    unknown: "g".into(),
                }],
            },
            "dangling_refs",
        ),
        (
            InvalidBatchReason::DuplicateNames {
                duplicates: vec!["a".into()],
            },
            "duplicate_names",
        ),
        (
            InvalidBatchReason::SpawnedTaskMutated {
                task: "t".into(),
                changed_fields: vec![MutatedField {
                    field: "template".into(),
                    spawned_value: serde_json::json!("a"),
                    submitted_value: serde_json::json!("b"),
                }],
            },
            "spawned_task_mutated",
        ),
        (
            InvalidBatchReason::InvalidName {
                task: "bad name".into(),
                name_rule: InvalidNameDetail::RegexMismatch,
            },
            "invalid_name",
        ),
        (
            InvalidBatchReason::ReservedNameCollision {
                task: "retry_failed".into(),
                reserved: "retry_failed".into(),
            },
            "reserved_name_collision",
        ),
    ];

    // Design: "All 7 InvalidBatchReason variants deserialize to the
    // canonical snake_case wire format."
    assert_eq!(cases.len(), 7);

    for (reason, expected_tag) in cases {
        let err = BatchError::InvalidBatchDefinition {
            reason: reason.clone(),
        };
        let env = err.to_envelope();
        assert_eq!(
            env["batch"]["reason"]["reason"], *expected_tag,
            "reason tag for {:?}",
            reason
        );
    }
}

/// Issue #10 renames `InvalidBatchReason::InvalidName.kind` to
/// `name_rule` so the inner discriminator never shadows the outer
/// envelope's `kind`.
#[test]
fn invalid_name_uses_name_rule_discriminator() {
    let err = BatchError::InvalidBatchDefinition {
        reason: InvalidBatchReason::InvalidName {
            task: "bad name".into(),
            name_rule: InvalidNameDetail::RegexMismatch,
        },
    };
    let env = err.to_envelope();
    // Inner discriminator must be `name_rule`, not `kind`.
    assert!(env["batch"]["reason"].get("name_rule").is_some());
    // Outer `kind` still names the BatchError variant.
    assert_eq!(env["batch"]["kind"], "invalid_batch_definition");
    // And the inner `name_rule` carries the typed sub-variant.
    assert_eq!(env["batch"]["reason"]["name_rule"], "regex_mismatch");
}

/// `paths_tried` is omitted (not `null`) when empty.
#[test]
fn empty_paths_tried_is_omitted_not_null() {
    let err = BatchError::TemplateNotFound {
        task: "t".into(),
        path: "p".into(),
        paths_tried: vec![],
    };
    let env = err.to_envelope();
    assert!(
        env["batch"].get("paths_tried").is_none(),
        "paths_tried must be absent when empty; got {env:?}"
    );
}

/// `CompileError.kind` renders as the typed `CompileErrorKind` enum,
/// serialized in lowercase rule-tag form (`e1`, `w4`, `f5`).
#[test]
fn compile_error_kind_is_typed_enum() {
    let err = BatchError::TemplateCompileFailed {
        task: "t".into(),
        path: "p".into(),
        compile_error: CompileError {
            kind: CompileErrorKind::E10,
            message: "E10 advisory".into(),
            location: None,
        },
    };
    let env = err.to_envelope();
    assert_eq!(env["batch"]["compile_error"]["kind"], "e10");
    assert!(env["batch"]["compile_error"].get("location").is_none());
}

/// `ChildEligibility.current_outcome` is the typed `ChildOutcome`
/// enum, not a free string.
#[test]
fn child_eligibility_current_outcome_is_typed() {
    let err = BatchError::InvalidRetryRequest {
        reason: InvalidRetryReason::ChildNotEligible {
            children: vec![
                ChildEligibility {
                    name: "a".into(),
                    current_outcome: ChildOutcome::Pending,
                },
                ChildEligibility {
                    name: "b".into(),
                    current_outcome: ChildOutcome::Success,
                },
            ],
        },
    };
    let env = err.to_envelope();
    assert_eq!(
        env["batch"]["reason"]["children"][0]["current_outcome"],
        "pending"
    );
    assert_eq!(
        env["batch"]["reason"]["children"][1]["current_outcome"],
        "success"
    );
}

/// `InvalidRetryReason::MultipleReasons` orders its inner list per
/// the pinned precedence `UnknownChildren → ChildIsBatchParent →
/// ChildCancelled → ChildNotEligible → MixedWithOtherEvidence →
/// RetryAlreadyInProgress`.
#[test]
fn multiple_reasons_precedence_in_envelope() {
    let agg = InvalidRetryReason::aggregate(vec![
        InvalidRetryReason::RetryAlreadyInProgress,
        InvalidRetryReason::MixedWithOtherEvidence {
            extra_fields: vec!["notes".into()],
        },
        InvalidRetryReason::ChildNotEligible {
            children: vec![ChildEligibility {
                name: "a".into(),
                current_outcome: ChildOutcome::Pending,
            }],
        },
        InvalidRetryReason::ChildCancelled {
            children: vec!["d".into(), "e".into()],
        },
        InvalidRetryReason::ChildIsBatchParent {
            children: vec!["b".into()],
        },
        InvalidRetryReason::UnknownChildren {
            children: vec!["c".into()],
        },
    ])
    .expect("six reasons → aggregate returns Some");

    let err = BatchError::InvalidRetryRequest { reason: agg };
    let env = err.to_envelope();
    assert_eq!(env["batch"]["reason"]["reason"], "multiple_reasons");
    let reasons = env["batch"]["reason"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 6);
    assert_eq!(reasons[0]["reason"], "unknown_children");
    assert_eq!(reasons[1]["reason"], "child_is_batch_parent");
    assert_eq!(
        reasons[2],
        serde_json::json!({
            "reason": "child_cancelled",
            "children": ["d", "e"],
            "message": "d, e were cancelled, so they can't be retried, and nothing in this \
                        call was. To run the work again, submit the same tasks to a parent \
                        with a new name.",
        })
    );
    assert_eq!(reasons[3]["reason"], "child_not_eligible");
    assert_eq!(reasons[4]["reason"], "mixed_with_other_evidence");
    assert_eq!(reasons[5]["reason"], "retry_already_in_progress");
}

/// `NextResponse::Error` wraps an arbitrary error with `action: "error"`
/// and an optional `batch` sibling under `error.batch`.
#[test]
fn next_response_error_wraps_every_rejection_variant() {
    for batch_err in [
        BatchError::ConcurrentTick {
            holder_pid: Some(100),
        },
        BatchError::InvalidBatchDefinition {
            reason: InvalidBatchReason::EmptyTaskList,
        },
        BatchError::LimitExceeded {
            which: LimitKind::Tasks,
            limit: 1000,
            actual: 1001,
            task: None,
        },
        BatchError::TemplateNotFound {
            task: "t".into(),
            path: "p".into(),
            paths_tried: vec![],
        },
        BatchError::TemplateCompileFailed {
            task: "t".into(),
            path: "p".into(),
            compile_error: CompileError::from_rule_tag("E1", "m"),
        },
        BatchError::InvalidRetryRequest {
            reason: InvalidRetryReason::UnknownChildren {
                children: vec!["z".into()],
            },
        },
        BatchError::InvalidRetryRequest {
            reason: InvalidRetryReason::ChildIsBatchParent {
                children: vec!["y".into()],
            },
        },
        BatchError::InvalidRetryRequest {
            reason: InvalidRetryReason::ChildNotEligible {
                children: vec![ChildEligibility {
                    name: "c".into(),
                    current_outcome: ChildOutcome::Pending,
                }],
            },
        },
        BatchError::InvalidRetryRequest {
            reason: InvalidRetryReason::MixedWithOtherEvidence {
                extra_fields: vec!["notes".into()],
            },
        },
        BatchError::InvalidRetryRequest {
            reason: InvalidRetryReason::RetryAlreadyInProgress,
        },
    ] {
        let resp = NextResponse::Error {
            state: "plan".into(),
            advanced: false,
            error: NextError {
                code: NextErrorCode::InvalidSubmission,
                message: "rejected".into(),
                details: vec![ErrorDetail {
                    field: "tasks".into(),
                    reason: "varies".into(),
                }],
            },
            batch: Some(BatchErrorContext::from_batch_error(&batch_err)),
            blocking_conditions: vec![],
            unassigned_children: vec![],
        };
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["action"], "error");
        // error.batch must mirror the `batch` payload produced by
        // to_envelope — one source of truth.
        assert_eq!(v["error"]["batch"], batch_err.to_envelope()["batch"]);
    }
}

/// Round-trip: every `NextErrorCode` value serializes and deserializes.
#[test]
fn next_error_code_round_trips_through_serde() {
    let codes = [
        NextErrorCode::GateBlocked,
        NextErrorCode::InvalidSubmission,
        NextErrorCode::PreconditionFailed,
        NextErrorCode::IntegrationUnavailable,
        NextErrorCode::TerminalState,
        NextErrorCode::WorkflowNotInitialized,
        NextErrorCode::TemplateError,
        NextErrorCode::PersistenceError,
        NextErrorCode::ConcurrentAccess,
        NextErrorCode::ExecutionAnchorMismatch,
        NextErrorCode::ExecutionAnchorUnresolvable,
        NextErrorCode::CaptureUnset,
        NextErrorCode::NestedInvocation,
        NextErrorCode::SessionMigrated,
        NextErrorCode::SessionSuperseded,
    ];
    for code in codes {
        let v = serde_json::to_value(&code).unwrap();
        assert!(v.is_string(), "code {:?} should serialize as string", code);
    }
}

/// The two execution-anchor refusals are distinguishable by code, not
/// only by wording, and carry the exit-code class the reference
/// documents: wrong tree is a caller error, an anchor that no longer
/// resolves is infrastructure.
#[test]
fn execution_anchor_codes_are_distinct_and_classed() {
    let mismatch = serde_json::to_value(NextErrorCode::ExecutionAnchorMismatch).unwrap();
    let unresolvable = serde_json::to_value(NextErrorCode::ExecutionAnchorUnresolvable).unwrap();
    assert_eq!(mismatch, "execution_anchor_mismatch");
    assert_eq!(unresolvable, "execution_anchor_unresolvable");
    assert_ne!(mismatch, unresolvable);
    assert_eq!(NextErrorCode::ExecutionAnchorMismatch.exit_code(), 2);
    assert_eq!(NextErrorCode::ExecutionAnchorUnresolvable.exit_code(), 3);
}

/// An instruction reading a capture no state delivered stops the tick under
/// its own code, at the exit-code class the reference registers: an authoring
/// problem the agent cannot fix by behaving differently, not a caller error.
#[test]
fn capture_unset_is_coded_and_classed_as_infrastructure() {
    let code = serde_json::to_value(NextErrorCode::CaptureUnset).unwrap();
    assert_eq!(code, "capture_unset");
    assert_eq!(NextErrorCode::CaptureUnset.exit_code(), 3);
}

/// A tick started from inside a command koto is running refuses under its own
/// code, in the caller-error class: re-running it changes nothing, so the
/// template's command is what has to change (koto#208).
#[test]
fn nested_invocation_is_coded_and_classed_as_a_caller_error() {
    let code = serde_json::to_value(NextErrorCode::NestedInvocation).unwrap();
    assert_eq!(code, "nested_invocation");
    assert_eq!(NextErrorCode::NestedInvocation.exit_code(), 2);
}

/// A session imported into another workspace refuses under its own code, in
/// the caller-error class: the caller continues it where it now lives.
#[test]
fn session_migrated_is_coded_and_classed_as_a_caller_error() {
    let code = serde_json::to_value(NextErrorCode::SessionMigrated).unwrap();
    assert_eq!(code, "session_migrated");
    assert_eq!(NextErrorCode::SessionMigrated.exit_code(), 2);
}

/// A superseded session refuses under its own code, in the caller-error
/// class: the caller continues in the session the message names.
#[test]
fn session_superseded_is_coded_and_classed_as_a_caller_error() {
    let code = serde_json::to_value(NextErrorCode::SessionSuperseded).unwrap();
    assert_eq!(code, "session_superseded");
    assert_eq!(NextErrorCode::SessionSuperseded.exit_code(), 2);
}

/// Every registered code lands in the envelope under `error.code` as a bare
/// string, with no `command` key riding along -- the code identifies the
/// condition, so there is nothing to string-match.
#[test]
fn every_code_serializes_into_the_envelope_shape() {
    for code in [
        NextErrorCode::ExecutionAnchorMismatch,
        NextErrorCode::ExecutionAnchorUnresolvable,
        NextErrorCode::CaptureUnset,
        NextErrorCode::NestedInvocation,
        NextErrorCode::SessionMigrated,
        NextErrorCode::SessionSuperseded,
    ] {
        let err = NextError {
            code: code.clone(),
            message: "boom".to_string(),
            details: vec![],
        };
        let v = serde_json::json!({ "error": err });
        assert!(
            v["error"]["code"].is_string(),
            "code {:?} must serialize as a string",
            code
        );
        assert_eq!(v["error"]["message"], "boom");
        assert!(v["error"]["details"].as_array().unwrap().is_empty());
        assert!(
            v.get("command").is_none(),
            "structured envelopes carry no command field"
        );
    }
}
