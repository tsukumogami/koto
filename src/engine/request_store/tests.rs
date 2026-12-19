//! Tests for the request store.
//!
//! In-module rather than under `tests/` on purpose: the layout helpers
//! and the lock-held body are private — the module's whole safety
//! argument rests on no caller outside it holding the log path — so
//! the tests that drive them have to live inside the module too.

use super::*;
use crate::engine::types::TerminalOutcome;
use std::sync::{Arc, Barrier};

// ===== Fixtures =====

fn ts(n: u32) -> String {
    format!("2026-01-01T00:00:{:02}.000Z", n)
}

fn declaration(role: &str) -> LegDeclaration {
    LegDeclaration {
        role: role.to_string(),
        template: "review".into(),
        inputs: serde_json::json!({"brief": role}),
    }
}

fn two_leg_spec() -> NewRequest {
    NewRequest {
        requested_by: "coord-a".to_string(),
        coordinator_of_record: "coord-a".to_string(),
        legs: vec![
            LegSpec {
                name: "reviewer-b".to_string(),
                declaration: declaration("security"),
            },
            LegSpec {
                name: "reviewer-a".to_string(),
                declaration: declaration("perf"),
            },
        ],
        inputs: Some(serde_json::json!({"pr": 42})),
        created_at: ts(0),
    }
}

/// Create a two-leg request in a fresh workspace.
fn seed(root: &Path) -> ValidatedRequestId {
    create_request(root, &two_leg_spec(), &RequestBounds::default()).expect("create must succeed")
}

fn result(summary: &str) -> WorkflowResult {
    WorkflowResult {
        status: TerminalOutcome::Success,
        summary: summary.to_string(),
        payload: None,
    }
}

fn resolve(root: &Path, id: &ValidatedRequestId, leg: &str, summary: &str) -> AppendResult {
    record_result(
        root,
        id,
        &LegResult {
            leg_name: leg.to_string(),
            result: result(summary),
            source: LegResultSource::Explicit,
            issued_by: Some("coord-a".to_string()),
            timestamp: ts(3),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("resolve must succeed")
}

fn progress_content(note: &str) -> BTreeMap<String, serde_json::Value> {
    let mut content = BTreeMap::new();
    content.insert("note".to_string(), serde_json::json!(note));
    content
}

// ===== Issue 3: layout, header, and the view =====

#[test]
fn create_lays_out_the_request_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let request_dir = root.join("requests").join(id.as_str());
    assert!(request_dir.is_dir(), "the request directory must exist");
    assert!(
        request_dir.join("request.jsonl").is_file(),
        "the log must exist"
    );
}

#[test]
#[cfg(unix)]
fn directories_are_0700_and_the_log_is_0600() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let mode = |p: PathBuf| {
        std::fs::metadata(&p)
            .unwrap_or_else(|e| panic!("stat {}: {e}", p.display()))
            .permissions()
            .mode()
            & 0o777
    };

    assert_eq!(mode(requests_root(root)), 0o700, "requests/ must be 0700");
    assert_eq!(
        mode(request_dir(root, &id)),
        0o700,
        "the request directory must be 0700"
    );
    assert_eq!(mode(log_path(root, &id)), 0o600, "the log must be 0600");

    // The lock is created on the first append, with the same restraint.
    resolve(root, &id, "reviewer-a", "done");
    assert_eq!(mode(lock_path(root, &id)), 0o600, "the lock must be 0600");
}

#[test]
fn creation_is_one_write_carrying_both_the_header_and_the_event() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let content = std::fs::read_to_string(log_path(root, &id)).expect("read log");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "a fresh request is exactly a header line and a creation event"
    );

    let header: RequestHeader = serde_json::from_str(lines[0]).expect("header must parse");
    assert_eq!(header.schema_version, REQUEST_SCHEMA_VERSION);
    assert_eq!(header.request_id, id.as_str());
    assert_eq!(header.requested_by, "coord-a");
    assert_eq!(header.coordinator_of_record, "coord-a");
    assert_eq!(header.created_at, ts(0));

    let event: Event = serde_json::from_str(lines[1]).expect("event must parse");
    assert_eq!(event.seq, 1);
    assert_eq!(event.event_type, "request.created");

    // A crash cannot leave a header with an empty log: there is no
    // intermediate state in which the file exists without its
    // creation event.
    assert!(content.ends_with('\n'), "the log must end in a newline");
}

#[test]
fn a_colliding_request_id_is_refused_by_the_rename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = ValidatedRequestId::new("req-fixed-id").expect("valid id");

    create_request_with_id(root, &id, &two_leg_spec(), &RequestBounds::default())
        .expect("first create must succeed");
    let err = create_request_with_id(root, &id, &two_leg_spec(), &RequestBounds::default())
        .expect_err("second create must be refused");

    assert!(
        matches!(err, RequestStoreError::RequestIdCollision { .. }),
        "want RequestIdCollision, got {err:?}"
    );
    // The refused create left the original record intact.
    let view = read_view(root, &id).expect("the original must still read");
    assert_eq!(view.revision, 1);
}

#[test]
fn generated_identifiers_are_lowercase_and_pass_their_own_constructor() {
    for _ in 0..16 {
        let id = ValidatedRequestId::generate();
        assert!(
            !id.as_str().chars().any(|c| c.is_ascii_uppercase()),
            "generated ids must be single-case: {id}"
        );
        ValidatedRequestId::new(id.as_str()).expect("a generated id must re-validate");
    }
}

#[test]
fn an_uppercase_identifier_is_refused() {
    let err = ValidatedRequestId::new("req-ABC").expect_err("uppercase must be refused");
    assert!(
        matches!(err, RequestStoreError::InvalidRequestId { .. }),
        "want InvalidRequestId, got {err:?}"
    );
}

#[test]
fn reading_an_absent_request_is_distinguishably_not_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = ValidatedRequestId::new("req-absent").expect("valid id");
    let err = read_view(dir.path(), &id).expect_err("must not be found");
    assert!(
        matches!(err, RequestStoreError::NotFound { .. }),
        "want NotFound, got {err:?}"
    );
}

#[test]
fn an_open_request_projects_every_leg_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.request_state, RequestState::Open);
    assert_eq!(view.close_disposition, None);
    assert_eq!(view.revision, 1, "revision is the last event's seq");
    assert_eq!(
        view.leg_counts(),
        LegCounts {
            total: 2,
            open: 2,
            resolved: 0,
            abandoned: 0
        }
    );
    for leg in view.legs.values() {
        assert_eq!(leg.disposition, LegDisposition::Open);
        assert!(leg.result.is_none());
        assert!(leg.bound_child.is_none());
        assert!(leg.progress.is_empty());
    }
}

#[test]
fn legs_project_in_name_order_whatever_order_they_were_declared_in() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // `two_leg_spec` declares reviewer-b first.
    let id = seed(root);

    let view = read_view(root, &id).expect("read");
    let names: Vec<&str> = view.legs.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        vec!["reviewer-a", "reviewer-b"],
        "the view's map is canonically ordered, which is what makes two reads byte-equal"
    );
}

#[test]
fn a_partially_resolved_request_projects_one_result_and_one_open_leg() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let appended = resolve(root, &id, "reviewer-a", "looks fine");
    assert!(appended.written);
    assert_eq!(appended.revision, 2);

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.revision, 2, "the revision advanced with the append");
    let resolved = view.leg("reviewer-a").expect("leg");
    assert_eq!(resolved.disposition, LegDisposition::Resolved);
    assert_eq!(
        resolved.result.as_ref().map(|r| r.summary.as_str()),
        Some("looks fine")
    );
    assert_eq!(resolved.result_source, Some(LegResultSource::Explicit));
    assert_eq!(
        view.leg("reviewer-b").expect("leg").disposition,
        LegDisposition::Open
    );
    assert_eq!(
        view.leg_counts(),
        LegCounts {
            total: 2,
            open: 1,
            resolved: 1,
            abandoned: 0
        }
    );
}

#[test]
fn an_abandoned_leg_projects_abandoned_with_its_rationale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "reviewer-b".to_string(),
            rationale: "shipping without the perf pass".to_string(),
            issued_by: Some("coord-a".to_string()),
            timestamp: ts(4),
        },
    )
    .expect("abandon");

    let view = read_view(root, &id).expect("read");
    let leg = view.leg("reviewer-b").expect("leg");
    assert_eq!(leg.disposition, LegDisposition::Abandoned);
    assert_eq!(
        leg.abandoned_rationale.as_deref(),
        Some("shipping without the perf pass")
    );
}

#[test]
fn a_closed_request_projects_closed_with_a_disposition() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    resolve(root, &id, "reviewer-b", "b");

    close_request(
        root,
        &id,
        &CloseRequest {
            disposition: None,
            issued_by: Some("coord-a".to_string()),
            timestamp: ts(5),
        },
    )
    .expect("close");

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.request_state, RequestState::Closed);
    assert_eq!(
        view.close_disposition,
        Some(CloseDisposition::AllResolved),
        "every leg answered, so the derived disposition says so"
    );
}

#[test]
fn closing_with_an_abandoned_leg_derives_the_partial_disposition() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "reviewer-b".to_string(),
            rationale: "out of time".to_string(),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("abandon");

    close_request(
        root,
        &id,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(5),
        },
    )
    .expect("close");

    let view = read_view(root, &id).expect("read");
    assert_eq!(
        view.close_disposition,
        Some(CloseDisposition::ClosedWithAbandonedLegs)
    );
}

