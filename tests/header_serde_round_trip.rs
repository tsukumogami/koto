//! Round-trip + pre-request-store back-compat coverage for the
//! request-store fields added to [`StateFileHeader`] in Issue 1.
//!
//! Anchors Decision 1 (wire vocabulary) and Decision 5 (external
//! consumer compatibility): the new fields must serialize via additive,
//! `skip_serializing_if`-guarded keys, and pre-request-store fixture
//! headers (the JSON form external consumers already write) must
//! deserialize cleanly with all new fields defaulted to `None` / `0`.

#[path = "support/host_session.rs"]
mod host_session;

use koto::engine::types::{AssignmentClaim, StateFileHeader};

fn full_header() -> StateFileHeader {
    StateFileHeader {
        command_environment: None,
        schema_version: 1,
        workflow: "wf".to_string(),
        template_hash: "deadbeef".to_string(),
        created_at: "2026-05-24T00:00:00Z".to_string(),
        parent_workflow: Some("parent".to_string()),
        template_source_dir: None,
        template_source_file: None,
        origin: None,
        execution_dir: Some(std::path::PathBuf::from("/abs/checkout")),
        session_id: "sess-1".to_string(),
        intent: Some("ship request-store".to_string()),
        template_name: Some("agent.md".to_string()),
        needs_agent: Some(true),
        role: Some("implementer".to_string()),
        inputs: Some(serde_json::json!({"issue": 1, "wave": 0})),
        coordinator_of_record: Some("coord-7".to_string()),
        requested_by: Some("work-coord".to_string()),
        assignment_claim: Some(AssignmentClaim {
            coord_id: "coord-7".to_string(),
            claimed_at: "2026-05-24T00:00:01Z".to_string(),
        }),
        dispatch_epoch: 3,
        priority: Some(7),
        deadline: Some("2026-05-24T01:00:00Z".to_string()),
        retry_count: Some(2),
        agent_config: Some(serde_json::json!({"timeout": "1h"})),
        kind: None,
        holds_recorded: None,
        absorbed: Vec::new(),
        root: None,
        root_session_id: None,
        parent_session_id: None,
        respawn_generation: None,
    }
}

#[test]
fn full_header_round_trips() {
    let header = full_header();
    let json = serde_json::to_string(&header).expect("serialize");
    let parsed: StateFileHeader = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(header, parsed);

    // Re-serializing must produce identical JSON.
    let json2 = serde_json::to_string(&parsed).expect("reserialize");
    assert_eq!(
        json, json2,
        "round-tripped serialization must be byte-identical"
    );

    // Sanity-check that the new request-store keys are actually present on the wire.
    assert!(json.contains("\"needs_agent\":true"));
    assert!(json.contains("\"role\":\"implementer\""));
    assert!(json.contains("\"coordinator_of_record\":\"coord-7\""));
    assert!(json.contains("\"requested_by\":\"work-coord\""));
    assert!(json.contains("\"assignment_claim\""));
    assert!(json.contains("\"claimed_at\":\"2026-05-24T00:00:01Z\""));
    assert!(json.contains("\"dispatch_epoch\":3"));
    assert!(json.contains("\"priority\":7"));
    assert!(json.contains("\"deadline\":\"2026-05-24T01:00:00Z\""));
    assert!(json.contains("\"retry_count\":2"));
    assert!(json.contains("\"agent_config\""));
    assert!(json.contains("\"execution_dir\":\"/abs/checkout\""));
}

#[test]
fn pre_request_store_fixture_header_deserializes_with_defaults() {
    // Frozen pre-request-store fixture: exactly the keys external
    // consumers write today. None of the seven additive or four reserved
    // request-store keys may be required for deserialization, and
    // `dispatch_epoch` must default to 0 when absent.
    let pre_request_store_json = r#"{
        "schema_version": 1,
        "workflow": "old-wf",
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z"
    }"#;
    let parsed: StateFileHeader = serde_json::from_str(pre_request_store_json)
        .expect("pre-request-store fixture must deserialize");
    assert_eq!(parsed.needs_agent, None);
    assert_eq!(parsed.role, None);
    assert_eq!(parsed.inputs, None);
    assert_eq!(parsed.coordinator_of_record, None);
    assert_eq!(parsed.requested_by, None);
    assert_eq!(parsed.assignment_claim, None);
    assert_eq!(parsed.dispatch_epoch, 0);
    assert_eq!(parsed.priority, None);
    assert_eq!(parsed.deadline, None);
    assert_eq!(parsed.retry_count, None);
    assert_eq!(parsed.agent_config, None);
    // Anchoring is additive over the same frozen fixture: a header
    // written before `execution_dir` existed still loads, with no
    // anchor recorded. Its first tick adopts one (R14, R24).
    assert_eq!(parsed.execution_dir, None);
    // A header written before replace existed reads as one that absorbed
    // nothing and started where it stands.
    assert!(parsed.absorbed.is_empty());
    assert_eq!(parsed.root, None);
}

