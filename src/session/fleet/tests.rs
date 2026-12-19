use super::*;
use crate::engine::types::{AnchorStarted, Event, EventPayload, ANCHOR_STARTED};

const P1: &str = "0123456789abcdef";
const P2: &str = "fedcba9876543210";

fn started(opened: &str, dispatched_by: Option<&str>, prefix: Option<&str>) -> Event {
    Event {
        seq: 1,
        timestamp: "2026-12-01T00:00:00.000Z".to_string(),
        event_type: ANCHOR_STARTED.to_string(),
        payload: EventPayload::AnchorStarted(AnchorStarted {
            source: "startup".to_string(),
            harness_session: "h".to_string(),
            opened: opened.to_string(),
            process: None,
            workspace: None,
            transcript: None,
            predecessor: None,
            reason: None,
            dispatched_by: dispatched_by.map(str::to_string),
            dispatcher_prefix: prefix.map(str::to_string),
            origin: None,
        }),
        idempotency_hash: None,
    }
}

#[test]
fn the_record_is_the_creating_events_dispatcher_and_prefix() {
    let events = vec![started("new", Some("anchor-top"), Some(P1))];
    assert_eq!(
        current(&events),
        Some(DispatcherRecord {
            name: "anchor-top".to_string(),
            prefix: Some(P1.to_string()),
        })
    );
}

#[test]
fn a_continue_never_changes_the_record() {
    let events = vec![
        started("new", Some("anchor-top"), Some(P1)),
        started("continued", Some("anchor-other"), Some(P2)),
    ];
    assert_eq!(current(&events).unwrap().name, "anchor-top");

    let none_first = vec![
        started("new", None, None),
        started("continued", Some("anchor-other"), Some(P2)),
    ];
    assert_eq!(current(&none_first), None);
}

#[test]
fn a_record_with_no_prefix_takes_the_anchors_own() {
    let events = vec![started("reopened", Some("anchor-top"), None)];
    let r = current(&events).unwrap();
    assert_eq!(r.prefix, None);
    assert_eq!(r.prefix_or(P2), P2);
    assert!(r.names(P2, "anchor-top", P2));
    assert!(!r.names(P1, "anchor-top", P2));
    assert!(!r.names(P2, "anchor-else", P2));
}

#[test]
fn a_malformed_prefix_on_the_event_is_not_taken() {
    let events = vec![started("new", Some("anchor-top"), Some("NOT-HEX"))];
    assert_eq!(current(&events).unwrap().prefix, None);
}

#[test]
fn a_state_file_read_from_bytes_gives_the_same_record() {
    let header = serde_json::json!({
        "schema_version": 1, "workflow": "anchor-c", "template_hash": "x",
        "created_at": "2026-12-01T00:00:00.000Z", "session_id": "sid-c",
    });
    let event = started("successor", Some("anchor-top"), Some(P1));
    let bytes = format!("{}\n{}\n", header, serde_json::to_string(&event).unwrap());
    let (h, events) = crate::engine::persistence::parse_state_log(bytes.as_bytes()).unwrap();
    assert_eq!(h.session_id, "sid-c");
    assert_eq!(
        current(&events),
        Some(DispatcherRecord {
            name: "anchor-top".to_string(),
            prefix: Some(P1.to_string()),
        })
    );
}

#[test]
fn pointer_keys_are_built_from_checked_parts_only() {
    assert_eq!(
        pointer_key(P1, "anchor-a", P2, "anchor-b").as_deref(),
        Some(format!("{P1}/anchor-a/ctx/koto/dispatched/{P2}/anchor-b").as_str())
    );
    assert_eq!(pointer_key("short", "anchor-a", P2, "anchor-b"), None);
    assert_eq!(pointer_key(P1, "../x", P2, "anchor-b"), None);
    assert_eq!(pointer_key(P1, "anchor-a", P2, "a/b"), None);
}

#[test]
fn child_link_keys_are_built_from_checked_parts_only() {
    let key = child_link_key(P2, "anchor-b", "1a304ea0-f1ad").unwrap();
    assert_eq!(key, format!("koto/child-links/{P2}/anchor-b/1a304ea0-f1ad"));
    assert!(crate::decisions::is_write_once_key(&key));
    assert!(crate::session::links::is_reserved_key(&key));
    assert_eq!(child_link_key("short", "anchor-b", "s-1"), None);
    assert_eq!(child_link_key(P2, "../x", "s-1"), None);
    for id in ["", "../x", "a/b", ".hidden", "a b"] {
        assert_eq!(child_link_key(P2, "anchor-b", id), None, "{id:?}");
    }
}