#[test]
fn the_view_exposes_the_shared_inputs_recorded_at_creation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let view = read_view(root, &id).expect("read");
    assert_eq!(
        view.inputs,
        Some(serde_json::json!({"pr": 42})),
        "shared context must be readable, or accepting it would make it write-only"
    );
    // Per-leg inputs stay on the declaration.
    assert_eq!(
        view.leg("reviewer-a").expect("leg").declaration.inputs,
        serde_json::json!({"brief": "perf"})
    );
}

#[test]
fn progress_entries_read_back_in_the_order_they_were_appended() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    for i in 0..10 {
        append_progress(
            root,
            &id,
            &LegProgress {
                leg_name: "reviewer-a".to_string(),
                content: progress_content(&format!("step {i}")),
                issued_by: Some("delegate".to_string()),
                timestamp: ts(i as u32 + 1),
            },
            &RequestBounds::default(),
        )
        .expect("progress");
    }

    let view = read_view(root, &id).expect("read");
    let leg = view.leg("reviewer-a").expect("leg");
    assert_eq!(leg.progress.len(), 10);
    let notes: Vec<&serde_json::Value> = leg
        .progress
        .iter()
        .map(|p| p.content.get("note").expect("note"))
        .collect();
    for (i, note) in notes.iter().enumerate() {
        assert_eq!(**note, serde_json::json!(format!("step {i}")));
    }
    // The sequence numbers are strictly increasing, which is the
    // ordering key rather than the timestamp.
    let seqs: Vec<u64> = leg.progress.iter().map(|p| p.seq).collect();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    assert_eq!(seqs, sorted);
    assert_eq!(view.revision, 11);
}

#[test]
fn two_reads_of_an_unchanged_request_are_byte_equal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-b".to_string(),
            content: progress_content("halfway"),
            issued_by: None,
            timestamp: ts(6),
        },
        &RequestBounds::default(),
    )
    .expect("progress");

    let first = serde_json::to_string(&read_view(root, &id).expect("read")).expect("serialize");
    let second = serde_json::to_string(&read_view(root, &id).expect("read")).expect("serialize");
    assert_eq!(first, second);
}

// ===== Identifier and leg-name validation =====

#[test]
fn traversal_shapes_are_rejected_before_the_filesystem_is_touched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    for candidate in [
        "..",
        ".",
        "../../etc/passwd",
        "a/b",
        "/absolute",
        "a\\b",
        "a\0b",
        "req.id",
        "",
    ] {
        let id_err = ValidatedRequestId::new(candidate)
            .err()
            .unwrap_or_else(|| panic!("{candidate:?} must be refused as a request id"));
        assert!(
            matches!(id_err, RequestStoreError::InvalidRequestId { .. }),
            "want InvalidRequestId for {candidate:?}, got {id_err:?}"
        );

        // `.` and `..` are legal *session* id characters but not legal
        // member names, so the leg grammar refuses the same shapes.
        let leg_err = validate_leg_name(candidate)
            .err()
            .unwrap_or_else(|| panic!("{candidate:?} must be refused as a leg name"));
        assert!(
            matches!(leg_err, RequestStoreError::InvalidLegName { .. }),
            "want InvalidLegName for {candidate:?}, got {leg_err:?}"
        );
    }

    // Nothing was created: rejection happens before any path is joined.
    assert!(
        !requests_root(root).exists(),
        "a rejected identifier must not create the requests directory"
    );
}

#[test]
fn a_leading_hyphen_is_refused_because_it_reads_as_a_flag() {
    let err = validate_leg_name("--rationale").expect_err("must be refused");
    assert!(
        matches!(err, RequestStoreError::InvalidLegName { .. }),
        "want InvalidLegName, got {err:?}"
    );
}

#[test]
fn creating_with_a_traversal_leg_name_writes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let spec = NewRequest {
        legs: vec![LegSpec {
            name: "../escape".to_string(),
            declaration: declaration("x"),
        }],
        ..two_leg_spec()
    };

    let err = create_request(root, &spec, &RequestBounds::default()).expect_err("must be refused");
    assert!(
        matches!(err, RequestStoreError::InvalidLegName { .. }),
        "want InvalidLegName, got {err:?}"
    );
    assert!(
        !requests_root(root).exists(),
        "a rejected creation must leave no directory behind"
    );
}

// ===== Issue 4: preconditions =====

#[test]
fn a_second_result_on_a_resolved_leg_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "first answer");

    let err = record_result(
        root,
        &id,
        &LegResult {
            leg_name: "reviewer-a".to_string(),
            result: result("second answer"),
            source: LegResultSource::Explicit,
            issued_by: None,
            timestamp: ts(7),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .expect_err("a second result must be rejected");

    assert!(
        matches!(err, RequestStoreError::LegAlreadyResolved { .. }),
        "want LegAlreadyResolved, got {err:?}"
    );
    let view = read_view(root, &id).expect("read");
    assert_eq!(
        view.leg("reviewer-a")
            .expect("leg")
            .result
            .as_ref()
            .map(|r| r.summary.as_str()),
        Some("first answer"),
        "the first answer stands"
    );
}

#[test]
fn a_result_on_an_abandoned_leg_is_rejected_distinctly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "reviewer-a".to_string(),
            rationale: "no longer needed".to_string(),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("abandon");

    let err = record_result(
        root,
        &id,
        &LegResult {
            leg_name: "reviewer-a".to_string(),
            result: result("too late"),
            source: LegResultSource::Promoted,
            issued_by: None,
            timestamp: ts(7),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .expect_err("a result on an abandoned leg must be rejected");

    assert!(
        matches!(err, RequestStoreError::LegAbandoned { .. }),
        "want LegAbandoned — distinct from LegAlreadyResolved so the caller can tell \
         'someone beat you to it' from 'nobody is waiting' — got {err:?}"
    );
}

#[test]
fn rebinding_to_the_same_child_is_a_no_op_success() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let bind = BindLeg {
        leg_name: "reviewer-a".to_string(),
        child_session_id: "child-1".to_string(),
        dispatch_epoch: Some(3),
        issued_by: None,
        timestamp: ts(2),
        observed: LegStamp::observed(None, None),
    };

    let first = bind_leg(root, &id, &bind).expect("first bind");
    assert!(first.written);
    let second = bind_leg(root, &id, &bind).expect("rebinding the same pair must succeed");
    assert!(
        !second.written,
        "the state the caller asked for already held, so nothing is appended"
    );
    assert_eq!(second.revision, first.revision);

    let view = read_view(root, &id).expect("read");
    let leg = view.leg("reviewer-a").expect("leg");
    assert_eq!(leg.bound_child.as_deref(), Some("child-1"));
    assert_eq!(leg.bound_epoch, Some(3));
}

#[test]
fn rebinding_to_a_different_child_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-1".to_string(),
            dispatch_epoch: Some(1),
            issued_by: None,
            timestamp: ts(2),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("first bind");

    let err = bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-2".to_string(),
            dispatch_epoch: Some(1),
            issued_by: None,
            timestamp: ts(3),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect_err("a conflicting rebind must be rejected");

    assert!(
        matches!(err, RequestStoreError::LegBoundToDifferentChild { .. }),
        "want LegBoundToDifferentChild, got {err:?}"
    );
}

#[test]
fn closing_an_already_closed_request_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    close_request(
        root,
        &id,
        &CloseRequest {
            disposition: Some(CloseDisposition::RequestAbandoned),
            issued_by: None,
            timestamp: ts(5),
        },
    )
    .expect("first close");

    let err = close_request(
        root,
        &id,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(6),
        },
    )
    .expect_err("a second close must be rejected");

    assert!(
        matches!(err, RequestStoreError::RequestClosed { .. }),
        "want RequestClosed, got {err:?}"
    );
}

#[test]
fn leg_mutations_on_a_closed_request_are_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    close_request(
        root,
        &id,
        &CloseRequest {
            disposition: Some(CloseDisposition::RequestAbandoned),
            issued_by: None,
            timestamp: ts(5),
        },
    )
    .expect("close");

    let err = append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-a".to_string(),
            content: progress_content("still going"),
            issued_by: None,
            timestamp: ts(6),
        },
        &RequestBounds::default(),
    )
    .expect_err("a closed request accepts no leg activity");
    assert!(
        matches!(err, RequestStoreError::RequestClosed { .. }),
        "want RequestClosed, got {err:?}"
    );
}

#[test]
fn a_mutation_naming_an_undeclared_leg_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let err = append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-z".to_string(),
            content: progress_content("hello"),
            issued_by: None,
            timestamp: ts(2),
        },
        &RequestBounds::default(),
    )
    .expect_err("must be rejected");
    assert!(
        matches!(err, RequestStoreError::LegNotFound { .. }),
        "want LegNotFound, got {err:?}"
    );
}

// ===== Issue 4: the five bounds =====

#[test]
fn duplicate_leg_names_are_rejected_at_create() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spec = NewRequest {
        legs: vec![
            LegSpec {
                name: "reviewer-a".to_string(),
                declaration: declaration("perf"),
            },
            LegSpec {
                name: "reviewer-a".to_string(),
                declaration: declaration("security"),
            },
        ],
        ..two_leg_spec()
    };

    let err = create_request(dir.path(), &spec, &RequestBounds::default())
        .expect_err("two legs sharing a name must be refused");
    assert!(
        matches!(err, RequestStoreError::DuplicateLegName { .. }),
        "want DuplicateLegName — without the check one declaration would silently vanish \
         into the view's map — got {err:?}"
    );
}