#[test]
fn header_without_schema_version_defaults_to_1() {
    // Sessions written before `schema_version` was added to the header
    // omit the key entirely. Such a header must deserialize (as version
    // 1) rather than failing with "missing field schema_version", so
    // discovery stops warning about it and the session stays readable.
    let legacy_json = r#"{
        "workflow": "old-wf",
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z"
    }"#;
    let parsed: StateFileHeader =
        serde_json::from_str(legacy_json).expect("header missing schema_version must deserialize");
    assert_eq!(parsed.schema_version, 1);
}

#[test]
fn needs_agent_alone_deserializes() {
    // CLI-layer companion validation is owned by Issue 4; the type
    // layer must accept `needs_agent = true` even without role /
    // inputs / coordinator_of_record / requested_by.
    let json = r#"{
        "schema_version": 1,
        "workflow": "wf",
        "template_hash": "h",
        "created_at": "2026-05-24T00:00:00Z",
        "needs_agent": true
    }"#;
    let parsed: StateFileHeader = serde_json::from_str(json).expect("must deserialize");
    assert_eq!(parsed.needs_agent, Some(true));
    assert_eq!(parsed.role, None);
    assert_eq!(parsed.inputs, None);
    assert_eq!(parsed.coordinator_of_record, None);
    assert_eq!(parsed.requested_by, None);
}

#[test]
fn none_valued_request_store_fields_produce_no_keys_on_the_wire() {
    // External consumer compatibility contract (Decision 5): a header whose
    // request-store fields are all `None` must serialize without
    // introducing any of the new keys, so pre-request-store readers
    // see byte-identical output.
    let header = StateFileHeader {
        command_environment: None,
        schema_version: 1,
        workflow: "wf".to_string(),
        template_hash: "h".to_string(),
        created_at: "2026-05-24T00:00:00Z".to_string(),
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
    let json = serde_json::to_string(&header).expect("serialize");
    for key in [
        "needs_agent",
        "role",
        "inputs",
        "coordinator_of_record",
        "requested_by",
        "assignment_claim",
        "priority",
        "deadline",
        "retry_count",
        "agent_config",
        "execution_dir",
    ] {
        assert!(
            !json.contains(key),
            "key `{}` must be omitted when None, got {}",
            key,
            json
        );
    }
    // `dispatch_epoch` is a plain u32 with `#[serde(default)]`, so it
    // is always serialized (no `skip_serializing_if`). Confirm that
    // contract here so pre-request-store readers can decide how to treat it.
    assert!(
        json.contains("\"dispatch_epoch\":0"),
        "dispatch_epoch must always serialize, got {}",
        json
    );
}

/// A header written without `execution_dir` round-trips without gaining the
/// key (R24). The absence is what makes the session's first tick adopt an
/// anchor rather than compare against one, so re-serializing it as `null` --
/// or as any path -- would change what the next tick does.
#[test]
fn a_header_written_without_execution_dir_round_trips_without_it() {
    let unanchored = r#"{
        "schema_version": 1,
        "workflow": "old-wf",
        "template_hash": "abc",
        "created_at": "2026-01-01T00:00:00Z"
    }"#;
    let parsed: StateFileHeader =
        serde_json::from_str(unanchored).expect("an unanchored header must deserialize");
    assert_eq!(parsed.execution_dir, None);

    let json = serde_json::to_string(&parsed).expect("serialize");
    assert!(
        !json.contains("execution_dir"),
        "a None anchor must leave no key on the wire, got: {}",
        json
    );

    let reparsed: StateFileHeader = serde_json::from_str(&json).expect("reparse");
    assert_eq!(parsed, reparsed);
}