#[test]
fn pointer_key_validation_names_each_failure() {
    assert_eq!(
        parse_pointer_key(&format!("{P2}/anchor-b")),
        Ok((P2.to_string(), "anchor-b".to_string()))
    );
    assert_eq!(parse_pointer_key("anchor-b"), Err(reasons::KEY_SHAPE));
    assert_eq!(
        parse_pointer_key(&format!("{P2}/anchor-b/extra")),
        Err(reasons::KEY_SHAPE)
    );
    assert_eq!(
        parse_pointer_key("0123456789ABCDEF/anchor-b"),
        Err(reasons::KEY_PREFIX)
    );
    assert_eq!(
        parse_pointer_key(&format!("{P2}/-bad")),
        Err(reasons::KEY_NAME)
    );
    assert_eq!(
        parse_pointer_key(&format!("{P2}/anchor\u{7}b")),
        Err(reasons::KEY_CONTROL)
    );
    let long = "a".repeat(MAX_NAME_BYTES + 1);
    assert_eq!(
        parse_pointer_key(&format!("{P2}/{long}")),
        Err(reasons::KEY_NAME)
    );
}

#[test]
fn pointer_body_validation_names_each_failure() {
    let ok = br#"{"v":1,"holder_session_id":"sid","machine":"m1","at":"2026-12-01T00:00:00Z"}"#;
    assert_eq!(parse_pointer_body(ok).unwrap().machine, "m1");
    assert_eq!(parse_pointer_body(b"not json"), Err(reasons::BODY_JSON));
    assert_eq!(parse_pointer_body(b"{}"), Err(reasons::BODY_JSON));
    let v2 = br#"{"v":2,"holder_session_id":"sid","machine":"m1","at":"x"}"#;
    assert_eq!(parse_pointer_body(v2), Err(reasons::BODY_VERSION));
    let ctl = br#"{"v":1,"holder_session_id":"sid","machine":"m\u0007","at":"x"}"#;
    assert_eq!(parse_pointer_body(ctl), Err(reasons::BODY_FIELD));
    let empty = br#"{"v":1,"holder_session_id":"","machine":"m","at":"x"}"#;
    assert_eq!(parse_pointer_body(empty), Err(reasons::BODY_FIELD));
    let mut big = ok.to_vec();
    big.extend(std::iter::repeat_n(b' ', MAX_POINTER_BYTES));
    assert_eq!(parse_pointer_body(&big), Err(reasons::BODY_SIZE));
}

#[test]
fn holds_body_validation_names_each_failure() {
    let ok = br#"{"v":1,"holder_session_id":"sid","at":"2026-12-01T00:00:00Z"}"#;
    assert_eq!(parse_holds_body(ok).unwrap().holder_session_id, "sid");
    assert_eq!(parse_holds_body(b"{}"), Err(reasons::HOLDS_BODY));
    let v2 = br#"{"v":2,"holder_session_id":"sid","at":"x"}"#;
    assert_eq!(parse_holds_body(v2), Err(reasons::BODY_VERSION));
    let empty = br#"{"v":1,"holder_session_id":"","at":"x"}"#;
    assert_eq!(parse_holds_body(empty), Err(reasons::BODY_FIELD));
    let mut big = ok.to_vec();
    big.extend(std::iter::repeat_n(b' ', MAX_POINTER_BYTES));
    assert_eq!(parse_holds_body(&big), Err(reasons::BODY_SIZE));
    assert_eq!(holds_root("p", "a"), "p/a/ctx/koto/holds/");
}

#[test]
fn waits_are_shown_in_seconds_when_whole() {
    use std::time::Duration;
    assert_eq!(shown_wait(Duration::from_secs(3)), "3 s");
    assert_eq!(shown_wait(Duration::from_millis(250)), "250 ms");
}