#[test]
fn the_leg_cap_is_enforced_at_create() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bounds = RequestBounds {
        legs_per_request: 4,
        ..RequestBounds::default()
    };
    let spec = NewRequest {
        legs: (0..5)
            .map(|i| LegSpec {
                name: format!("leg-{i}"),
                declaration: declaration("x"),
            })
            .collect(),
        ..two_leg_spec()
    };

    let err = create_request(dir.path(), &spec, &bounds).expect_err("must be refused");
    match err {
        RequestStoreError::BoundExceeded {
            dimension, limit, ..
        } => {
            assert_eq!(dimension, "legs_per_request");
            assert_eq!(limit, 4);
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }
}

#[test]
fn the_progress_append_bound_is_enforced_inside_the_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let bounds = RequestBounds {
        progress_appends_per_leg: 3,
        ..RequestBounds::default()
    };

    for i in 0..3 {
        append_progress(
            root,
            &id,
            &LegProgress {
                leg_name: "reviewer-a".to_string(),
                content: progress_content(&format!("step {i}")),
                issued_by: None,
                timestamp: ts(i + 1),
            },
            &bounds,
        )
        .expect("within the bound");
    }

    let err = append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-a".to_string(),
            content: progress_content("one too many"),
            issued_by: None,
            timestamp: ts(9),
        },
        &bounds,
    )
    .expect_err("the fourth append must be rejected");
    match err {
        RequestStoreError::BoundExceeded {
            dimension, limit, ..
        } => {
            assert_eq!(dimension, "progress_appends_per_leg");
            assert_eq!(limit, 3);
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }

    // Rejecting rather than truncating or rolling over: the three
    // recorded appends are untouched.
    let view = read_view(root, &id).expect("read");
    assert_eq!(view.leg("reviewer-a").expect("leg").progress.len(), 3);
}

#[test]
fn an_oversized_append_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let mut content = BTreeMap::new();
    content.insert(
        "blob".to_string(),
        serde_json::json!("x".repeat(MAX_APPEND_BYTES + 1)),
    );

    let err = append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-a".to_string(),
            content,
            issued_by: None,
            timestamp: ts(2),
        },
        &RequestBounds::default(),
    )
    .expect_err("must be refused");
    match err {
        RequestStoreError::BoundExceeded {
            dimension, limit, ..
        } => {
            assert_eq!(dimension, "append_bytes");
            assert_eq!(limit, MAX_APPEND_BYTES);
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }
}

#[test]
fn a_too_deep_json_payload_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Build a value one level past the depth cap.
    let mut deep = serde_json::json!("leaf");
    for _ in 0..MAX_JSON_DEPTH {
        deep = serde_json::Value::Array(vec![deep]);
    }
    let spec = NewRequest {
        legs: vec![LegSpec {
            name: "reviewer-a".to_string(),
            declaration: LegDeclaration {
                role: "perf".to_string(),
                template: "review".into(),
                inputs: deep,
            },
        }],
        ..two_leg_spec()
    };

    let err =
        create_request(dir.path(), &spec, &RequestBounds::default()).expect_err("must be refused");
    match err {
        RequestStoreError::BoundExceeded { dimension, .. } => {
            assert_eq!(dimension, "json_depth");
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }
}

#[test]
fn an_oversized_json_payload_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spec = NewRequest {
        inputs: Some(serde_json::json!({
            "blob": "x".repeat(MAX_JSON_PAYLOAD_BYTES + 1)
        })),
        ..two_leg_spec()
    };

    let err =
        create_request(dir.path(), &spec, &RequestBounds::default()).expect_err("must be refused");
    match err {
        RequestStoreError::BoundExceeded {
            dimension, limit, ..
        } => {
            assert_eq!(dimension, "request_inputs_bytes");
            assert_eq!(limit, MAX_JSON_PAYLOAD_BYTES);
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }
}

#[test]
fn an_oversized_rationale_is_rejected_and_control_characters_are_stripped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let err = abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "reviewer-a".to_string(),
            rationale: "x".repeat(MAX_RATIONALE_BYTES + 1),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect_err("must be refused");
    match err {
        RequestStoreError::BoundExceeded {
            dimension, limit, ..
        } => {
            assert_eq!(dimension, "rationale_bytes");
            assert_eq!(limit, MAX_RATIONALE_BYTES);
        }
        other => panic!("want BoundExceeded, got {other:?}"),
    }

    abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "reviewer-a".to_string(),
            // Control characters and newlines: this text is prepended
            // to a delegate's directive, so neither may survive.
            rationale: "line one\nline two\u{7}\ttail".to_string(),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("abandon");

    let view = read_view(root, &id).expect("read");
    assert_eq!(
        view.leg("reviewer-a")
            .expect("leg")
            .abandoned_rationale
            .as_deref(),
        Some("line one line two tail")
    );
}

#[test]
fn bounds_read_from_the_request_store_config_table() {
    let config = RequestStoreConfig {
        request_leg_append_cap: 12,
        request_leg_cap: 34,
        ..RequestStoreConfig::default()
    };
    let bounds = RequestBounds::from_config(&config);
    assert_eq!(bounds.progress_appends_per_leg, 12);
    assert_eq!(bounds.legs_per_request, 34);

    // The shipped defaults are the design's numbers.
    let default = RequestBounds::from_config(&RequestStoreConfig::default());
    assert_eq!(default, RequestBounds::default());
    assert_eq!(default.progress_appends_per_leg, 256);
    assert_eq!(default.legs_per_request, 256);
}

// ===== Issue 4: concurrency, retries, and crash safety =====

#[test]
fn two_simultaneous_resolves_of_one_leg_leave_exactly_one_winner() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    let id = seed(&root);

    let barrier = Arc::new(Barrier::new(2));
    let outcomes: Vec<Result<AppendResult, RequestStoreError>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ["from thread one", "from thread two"]
            .into_iter()
            .map(|summary| {
                let root = root.clone();
                let id = id.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    record_result(
                        &root,
                        &id,
                        &LegResult {
                            leg_name: "reviewer-a".to_string(),
                            result: result(summary),
                            source: LegResultSource::Explicit,
                            issued_by: None,
                            timestamp: ts(3),
                            final_state: None,
                            observed: LegStamp::observed(None, None),
                        },
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect()
    });

    let winners = outcomes.iter().filter(|o| o.is_ok()).count();
    assert_eq!(winners, 1, "exactly one resolve may win: {outcomes:?}");
    let loser = outcomes
        .iter()
        .find_map(|o| o.as_ref().err())
        .expect("one must lose");
    assert!(
        matches!(loser, RequestStoreError::LegAlreadyResolved { .. }),
        "the loser must be told why, got {loser:?}"
    );

    // The log survived the race and still reads.
    let view = read_view(&root, &id).expect("the log must stay readable");
    assert_eq!(view.revision, 2, "exactly one event was appended");
    assert_eq!(
        view.leg("reviewer-a").expect("leg").disposition,
        LegDisposition::Resolved
    );
}

#[test]
fn an_identical_retry_collapses_rather_than_double_appending() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let progress = LegProgress {
        leg_name: "reviewer-a".to_string(),
        content: progress_content("halfway"),
        issued_by: Some("delegate".to_string()),
        timestamp: ts(2),
    };

    let first = append_progress(root, &id, &progress, &RequestBounds::default()).expect("first");
    assert!(first.written);
    let retry = append_progress(root, &id, &progress, &RequestBounds::default()).expect("retry");
    assert!(
        !retry.written,
        "the retry must be a no-op, not a double append"
    );

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.leg("reviewer-a").expect("leg").progress.len(), 1);
}

#[test]
fn an_identical_resolve_retry_is_not_a_spurious_second_result_rejection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let payload = LegResult {
        leg_name: "reviewer-a".to_string(),
        result: result("the answer"),
        source: LegResultSource::Explicit,
        issued_by: None,
        timestamp: ts(3),
        final_state: None,
        observed: LegStamp::observed(None, None),
    };

    record_result(root, &id, &payload).expect("first");
    let retry = record_result(root, &id, &payload)
        .expect("an identical retry must succeed rather than report a second result");
    assert!(!retry.written);

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.revision, 2, "one event, not two");
}

#[test]
fn a_retry_stamped_by_another_process_keeps_the_first_result_and_its_stamp() {
    // The stamp says who wrote a result, not what it is, so the same
    // result retried from a different process replays like any retry:
    // nothing is refused, nothing new is written, and the leg keeps the
    // first writer's stamp.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let first = LegResult {
        leg_name: "reviewer-a".to_string(),
        result: result("the answer"),
        source: LegResultSource::Promoted,
        issued_by: None,
        timestamp: ts(3),
        final_state: Some("done".to_string()),
        observed: LegStamp::observed(Some("sess-b"), Some("anchor-sess-b")),
    };
    record_result(root, &id, &first).expect("first");

    let mut retry = first.clone();
    retry.observed = LegStamp::observed(Some("sess-c"), None);
    let replay = record_result(root, &id, &retry)
        .expect("a retry from another process must replay, not be refused");
    assert!(!replay.written, "a replay writes nothing");

    let view = read_view(root, &id).expect("read");
    assert_eq!(view.revision, 2, "one result event, not two");
    let leg = view.leg("reviewer-a").expect("leg");
    assert_eq!(leg.promoted_by.as_ref().unwrap().harness_id, "sess-b");
}