/// An anchored header keeps its exact path across a round trip. The anchor is
/// compared byte-exact against the tick's canonicalized working directory, so
/// any normalization serde applied here would refuse a session standing in the
/// right place.
#[test]
fn an_anchored_header_preserves_its_path_exactly() {
    let mut header = full_header();
    header.execution_dir = Some(std::path::PathBuf::from("/home/user/src/koto"));

    let json = serde_json::to_string(&header).expect("serialize");
    let parsed: StateFileHeader = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
        parsed.execution_dir,
        Some(std::path::PathBuf::from("/home/user/src/koto"))
    );
    assert_eq!(header, parsed);
}

#[test]
fn dispatch_epoch_defaults_to_zero_when_absent() {
    let json = r#"{
        "schema_version": 1,
        "workflow": "wf",
        "template_hash": "h",
        "created_at": "2026-05-24T00:00:00Z"
    }"#;
    let parsed: StateFileHeader = serde_json::from_str(json).expect("must deserialize");
    assert_eq!(parsed.dispatch_epoch, 0);
}

#[test]
fn assignment_claim_round_trips() {
    let claim = AssignmentClaim {
        coord_id: "coord-7".to_string(),
        claimed_at: "2026-05-24T00:00:01Z".to_string(),
    };
    let json = serde_json::to_string(&claim).expect("serialize");
    assert!(json.contains("\"coord_id\":\"coord-7\""));
    assert!(json.contains("\"claimed_at\":\"2026-05-24T00:00:01Z\""));
    let parsed: AssignmentClaim = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(claim, parsed);
}

// ---------------------------------------------------------------------------
// command environment (DESIGN-koto-fixed-environment.md)
// ---------------------------------------------------------------------------

#[test]
fn command_environment_round_trips_and_is_omitted_when_absent() {
    use koto::engine::types::CommandEnvironment;

    let mut header = full_header();
    let absent = serde_json::to_value(&header).unwrap();
    assert!(
        absent.get("command_environment").is_none(),
        "an unrecorded session writes no key"
    );

    header.command_environment = Some(CommandEnvironment {
        path: Some("/usr/bin:/bin".to_string()),
        path_absent: Vec::new(),
        home_absent: false,
        xdg_config_home_absent: false,
        home: Some("/home/u".to_string()),
        xdg_config_home: None,
        pass: vec!["TMPDIR".to_string()],
        legacy: false,
    });
    let json = serde_json::to_string(&header).unwrap();
    let back: StateFileHeader = serde_json::from_str(&json).unwrap();
    assert_eq!(back, header);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let record = &value["command_environment"];
    assert!(record.get("xdg_config_home").is_none());
    assert!(
        record.get("legacy").is_none(),
        "legacy is omitted when false"
    );
    assert!(
        record.get("path_absent").is_none(),
        "path_absent is omitted when empty"
    );
}

/// A record written before `path_absent` existed reads as one whose every
/// `PATH` entry existed when it was recorded: the field defaults to empty.
#[test]
fn a_record_without_path_absent_reads_as_an_empty_list() {
    let json = r#"{"schema_version":1,"workflow":"wf","template_hash":"h",
        "created_at":"2026-01-01T00:00:00Z",
        "command_environment":{"path":"/usr/bin:/opt/tool/bin","home":"/home/u","pass":["TMPDIR"]}}"#;
    let header: StateFileHeader = serde_json::from_str(json).expect("older record");
    let record = header.command_environment.unwrap();
    assert!(record.path_absent.is_empty());
    assert!(!record.home_absent && !record.xdg_config_home_absent);
    assert_eq!(record.path.as_deref(), Some("/usr/bin:/opt/tool/bin"));

    let mut with_absent = record.clone();
    with_absent.path_absent = vec!["/opt/tool/bin".to_string()];
    let text = serde_json::to_string(&with_absent).unwrap();
    assert_eq!(
        serde_json::from_str::<koto::engine::types::CommandEnvironment>(&text).unwrap(),
        with_absent
    );
}

/// A reader built before a field existed skips it: headers are not
/// `deny_unknown_fields`, which is what keeps the record additive (R21).
#[test]
fn a_header_with_an_unknown_field_still_deserializes() {
    let json = r#"{"schema_version":1,"workflow":"wf","template_hash":"h",
        "created_at":"2026-01-01T00:00:00Z",
        "command_environment":{"path":"/usr/bin","pass":[]},
        "a_field_from_the_future":{"x":1}}"#;
    let header: StateFileHeader = serde_json::from_str(json).expect("tolerant header");
    assert_eq!(
        header.command_environment.unwrap().path.as_deref(),
        Some("/usr/bin")
    );
}