#[test]
fn shown_escapes_control_characters_and_cuts() {
    assert_eq!(shown("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
    assert_eq!(shown(&"x".repeat(1000)).len(), MAX_POINTER_FIELD);
}

#[test]
fn a_close_marker_counts_only_for_the_session_it_names() {
    let body = |v: u32, id: &str| {
        serde_json::to_vec(&ClosedBody {
            v,
            anchor_session_id: id.to_string(),
            machine: "m".to_string(),
            at: "2026-01-01T00:00:00.000Z".to_string(),
        })
        .unwrap()
    };
    assert!(closes_session(&body(1, "s1"), "s1"));
    assert!(!closes_session(&body(1, "s1"), "s2"));
    assert!(!closes_session(&body(2, "s1"), "s1"));
    assert!(!closes_session(b"not json", "s1"));
    let mut big = body(1, "s1");
    big.resize(MAX_CLOSED_BYTES + 1, b' ');
    assert!(!closes_session(&big, "s1"));
    assert_eq!(
        closed_key("0123456789abcdef", "anchor-a"),
        "0123456789abcdef/anchor-a/ctx/koto/closed"
    );
}

// ===== The local children pointer =====

mod local_pointer {
    use super::*;
    use crate::engine::types::StateFileHeader;
    use crate::session::local::LocalBackend;
    use crate::session::SessionBackend;

    fn store() -> (tempfile::TempDir, LocalBackend) {
        let tmp = tempfile::TempDir::new().unwrap();
        let local = LocalBackend::with_base_dir(tmp.path().join("sessions"));
        (tmp, local)
    }

    fn anchor(local: &LocalBackend, name: &str, parent: Option<&str>) -> String {
        let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "workflow": name,
            "template_hash": "abc",
            "created_at": "2026-01-01T00:00:00Z",
            "kind": "anchor",
        }))
        .unwrap();
        header.session_id = crate::engine::types::generate_session_id();
        local.create(name).unwrap();
        crate::engine::persistence::append_header(&local.state_path(name), &header).unwrap();
        let mut e = started("created", parent, None);
        if let EventPayload::AnchorStarted(s) = &mut e.payload {
            s.dispatched_by = parent.map(str::to_string);
        }
        local
            .append_event(name, &e.payload, "2026-12-01T00:00:00.000Z")
            .unwrap();
        header.session_id
    }

    fn pointer_path(local: &LocalBackend, parent: &str, child: &str) -> std::path::PathBuf {
        let own = local_store_prefix(local).unwrap();
        local
            .ctx_path(parent)
            .join(format!("{DISPATCHED_AREA}/{own}/{child}"))
    }

    #[test]
    fn local_children_pointer_is_written_into_the_parents_context() {
        let (_tmp, local) = store();
        anchor(&local, "parent", None);
        let sid = anchor(&local, "child", Some("parent"));
        let backend = Backend::Local(local);
        let Backend::Local(local) = &backend else {
            unreachable!()
        };
        let own = local_store_prefix(local).unwrap();
        let key = pointer_key(&own, "parent", &own, "child").unwrap();
        assert_eq!(
            try_write_pointer(&backend, "child"),
            PointerWrite::Written { key: key.clone() }
        );
        let bytes = std::fs::read(pointer_path(local, "parent", "child")).unwrap();
        let body = parse_pointer_body(&bytes).unwrap();
        assert_eq!(body.holder_session_id, sid);

        assert_eq!(
            try_write_pointer(&backend, "child"),
            PointerWrite::Present { key }
        );
        assert_eq!(
            std::fs::read(pointer_path(local, "parent", "child")).unwrap(),
            bytes
        );
    }

    #[test]
    fn local_children_pointer_with_no_dispatcher_writes_nothing() {
        let (_tmp, local) = store();
        anchor(&local, "alone", None);
        let backend = Backend::Local(local);
        assert_eq!(
            try_write_pointer(&backend, "alone"),
            PointerWrite::NoDispatcher
        );
        let Backend::Local(local) = &backend else {
            unreachable!()
        };
        assert!(!local
            .ctx_path("alone")
            .join("koto")
            .join("dispatched")
            .exists());
    }

    #[test]
    fn local_children_pointer_to_a_dispatcher_not_on_this_host_fails() {
        let (_tmp, local) = store();
        anchor(&local, "child", Some("elsewhere"));
        let backend = Backend::Local(local);
        assert!(matches!(
            try_write_pointer(&backend, "child"),
            PointerWrite::Failed { key: Some(_), .. }
        ));
    }
}