#[test]
fn a_bounded_lock_wait_surfaces_contention_rather_than_hanging() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    // Hold the lock on a separate descriptor. flock conflicts across
    // open file descriptions even within one process, so this is a
    // faithful stand-in for a second writer.
    let _held = acquire_request_lock(root, &id, Duration::from_secs(1)).expect("hold the lock");

    let started = Instant::now();
    let err = append_under_lock(
        root,
        &id,
        Duration::from_millis(100),
        None,
        Wake::Quiet,
        |_| panic!("the precondition must never run without the lock"),
    )
    .expect_err("must time out");
    assert!(
        matches!(err, RequestStoreError::LockContention { .. }),
        "want LockContention — a transient class the caller may retry — got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the wait must be bounded, not blocking"
    );
}

#[test]
fn a_truncated_final_line_is_recovered_and_a_broken_middle_line_is_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    resolve(root, &id, "reviewer-b", "b");

    let path = log_path(root, &id);
    let original = std::fs::read_to_string(&path).expect("read");

    // Crash mid-write: the last line is cut in half.
    let cut = original.len() - 20;
    std::fs::write(&path, &original[..cut]).expect("truncate");
    let view = read_view(root, &id).expect("a truncated final line is recoverable");
    assert_eq!(
        view.revision, 2,
        "the events before the torn line are still there"
    );
    assert_eq!(
        view.leg("reviewer-b").expect("leg").disposition,
        LegDisposition::Open,
        "the torn event did not land"
    );

    // A broken line that is *not* final is corruption, not recovery:
    // reporting it beats silently dropping the events after it.
    let mut lines: Vec<String> = original.lines().map(str::to_string).collect();
    lines[1] = "{not json".to_string();
    std::fs::write(&path, lines.join("\n") + "\n").expect("write");
    let err = read_view(root, &id).expect_err("a broken middle line must be reported");
    assert!(
        matches!(err, RequestStoreError::Corrupt { .. }),
        "want Corrupt, got {err:?}"
    );
}

#[test]
fn a_torn_tail_is_repaired_before_the_next_append() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");

    // A crash between the payload write and the newline write leaves a
    // line with no terminator.
    let path = log_path(root, &id);
    let mut content = std::fs::read_to_string(&path).expect("read");
    content.push_str("{\"seq\":3,\"timestamp\":\"2026");
    std::fs::write(&path, &content).expect("write torn tail");

    // Appending must repair it first. Without the repair this append
    // would concatenate onto the partial line and make it a non-final
    // malformed line — permanently fatal.
    resolve(root, &id, "reviewer-b", "b");

    let view = read_view(root, &id).expect("the log must still read");
    assert_eq!(view.revision, 3);
    assert_eq!(
        view.leg("reviewer-b")
            .expect("leg")
            .result
            .as_ref()
            .map(|r| r.summary.as_str()),
        Some("b")
    );
    let repaired = std::fs::read_to_string(&path).expect("read");
    assert!(repaired.ends_with('\n'), "the log ends in a newline again");
    assert_eq!(repaired.lines().count(), 4, "header plus three events");
}

/// koto#419: complete events merged onto the last line are not a torn tail.
/// The repair leaves them, where truncating would drop both results, and the
/// reader sees both.
#[test]
fn a_merged_last_line_is_not_truncated_as_a_torn_tail() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    resolve(root, &id, "reviewer-b", "b");

    let path = log_path(root, &id);
    let content = std::fs::read_to_string(&path).expect("read");
    let body = content.strip_suffix('\n').expect("terminated");
    let cut = body.rfind('\n').expect("two event lines");
    let merged = format!("{}{}\n", &body[..cut], &body[cut + 1..]);
    std::fs::write(&path, &merged).expect("write merged tail");

    assert!(
        !repair_torn_tail(&path).expect("repair"),
        "nothing truncated"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("read"), merged);

    let view = read_view(root, &id).expect("the log must still read");
    assert_eq!(view.revision, 3);
    for (leg, summary) in [("reviewer-a", "a"), ("reviewer-b", "b")] {
        assert_eq!(
            view.leg(leg)
                .expect("leg")
                .result
                .as_ref()
                .map(|r| r.summary.as_str()),
            Some(summary)
        );
    }
}

#[test]
fn repairing_a_log_that_needs_nothing_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let path = log_path(root, &id);
    let before = std::fs::read(&path).expect("read");

    assert!(!repair_torn_tail(&path).expect("repair"), "nothing to do");
    assert_eq!(std::fs::read(&path).expect("read"), before);
}

// ===== Issue 5: listing =====

fn seeded_workspace() -> (tempfile::TempDir, Vec<ValidatedRequestId>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();

    let open = create_request_with_id(
        &root,
        &ValidatedRequestId::new("req-open").expect("id"),
        &two_leg_spec(),
        &RequestBounds::default(),
    )
    .expect("create");

    let other_requester = create_request_with_id(
        &root,
        &ValidatedRequestId::new("req-other").expect("id"),
        &NewRequest {
            requested_by: "coord-b".to_string(),
            coordinator_of_record: "coord-c".to_string(),
            ..two_leg_spec()
        },
        &RequestBounds::default(),
    )
    .expect("create");

    let closed = create_request_with_id(
        &root,
        &ValidatedRequestId::new("req-closed").expect("id"),
        &two_leg_spec(),
        &RequestBounds::default(),
    )
    .expect("create");
    resolve(&root, &closed, "reviewer-a", "a");
    resolve(&root, &closed, "reviewer-b", "b");
    close_request(
        &root,
        &closed,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(5),
        },
    )
    .expect("close");

    (dir, vec![closed, open, other_requester])
}

#[test]
fn listing_returns_every_request_in_canonical_order() {
    let (dir, _) = seeded_workspace();
    let rows = list_requests(dir.path(), &ListFilter::default()).expect("list");
    let ids: Vec<&str> = rows.iter().map(|r| r.request_id.as_str()).collect();
    assert_eq!(ids, vec!["req-closed", "req-open", "req-other"]);

    let closed = &rows[0];
    assert_eq!(closed.request_state, RequestState::Closed);
    assert_eq!(
        closed.leg_counts,
        LegCounts {
            total: 2,
            open: 0,
            resolved: 2,
            abandoned: 0
        }
    );
    assert_eq!(closed.requested_by, "coord-a");
    assert_eq!(closed.coordinator_of_record, "coord-a");
    assert_eq!(closed.created_at, ts(0));
}

#[test]
fn listing_filters_by_requester_and_by_coordinator_of_record() {
    let (dir, _) = seeded_workspace();

    let by_requester = list_requests(
        dir.path(),
        &ListFilter {
            requested_by: Some("coord-b".to_string()),
            ..ListFilter::default()
        },
    )
    .expect("list");
    assert_eq!(
        by_requester
            .iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-other"]
    );

    let by_coordinator = list_requests(
        dir.path(),
        &ListFilter {
            coordinator_of_record: Some("coord-c".to_string()),
            ..ListFilter::default()
        },
    )
    .expect("list");
    assert_eq!(
        by_coordinator
            .iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-other"]
    );
}

#[test]
fn listing_filters_by_state_and_by_unresolved_legs() {
    let (dir, _) = seeded_workspace();

    let open = list_requests(
        dir.path(),
        &ListFilter {
            state: Some(RequestState::Open),
            ..ListFilter::default()
        },
    )
    .expect("list");
    assert_eq!(
        open.iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-open", "req-other"]
    );

    let unresolved = list_requests(
        dir.path(),
        &ListFilter {
            unresolved_legs_only: true,
            ..ListFilter::default()
        },
    )
    .expect("list");
    assert_eq!(
        unresolved
            .iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-open", "req-other"],
        "the fully resolved request has no open leg left"
    );
}

#[test]
fn listing_writes_nothing_and_advances_no_cursor() {
    let (dir, _) = seeded_workspace();
    let root = dir.path();

    let before = snapshot(root);
    list_requests(root, &ListFilter::default()).expect("list");
    list_requests(
        root,
        &ListFilter {
            state: Some(RequestState::Open),
            ..ListFilter::default()
        },
    )
    .expect("list");
    let after = snapshot(root);

    assert_eq!(
        before, after,
        "listing is a pure read: no file created, grown, or restamped"
    );
    assert!(
        !root.join("coordinators").exists(),
        "listing must not touch the dispatch cursor"
    );
}

/// Every file under `root` with its length and modification time.
fn snapshot(root: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let entry = entry.expect("entry");
            let md = entry.metadata().expect("metadata");
            if md.is_dir() {
                stack.push(entry.path());
            } else {
                out.push((
                    entry.path(),
                    md.len(),
                    md.modified().expect("modified time"),
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn listing_skips_a_malformed_request_directory_rather_than_failing() {
    let (dir, _) = seeded_workspace();
    let root = dir.path();

    // A directory whose log is unparseable.
    let broken = requests_root(root).join("req-broken");
    std::fs::create_dir_all(&broken).expect("mkdir");
    std::fs::write(broken.join("request.jsonl"), b"not a header\n").expect("write");

    // A directory whose name is not a valid identifier.
    std::fs::create_dir_all(requests_root(root).join("Not.An.Id")).expect("mkdir");

    // A directory with no log at all.
    std::fs::create_dir_all(requests_root(root).join("req-empty")).expect("mkdir");

    let rows =
        list_requests(root, &ListFilter::default()).expect("one bad record must not fail the call");
    assert_eq!(
        rows.iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-closed", "req-open", "req-other"]
    );
}

#[test]
fn listing_an_empty_workspace_is_empty_rather_than_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rows = list_requests(dir.path(), &ListFilter::default()).expect("list");
    assert!(rows.is_empty());
}

// ===== The generic log primitives =====

#[test]
fn the_request_header_rides_the_shared_reader() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let path = log_path(root, &id);

    // The same `read_log` the session store uses, instantiated at the
    // request header — which is the whole point of generifying it.
    let (header, events) =
        persistence::read_log::<RequestHeader>(&path).expect("the shared reader must parse it");
    assert_eq!(header.request_id, id.as_str());
    assert_eq!(events.len(), 1);

    // And the header-only read stops at line one.
    let header_only =
        persistence::read_header_only::<RequestHeader>(&path).expect("header-only read");
    assert_eq!(header_only, header);
}

#[test]
fn a_request_log_from_a_newer_koto_is_refused_at_line_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let path = log_path(root, &id);

    let content = std::fs::read_to_string(&path).expect("read");
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut header: serde_json::Value = serde_json::from_str(&lines[0]).expect("parse header");
    header["schema_version"] = serde_json::json!(REQUEST_SCHEMA_VERSION + 1);
    lines[0] = serde_json::to_string(&header).expect("serialize");
    std::fs::write(&path, lines.join("\n") + "\n").expect("write");

    let err = read_view(root, &id).expect_err("a newer log must be refused");
    assert!(
        err.to_string().contains("incompatible schema version"),
        "want a version error, got {err}"
    );
}

#[test]
fn an_unrecognized_request_event_is_skipped_rather_than_fatal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let path = log_path(root, &id);

    // What a newer koto's seventh variant looks like to this build.
    let unknown = serde_json::json!({
        "seq": 2,
        "timestamp": ts(9),
        "type": "request.leg_deferred",
        "payload": {"request_id": id.as_str(), "leg_name": "reviewer-a"}
    });
    let mut content = std::fs::read_to_string(&path).expect("read");
    content.push_str(&serde_json::to_string(&unknown).expect("serialize"));
    content.push('\n');
    std::fs::write(&path, content).expect("write");

    let view = read_view(root, &id).expect("an unknown event must degrade gracefully");
    assert_eq!(
        view.revision, 2,
        "the unknown event still advances the revision"
    );
    assert_eq!(
        view.leg("reviewer-a").expect("leg").disposition,
        LegDisposition::Open
    );
}

#[test]
fn a_log_carrying_another_requests_events_is_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let path = log_path(root, &id);

    let foreign = Event {
        seq: 2,
        timestamp: ts(9),
        event_type: "request.closed".to_string(),
        payload: EventPayload::RequestClosed {
            request_id: "req-somebody-else".to_string(),
            disposition: CloseDisposition::AllResolved,
            issued_by: None,
        },
        idempotency_hash: None,
    };
    let mut content = std::fs::read_to_string(&path).expect("read");
    content.push_str(&serde_json::to_string(&foreign).expect("serialize"));
    content.push('\n');
    std::fs::write(&path, content).expect("write");

    let err = read_view(root, &id).expect_err("two interleaved logs must not project");
    assert!(
        matches!(err, RequestStoreError::Corrupt { .. }),
        "want Corrupt, got {err:?}"
    );
}

#[test]
fn the_public_primitive_appends_only_when_its_precondition_passes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let payload = EventPayload::RequestLegProgress {
        request_id: id.as_str().to_string(),
        leg_name: "reviewer-a".to_string(),
        content: progress_content("via the primitive"),
        issued_by: None,
    };

    let err = validate_and_append(root, &id, payload.clone(), &ts(2), |view| {
        Err(RequestStoreError::LegNotFound {
            request_id: view.header.request_id.clone(),
            leg_name: "nope".to_string(),
        })
    })
    .expect_err("a rejecting precondition must block the append");
    assert!(matches!(err, RequestStoreError::LegNotFound { .. }));
    assert_eq!(read_view(root, &id).expect("read").revision, 1);

    let revision = validate_and_append(root, &id, payload, &ts(2), |_| Ok(())).expect("append");
    assert_eq!(revision, 2);
}

#[test]
fn summary_field_names_reuse_the_unassigned_child_vocabulary() {
    let (dir, _) = seeded_workspace();
    let rows = list_requests(dir.path(), &ListFilter::default()).expect("list");
    let json = serde_json::to_value(&rows[0]).expect("serialize");
    let keys: Vec<&str> = json
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    // `serde_json::Value` holds object keys sorted, so compare sorted.
    assert_eq!(
        keys,
        vec![
            "coordinator_of_record",
            "created_at",
            "leg_counts",
            "request_id",
            "request_state",
            "requested_by",
        ],
        "`requested_by` and `created_at` are spelled the way an unassigned child spells them, \
         so an operator reading both surfaces learns one vocabulary"
    );
}

#[test]
fn the_quiet_reader_recovers_exactly_what_the_warning_one_does() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");

    // A reader racing a concurrent append sees a torn final line. The
    // request path must recover it without a word on stderr — `wait`
    // polls every two seconds, so warning would make normal operation
    // a stderr stream. The two readers differ in that warning alone.
    let path = log_path(root, &id);
    let mut content = std::fs::read_to_string(&path).expect("read");
    content.push_str("{\"seq\":3,\"timest");
    std::fs::write(&path, &content).expect("write");

    let (loud_header, loud_events) =
        persistence::read_log::<RequestHeader>(&path).expect("warning reader");
    let (quiet_header, quiet_events) =
        persistence::read_log_quiet::<RequestHeader>(&path).expect("quiet reader");
    assert_eq!(loud_header, quiet_header);
    assert_eq!(loud_events.len(), quiet_events.len());
    assert_eq!(quiet_events.len(), 2, "both recover the intact events");
}

// ===== Root attach, self-attached legs, and the refused source =====

use crate::engine::leg_pointer::LegPointer;
use crate::engine::types::{LegAttach, TemplateIdentity};
use crate::template::types::VariableDecl;

/// A request with one `scope` leg naming `scope.md` and pinning TOPIC.
fn seed_scope(root: &Path) -> ValidatedRequestId {
    let spec = NewRequest {
        legs: vec![LegSpec {
            name: "scope".to_string(),
            declaration: LegDeclaration {
                role: "scope".to_string(),
                template: LegTemplates::Many(vec!["scope.md".into(), "scope-alt.md".into()]),
                inputs: serde_json::json!({"TOPIC": "t1", "MERGE": "true"}),
            },
        }],
        inputs: None,
        ..two_leg_spec()
    };
    create_request(root, &spec, &RequestBounds::default()).expect("create")
}

/// A live root session built from `source`, with TOPIC=t1 and MERGE a
/// rebind variable recorded as false.
fn root_session(session_id: &str, source: &str) -> AttachingSession {
    let mut variables = BTreeMap::new();
    variables.insert(
        "TOPIC".to_string(),
        VariableDecl {
            required: true,
            ..Default::default()
        },
    );
    variables.insert(
        "MERGE".to_string(),
        VariableDecl {
            default: "false".to_string(),
            rebind: true,
            ..Default::default()
        },
    );
    let mut bindings = std::collections::HashMap::new();
    bindings.insert("TOPIC".to_string(), "t1".to_string());
    bindings.insert("MERGE".to_string(), "false".to_string());
    AttachingSession {
        session_id: session_id.to_string(),
        template: Some(TemplateIdentity {
            name: Some("scope".to_string()),
            hash: "abc".to_string(),
            source: source.to_string(),
        }),
        variables,
        bindings,
        terminal_state: None,
        pointer: None,
    }
}

fn attach_req(session: AttachingSession) -> AttachLeg {
    AttachLeg {
        leg_name: "scope".to_string(),
        session,
        issued_by: None,
        timestamp: ts(2),
        observed: LegStamp::observed(None, None),
    }
}

fn log_bytes(root: &Path, id: &ValidatedRequestId) -> Vec<u8> {
    std::fs::read(log_path(root, id)).expect("read log")
}

#[test]
fn a_root_attach_records_self_and_the_template_identity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);

    let outcome = attach_leg(
        root,
        &id,
        &attach_req(root_session("scope-t1", "scope-alt.md")),
    )
    .expect("attach");
    assert!(outcome.written);
    let view = read_view(root, &id).expect("view");
    let leg = view.leg("scope").expect("leg");
    assert_eq!(leg.bound_child.as_deref(), Some("scope-t1"));
    assert_eq!(leg.attach, Some(LegAttach::SelfAttached));
    assert_eq!(leg.bound_epoch, None);
    assert_eq!(
        leg.bound_template.as_ref().map(|t| t.source.as_str()),
        Some("scope-alt.md")
    );

    // Again: a no-op.
    let again = attach_leg(
        root,
        &id,
        &attach_req(root_session("scope-t1", "scope-alt.md")),
    )
    .expect("again");
    assert!(!again.written);
}

#[test]
fn precheck_attach_agrees_with_attach_and_writes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    let before = log_bytes(root, &id);

    // Admitted, not yet bound: `false`, and nothing written. The
    // requester comes back with the answer.
    let ok = attach_req(root_session("scope-t1", "scope.md"));
    let admitted = precheck_attach(root, &id, &ok).expect("admitted");
    assert!(!admitted.already_bound);
    assert_eq!(admitted.requested_by, "coord-a");
    // Refused the way attach refuses it.
    let err = precheck_attach(root, &id, &attach_req(root_session("s", "other.md"))).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::TemplateMismatch { .. }),
        "{err}"
    );
    assert_eq!(log_bytes(root, &id), before);

    // Once bound to this session: `true`, a no-op attach.
    attach_leg(root, &id, &ok).expect("attach");
    assert!(
        precheck_attach(root, &id, &ok)
            .expect("already bound")
            .already_bound
    );
    // Bound to another session: refused.
    let err =
        precheck_attach(root, &id, &attach_req(root_session("other", "scope.md"))).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegBoundToDifferentChild { .. }),
        "{err}"
    );
}

#[test]
fn attach_refusals_are_typed_and_write_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    let before = log_bytes(root, &id);

    let err = attach_leg(root, &id, &attach_req(root_session("s", "other.md"))).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::TemplateMismatch { .. }),
        "{err}"
    );

    let mut no_file = root_session("s", "scope.md");
    no_file.template = None;
    let err = attach_leg(root, &id, &attach_req(no_file)).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::TemplateMismatch { .. }),
        "{err}"
    );

    let mut wrong_topic = root_session("s", "scope.md");
    wrong_topic
        .bindings
        .insert("TOPIC".to_string(), "t2".to_string());
    match attach_leg(root, &id, &attach_req(wrong_topic)).unwrap_err() {
        RequestStoreError::InputMismatch {
            key,
            recorded,
            expected,
            ..
        } => {
            assert_eq!(key, "TOPIC");
            assert_eq!(recorded.as_deref(), Some("t2"));
            assert_eq!(expected, "t1");
        }
        other => panic!("expected InputMismatch, got {other}"),
    }

    let mut undeclared = root_session("s", "scope.md");
    undeclared.variables.remove("TOPIC");
    match attach_leg(root, &id, &attach_req(undeclared)).unwrap_err() {
        RequestStoreError::InputMismatch { key, recorded, .. } => {
            assert_eq!(key, "TOPIC");
            assert_eq!(recorded, None);
        }
        other => panic!("expected InputMismatch, got {other}"),
    }

    let mut terminal = root_session("s", "scope.md");
    terminal.terminal_state = Some("done".to_string());
    let err = attach_leg(root, &id, &attach_req(terminal)).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::SessionTerminal { .. }),
        "{err}"
    );

    assert_eq!(log_bytes(root, &id), before, "no refusal writes");
}

#[test]
fn the_bound_child_check_is_made_under_the_lock() {
    // The store function is the only gate: a caller that read the leg
    // unbound and then lost a race to a bind is still refused here.
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "scope".to_string(),
            child_session_id: "someone-else".to_string(),
            dispatch_epoch: Some(0),
            issued_by: None,
            timestamp: ts(1),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("bind");
    let before = log_bytes(root, &id);
    let err = attach_leg(root, &id, &attach_req(root_session("scope-t1", "scope.md"))).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegBoundToDifferentChild { .. }),
        "{err}"
    );
    assert_eq!(log_bytes(root, &id), before);

    // Same for an abandon that landed first.
    let other = seed_scope(root);
    abandon_leg(
        root,
        &other,
        &AbandonLeg {
            leg_name: "scope".to_string(),
            rationale: "gone".to_string(),
            issued_by: None,
            timestamp: ts(1),
        },
    )
    .expect("abandon");
    let err = attach_leg(
        root,
        &other,
        &attach_req(root_session("scope-t1", "scope.md")),
    )
    .unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegAbandoned { .. }),
        "{err}"
    );
}

#[test]
fn a_pointer_is_re_pointed_only_away_from_a_released_leg() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let live = seed_scope(root);
    let target = seed_scope(root);
    attach_leg(
        root,
        &live,
        &attach_req(root_session("scope-t1", "scope.md")),
    )
    .expect("attach");

    let pointing_at = |id: &ValidatedRequestId, leg: &str| {
        let mut s = root_session("scope-t1", "scope.md");
        s.pointer = Some(LegPointer {
            request_id: id.as_str().to_string(),
            leg_name: leg.to_string(),
            bound_at: ts(1),
        });
        s
    };

    // Live leg on another request: refused.
    let err = attach_leg(root, &target, &attach_req(pointing_at(&live, "scope"))).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::SessionBoundToDifferentLeg { .. }),
        "{err}"
    );

    // A pointer at a leg that no longer exists, or a request that does
    // not, holds nothing live.
    let ghost = ValidatedRequestId::new("req-ghost").expect("id");
    let fresh = seed_scope(root);
    attach_leg(root, &fresh, &attach_req(pointing_at(&ghost, "scope"))).expect("ghost pointer");

    // Abandoned leg on a still-open request: released.
    let mut spec = two_leg_spec();
    spec.legs[0].declaration.template = "scope.md".into();
    spec.legs[0].declaration.inputs = serde_json::json!({});
    let two = create_request(root, &spec, &RequestBounds::default()).expect("create");
    abandon_leg(
        root,
        &two,
        &AbandonLeg {
            leg_name: "reviewer-b".to_string(),
            rationale: "gone".to_string(),
            issued_by: None,
            timestamp: ts(1),
        },
    )
    .expect("abandon");
    let released = seed_scope(root);
    attach_leg(
        root,
        &released,
        &attach_req(pointing_at(&two, "reviewer-b")),
    )
    .expect("an abandoned leg releases its session");

    // Closed request: released.
    close_request(
        root,
        &live,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("close");
    attach_leg(root, &target, &attach_req(pointing_at(&live, "scope")))
        .expect("a closed request releases its session");
}

#[test]
fn the_fenced_writes_are_refused_on_a_self_attached_leg_inside_the_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    attach_leg(root, &id, &attach_req(root_session("scope-t1", "scope.md"))).expect("attach");
    let before = log_bytes(root, &id);

    let err = append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "scope".to_string(),
            content: progress_content("x"),
            issued_by: None,
            timestamp: ts(3),
        },
        &RequestBounds::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RequestStoreError::SelfAttachedLeg {
                verb: "progress",
                ..
            }
        ),
        "{err}"
    );

    let err = record_result(
        root,
        &id,
        &LegResult {
            leg_name: "scope".to_string(),
            result: result("forged"),
            source: LegResultSource::Explicit,
            issued_by: None,
            timestamp: ts(3),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RequestStoreError::SelfAttachedLeg {
                verb: "resolve",
                ..
            }
        ),
        "{err}"
    );

    let err = abandon_leg(
        root,
        &id,
        &AbandonLeg {
            leg_name: "scope".to_string(),
            rationale: "stop".to_string(),
            issued_by: None,
            timestamp: ts(3),
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RequestStoreError::SelfAttachedLeg {
                verb: "abandon",
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(log_bytes(root, &id), before);

    // Promotion still lands.
    record_result(
        root,
        &id,
        &LegResult {
            leg_name: "scope".to_string(),
            result: result("real"),
            source: LegResultSource::Promoted,
            issued_by: None,
            timestamp: ts(4),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("promotion onto a self-attached leg");
}

#[test]
fn request_scoped_abandon_reaches_a_self_attached_leg() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    attach_leg(root, &id, &attach_req(root_session("scope-t1", "scope.md"))).expect("attach");
    let outcome = abandon_leg_for_request(
        root,
        &id,
        &AbandonLeg {
            leg_name: "scope".to_string(),
            rationale: "superseded".to_string(),
            issued_by: None,
            timestamp: ts(3),
        },
    )
    .expect("request-scoped abandon");
    assert!(outcome.written);
    let view = read_view(root, &id).expect("view");
    assert_eq!(
        view.leg("scope").unwrap().disposition,
        LegDisposition::Abandoned
    );
}

fn refusal(reason: &str) -> LegRefusal {
    LegRefusal {
        leg_name: "scope".to_string(),
        result: WorkflowResult {
            status: TerminalOutcome::Failure,
            summary: format!("refused: {reason}"),
            payload: Some(serde_json::json!({"outcome": "refused", "reason": reason})),
        },
        issued_by: None,
        timestamp: ts(5),
        observed: LegStamp::observed(None, None),
    }
}

#[test]
fn a_refusal_resolves_an_open_unbound_leg_with_the_refused_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    let outcome = record_refusal(root, &id, &refusal("template-mismatch")).expect("refusal");
    assert!(outcome.written);
    let view = read_view(root, &id).expect("view");
    let leg = view.leg("scope").unwrap();
    assert_eq!(leg.disposition, LegDisposition::Resolved);
    assert_eq!(leg.result_source, Some(LegResultSource::Refused));
    let json = serde_json::to_value(leg).expect("serialize");
    assert_eq!(json["result_source"], "refused");

    // A retry of the same refusal is recognized, not a second result.
    let again = record_refusal(root, &id, &refusal("template-mismatch")).expect("retry");
    assert!(!again.written);
}

#[test]
fn a_refusal_is_rejected_on_a_bound_resolved_abandoned_or_closed_leg() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let bound = seed_scope(root);
    attach_leg(
        root,
        &bound,
        &attach_req(root_session("scope-t1", "scope.md")),
    )
    .expect("attach");
    let before = log_bytes(root, &bound);
    let err = record_refusal(root, &bound, &refusal("x")).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegBoundToChild { .. }),
        "{err}"
    );
    assert_eq!(log_bytes(root, &bound), before);

    let resolved = seed_scope(root);
    record_result(
        root,
        &resolved,
        &LegResult {
            leg_name: "scope".to_string(),
            result: result("answered"),
            source: LegResultSource::Explicit,
            issued_by: None,
            timestamp: ts(3),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("resolve");
    let err = record_refusal(root, &resolved, &refusal("x")).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegAlreadyResolved { .. }),
        "{err}"
    );

    let abandoned = seed_scope(root);
    abandon_leg(
        root,
        &abandoned,
        &AbandonLeg {
            leg_name: "scope".to_string(),
            rationale: "gone".to_string(),
            issued_by: None,
            timestamp: ts(3),
        },
    )
    .expect("abandon");
    let err = record_refusal(root, &abandoned, &refusal("x")).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::LegAbandoned { .. }),
        "{err}"
    );

    let closed = seed_scope(root);
    close_request(
        root,
        &closed,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(3),
        },
    )
    .expect("close");
    let err = record_refusal(root, &closed, &refusal("x")).unwrap_err();
    assert!(
        matches!(err, RequestStoreError::RequestClosed { .. }),
        "{err}"
    );
}

#[test]
fn record_result_cannot_write_the_refused_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed_scope(root);
    let before = log_bytes(root, &id);
    let err = record_result(
        root,
        &id,
        &LegResult {
            leg_name: "scope".to_string(),
            result: result("forged refusal"),
            source: LegResultSource::Refused,
            issued_by: None,
            timestamp: ts(3),
            final_state: None,
            observed: LegStamp::observed(None, None),
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, RequestStoreError::RefusedSourceReserved { .. }),
        "{err}"
    );
    assert_eq!(log_bytes(root, &id), before);
}

#[test]
fn a_template_list_is_bounded_at_create_and_a_single_string_replays_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for templates in [
        LegTemplates::Many(vec![]),
        LegTemplates::Many(
            (0..=MAX_LEG_TEMPLATES)
                .map(|n| format!("t{n}.md"))
                .collect(),
        ),
        LegTemplates::Many(vec!["a.md".into(), String::new()]),
    ] {
        let mut spec = two_leg_spec();
        spec.legs[0].declaration.template = templates;
        let err = create_request(root, &spec, &RequestBounds::default()).unwrap_err();
        assert!(
            matches!(err, RequestStoreError::InvalidLegTemplate { .. }),
            "{err}"
        );
    }

    // The single-string form serializes exactly as before lists existed.
    let json = serde_json::to_value(declaration("perf")).expect("serialize");
    assert_eq!(json["template"], "review");
    let back: LegDeclaration =
        serde_json::from_value(serde_json::json!({"role":"r","template":"x.md","inputs":{}}))
            .expect("old shape");
    assert_eq!(back.template, LegTemplates::One("x.md".into()));
}

#[test]
fn a_pre_attach_bind_event_replays_with_no_attach_or_identity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-1".to_string(),
            dispatch_epoch: Some(0),
            issued_by: None,
            timestamp: ts(1),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("bind");
    let log = std::fs::read_to_string(log_path(root, &id)).expect("read");
    assert!(
        !log.contains("\"attach\"") && !log.contains("\"template\":{"),
        "a coordinator's bind writes the same event shape as before: {log}"
    );
    let view = read_view(root, &id).expect("view");
    let leg = view.leg("reviewer-a").unwrap();
    assert_eq!(leg.attach, None);
    let json = serde_json::to_value(leg).expect("serialize");
    assert!(json.get("attach").is_none() && json.get("bound_template").is_none());
}

// ===== Leg wake: which writes ring the request's principals =====

fn wake_cursor(root: &Path, session: &str) -> crate::engine::wake_signal::WakeCursor {
    let id = crate::engine::types::ValidatedSessionId::new(session).expect("session id");
    crate::engine::wake_signal::read_cursor(root, &id).expect("read cursor")
}

fn wake_lines(root: &Path, session: &str) -> usize {
    let id = crate::engine::types::ValidatedSessionId::new(session).expect("session id");
    std::fs::read_to_string(crate::engine::wake_signal::wake_path(root, &id))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn abandon(root: &Path, id: &ValidatedRequestId, leg: &str) -> AppendResult {
    abandon_leg(
        root,
        id,
        &AbandonLeg {
            leg_name: leg.to_string(),
            rationale: "not needed".to_string(),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("abandon")
}

fn close(root: &Path, id: &ValidatedRequestId) {
    close_request(
        root,
        id,
        &CloseRequest {
            disposition: None,
            issued_by: None,
            timestamp: ts(6),
        },
    )
    .expect("close");
}

#[test]
fn every_disposition_write_rings_before_it_returns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);

    let mut last = wake_cursor(root, "coord-a");
    let step = |label: &str, last: &mut crate::engine::wake_signal::WakeCursor| {
        let now = wake_cursor(root, "coord-a");
        assert_ne!(&now, last, "{label} did not ring");
        *last = now;
    };

    record_result(
        root,
        &id,
        &LegResult {
            leg_name: "reviewer-a".to_string(),
            result: result("done"),
            source: LegResultSource::Promoted,
            issued_by: None,
            timestamp: ts(3),
            final_state: Some("done".to_string()),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("promoted result");
    step("a promoted result", &mut last);

    abandon(root, &id, "reviewer-b");
    step("a leg abandonment", &mut last);

    close(root, &id);
    step("a close", &mut last);

    let explicit = seed(root);
    resolve(root, &explicit, "reviewer-a", "a");
    step("an explicit resolve", &mut last);

    let refused = seed_scope(root);
    record_refusal(root, &refused, &refusal("template-mismatch")).expect("refusal");
    step("a refusal", &mut last);

    let whole = seed(root);
    abandon_leg_for_request(
        root,
        &whole,
        &AbandonLeg {
            leg_name: "reviewer-a".to_string(),
            rationale: "superseded".to_string(),
            issued_by: None,
            timestamp: ts(4),
        },
    )
    .expect("request-scoped abandon");
    step("a request abandonment", &mut last);
}

#[test]
fn creating_binding_and_progress_do_not_ring() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let before = wake_cursor(root, "coord-a");

    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-1".to_string(),
            dispatch_epoch: Some(1),
            issued_by: None,
            timestamp: ts(2),
            observed: LegStamp::observed(None, None),
        },
    )
    .expect("bind");
    append_progress(
        root,
        &id,
        &LegProgress {
            leg_name: "reviewer-a".to_string(),
            content: progress_content("halfway"),
            issued_by: None,
            timestamp: ts(3),
        },
        &RequestBounds::default(),
    )
    .expect("progress");

    assert_eq!(wake_cursor(root, "coord-a"), before);
    assert_eq!(before, crate::engine::wake_signal::WakeCursor::empty());
}

#[test]
fn a_recognised_retry_and_a_repeated_abandon_ring_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    resolve(root, &id, "reviewer-a", "a");
    let again = resolve(root, &id, "reviewer-a", "a");
    assert!(!again.written, "the retry is recognised, not re-written");
    assert_eq!(wake_lines(root, "coord-a"), 2);

    abandon(root, &id, "reviewer-b");
    let repeat = abandon(root, &id, "reviewer-b");
    assert!(!repeat.written);
    assert_eq!(wake_lines(root, "coord-a"), 4);
}

#[cfg(unix)]
#[test]
fn an_unwritable_wakes_directory_does_not_fail_the_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let wakes = crate::engine::wake_signal::wakes_dir(root);
    std::fs::create_dir_all(&wakes).unwrap();
    std::fs::set_permissions(&wakes, std::fs::Permissions::from_mode(0o500)).unwrap();

    let outcome = resolve(root, &id, "reviewer-a", "a");

    std::fs::set_permissions(&wakes, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(outcome.written);
    let view = read_view(root, &id).expect("read");
    assert_eq!(
        view.leg("reviewer-a").unwrap().disposition,
        LegDisposition::Resolved
    );
}

// ===== koto#930: the observed stamp on a leg result =====

fn observed(harness: Option<&str>, anchor: Option<&str>) -> crate::decisions::decider::Observed {
    crate::decisions::decider::Observed {
        harness: harness.map(str::to_string),
        anchor: anchor.map(str::to_string),
        ..Default::default()
    }
}

#[test]
fn the_stamp_carries_the_known_id_and_its_own_anchor() {
    let s = leg_stamp(&observed(Some("sess-b"), Some("anchor-sess-b")));
    assert_eq!(s.harness_id, "sess-b");
    assert_eq!(s.anchor, "anchor-sess-b");
    assert_eq!(s.label, crate::decisions::decider::Source::Observed);
    // A successor in the same family still belongs to the session.
    let s = leg_stamp(&observed(Some("sess-b"), Some("anchor-sess-b-s2")));
    assert_eq!(s.anchor, "anchor-sess-b-s2");
}

#[test]
fn an_anchor_from_another_family_reads_unknown() {
    // An anchor variable left in the shell from session A never pairs
    // with session B's id.
    let s = leg_stamp(&observed(Some("sess-b"), Some("anchor-sess-a")));
    assert_eq!(s.harness_id, "sess-b");
    assert_eq!(s.anchor, LegStamp::UNKNOWN);
}

#[test]
fn an_unknown_id_makes_the_anchor_unknown_too() {
    let s = leg_stamp(&observed(None, Some("anchor-sess-a")));
    assert_eq!(s.harness_id, LegStamp::UNKNOWN);
    assert_eq!(s.anchor, LegStamp::UNKNOWN);
    let s = leg_stamp(&observed(None, None));
    assert_eq!(
        (s.harness_id.as_str(), s.anchor.as_str()),
        ("unknown", "unknown")
    );
}

#[test]
fn every_result_path_puts_its_stamp_on_the_view() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let stamp = LegStamp::observed(Some("sess-b"), Some("anchor-sess-b"));
    record_result(
        root,
        &id,
        &LegResult {
            leg_name: "reviewer-a".to_string(),
            result: result("explicit"),
            source: LegResultSource::Explicit,
            issued_by: Some("someone-else".to_string()),
            timestamp: ts(3),
            final_state: None,
            observed: stamp.clone(),
        },
    )
    .expect("record");
    let mut refusal = refusal("var_mismatch");
    refusal.leg_name = "reviewer-b".to_string();
    refusal.observed = LegStamp::observed(Some("sess-c"), None);
    record_refusal(root, &id, &refusal).expect("refusal");

    let view = read_view(root, &id).expect("view");
    let a = view.leg("reviewer-a").unwrap();
    // The stamp names the writing process, never the issued_by claim.
    assert_eq!(a.promoted_by.as_ref(), Some(&stamp));
    let b = view.leg("reviewer-b").unwrap();
    assert_eq!(b.promoted_by.as_ref().unwrap().harness_id, "sess-c");
    assert_eq!(b.promoted_by.as_ref().unwrap().anchor, "unknown");
    // The rendered view spells the label out.
    let json = serde_json::to_value(a).unwrap();
    assert_eq!(json["promoted_by"]["label"], "observed");
}

#[test]
fn a_result_written_before_the_stamp_reads_missing_and_the_view_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    // A result line as koto wrote it before the stamp existed.
    let old = serde_json::json!({
        "seq": 2,
        "timestamp": ts(3),
        "type": "request.leg_result",
        "payload": {
            "request_id": id.as_str(),
            "leg_name": "reviewer-a",
            "result": {"status": "success", "summary": "old"},
            "source": "promoted",
            "final_state": "done"
        }
    });
    let path = log_path(root, &id);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(old.to_string().as_bytes());
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();

    let view = read_view(root, &id).expect("an old result must still load");
    let a = view.leg("reviewer-a").unwrap();
    assert_eq!(a.disposition, LegDisposition::Resolved);
    assert_eq!(a.promoted_by, None, "missing, not unknown");
    let json = serde_json::to_value(a).unwrap();
    assert!(
        json.get("promoted_by").is_none(),
        "a missing stamp is an absent key: {json}"
    );
}

// ===== koto#931: the observed stamp on a leg's bind =====

#[test]
fn a_bind_written_before_the_stamp_reads_missing_and_the_view_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    // A self-attach line as koto wrote it before binds were stamped.
    let old = serde_json::json!({
        "seq": 2,
        "timestamp": ts(2),
        "type": "request.leg_bound",
        "payload": {
            "request_id": id.as_str(),
            "leg_name": "reviewer-a",
            "child_session_id": "scope-t1",
            "attach": "self"
        }
    });
    let path = log_path(root, &id);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(old.to_string().as_bytes());
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();

    let view = read_view(root, &id).expect("an old bind must still load");
    let leg = view.leg("reviewer-a").unwrap();
    assert!(leg.is_self_attached());
    assert_eq!(leg.bound_by, None, "missing, not unknown");

    // A stamped promotion onto it: with no binder stamp there is nothing to
    // compare, so the mark is left out rather than guessed.
    record_result(
        root,
        &id,
        &LegResult {
            leg_name: "reviewer-a".to_string(),
            result: result("promoted"),
            source: LegResultSource::Promoted,
            issued_by: None,
            timestamp: ts(3),
            final_state: Some("done".to_string()),
            observed: LegStamp::observed(Some("sess-b"), None),
        },
    )
    .expect("promotion");
    let view = read_view(root, &id).expect("view");
    let leg = view.leg("reviewer-a").unwrap();
    assert_eq!(leg.different_driver, None);
    let json = serde_json::to_value(leg).unwrap();
    assert!(json.get("bound_by").is_none(), "{json}");
    assert!(json.get("different_driver").is_none(), "{json}");
}

#[test]
fn every_bind_path_puts_its_stamp_on_the_view() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let id = seed(root);
    let stamp = LegStamp::observed(Some("sess-coord"), None);
    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-1".to_string(),
            dispatch_epoch: Some(0),
            issued_by: Some("someone-else".to_string()),
            timestamp: ts(2),
            observed: stamp.clone(),
        },
    )
    .expect("bind");
    // The epoch re-record is a bind too, and re-stamps the leg.
    let rebind = LegStamp::observed(Some("sess-coord-2"), None);
    bind_leg(
        root,
        &id,
        &BindLeg {
            leg_name: "reviewer-a".to_string(),
            child_session_id: "child-1".to_string(),
            dispatch_epoch: Some(1),
            issued_by: None,
            timestamp: ts(3),
            observed: rebind.clone(),
        },
    )
    .expect("re-record");
    let view = read_view(root, &id).expect("view");
    let leg = view.leg("reviewer-a").unwrap();
    assert_eq!(leg.bound_by.as_ref(), Some(&rebind));
    assert_eq!(
        leg.different_driver, None,
        "an on-behalf bind is never marked"
    );
}

// ===== bound_superseded =====

mod bound_superseded {
    use super::*;
    use crate::engine::persistence::{
        append_header, append_supersede_fence, SupersedeFence, FENCE_LOCK_WAIT,
    };
    use crate::engine::types::StateFileHeader;
    use crate::session::local::LocalBackend;
    use crate::session::SessionBackend;

    fn sessions(dir: &Path) -> LocalBackend {
        LocalBackend::with_base_dir(dir.join("sessions"))
    }

    fn make_session(backend: &LocalBackend, name: &str) {
        let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": name,
            "template_hash": "abc",
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        header.session_id = format!("id-{name}");
        backend.create(name).unwrap();
        append_header(&log_path(backend, name), &header).unwrap();
    }

    fn log_path(backend: &LocalBackend, name: &str) -> PathBuf {
        backend
            .session_dir(name)
            .join(crate::session::state_file_name(name))
    }

    fn fence(backend: &LocalBackend, name: &str, by: &str, replaced: bool) {
        let fence = SupersedeFence {
            by: by.to_string(),
            by_session_id: format!("id-{by}"),
            actor: Default::default(),
            at: "2026-01-01T00:00:00Z".to_string(),
            replaced,
            place: None,
            root: None,
            attempt: None,
            package: None,
        };
        append_supersede_fence(
            &log_path(backend, name),
            &fence,
            "2026-01-01T00:00:00Z",
            FENCE_LOCK_WAIT,
        )
        .unwrap();
    }

    fn bind(root: &Path, id: &ValidatedRequestId, leg: &str, child: &str) {
        let bind = BindLeg {
            leg_name: leg.to_string(),
            child_session_id: child.to_string(),
            dispatch_epoch: Some(1),
            issued_by: None,
            timestamp: ts(2),
            observed: LegStamp::observed(None, None),
        };
        bind_leg(root, id, &bind).expect("bind");
    }

    fn marked(root: &Path, id: &ValidatedRequestId, backend: &LocalBackend) -> RequestView {
        let mut view = read_view(root, id).expect("read");
        mark_bound_superseded(&mut view, backend);
        view
    }

    #[test]
    fn a_bound_session_replaced_through_supersede_reads_true() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);
        make_session(&backend, "child-a");
        make_session(&backend, "child-b");
        bind(root, &id, "reviewer-a", "child-a");
        fence(&backend, "child-a", "child-b", false);

        let view = marked(root, &id, &backend);
        assert_eq!(view.leg("reviewer-a").unwrap().bound_superseded, Some(true));
    }

    #[test]
    fn a_live_bound_session_reads_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);
        make_session(&backend, "child-a");
        bind(root, &id, "reviewer-a", "child-a");

        let view = marked(root, &id, &backend);
        assert_eq!(
            view.leg("reviewer-a").unwrap().bound_superseded,
            Some(false)
        );
    }

    #[test]
    fn a_bound_session_that_finished_reads_false() {
        // A finished root session is cleaned up on its terminal tick unless it
        // was ticked with --no-cleanup: either way its log holds no fence.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);
        make_session(&backend, "child-a");
        bind(root, &id, "reviewer-a", "child-a");
        record_result(
            root,
            &id,
            &LegResult {
                leg_name: "reviewer-a".to_string(),
                result: result("done"),
                source: LegResultSource::Promoted,
                issued_by: None,
                timestamp: ts(3),
                final_state: None,
                observed: LegStamp::observed(None, None),
            },
        )
        .expect("promote");
        assert_eq!(
            marked(root, &id, &backend)
                .leg("reviewer-a")
                .unwrap()
                .bound_superseded,
            Some(false),
            "a finished session that was kept has no fence"
        );

        std::fs::remove_dir_all(backend.session_dir("child-a")).unwrap();
        assert_eq!(
            marked(root, &id, &backend)
                .leg("reviewer-a")
                .unwrap()
                .bound_superseded,
            Some(false),
            "a finished session that was cleaned up has no log, so no fence"
        );
    }

    #[test]
    fn a_bound_session_closed_through_replace_reads_false() {
        // `init --replace` cancels the old session in the fence's write, and
        // that cancel answers the leg, so the leg is not stranded.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);
        make_session(&backend, "child-a");
        bind(root, &id, "reviewer-a", "child-a");
        fence(&backend, "child-a", "child-b", true);

        let view = marked(root, &id, &backend);
        assert_eq!(
            view.leg("reviewer-a").unwrap().bound_superseded,
            Some(false)
        );
    }

    #[test]
    fn an_unbound_leg_loads_and_is_not_marked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);

        let view = marked(root, &id, &backend);
        let leg = view.leg("reviewer-a").unwrap();
        assert_eq!(leg.bound_child, None);
        assert_eq!(leg.bound_superseded, None);
        let json = serde_json::to_value(leg).unwrap();
        assert!(json.get("bound_superseded").is_none(), "{json}");
    }

    #[test]
    fn replay_alone_never_sets_the_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let backend = sessions(root);
        let id = seed(root);
        make_session(&backend, "child-a");
        bind(root, &id, "reviewer-a", "child-a");
        fence(&backend, "child-a", "child-b", false);

        let view = read_view(root, &id).expect("read");
        assert_eq!(view.leg("reviewer-a").unwrap().bound_superseded, None);
    }
}
