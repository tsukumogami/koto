//! The session store's layout names, pinned as literals.
//!
//! docs/STABILITY.md's "Session store read surface" section promises these
//! names to every reader of the store. Each is defined once, in
//! koto-session-reader, and koto's writer imports it; this test names them
//! through the crate a dependent names and compares each with the literal
//! older readers were built against, so a rename fails here instead of
//! silently orphaning them. Nothing here touches a session store.

use koto_session_reader::chain::{
    ContinuedBySince, DispatchedByLink, LinkKind, LinkRecord, Pointer, PointerArea,
    CONTINUED_BY_AREA, CONTINUED_BY_SINCE, DISPATCHED_AREA, LINKS_AREA,
};
use koto_session_reader::decisions::marker::{SupersedeMarker, SUPERSEDED_BY_KEY};
use koto_session_reader::engine::leg_pointer::POINTER_FILENAME;
use koto_session_reader::engine::persistence::superseded_by_in_log;
use koto_session_reader::engine::types::{Event, EventPayload};
use koto_session_reader::session::state_file_name;
use koto_session_reader::source::{
    CONTEXT_KEY_EVENTS, CTX_DIR, STAGING_PREFIX, STORE_LAYOUT_MARKER, STORE_LAYOUT_VERSION,
};

const SECTION: &str = "docs/STABILITY.md \"Session store read surface\"";
const CHAIN: &str = "docs/STABILITY.md \"Reading a succession chain and a session's reports\"";

#[test]
fn the_state_file_name_is_pinned() {
    assert_eq!(
        state_file_name("x"),
        "koto-x.state.jsonl",
        "the state file name is promised by {SECTION}"
    );
}

#[test]
fn the_staging_prefix_is_pinned() {
    assert_eq!(
        STAGING_PREFIX, ".koto-staging-",
        "the staging prefix is promised by {SECTION}"
    );
    assert_eq!(
        koto::session::anchor::STAGING_PREFIX,
        ".koto-staging-",
        "koto's writer must stage under the prefix promised by {SECTION}"
    );
}

#[test]
fn the_context_directory_is_pinned() {
    assert_eq!(
        CTX_DIR, "ctx",
        "the context directory is promised by {SECTION}"
    );
}

#[test]
fn the_leg_pointer_file_name_is_pinned() {
    assert_eq!(
        POINTER_FILENAME, "request-leg.toml",
        "the leg pointer file name is promised by {SECTION}"
    );
}

#[test]
fn the_layout_marker_is_pinned() {
    assert_eq!(
        STORE_LAYOUT_MARKER, ".koto-store-layout",
        "the layout marker name is promised by {SECTION}"
    );
    assert_eq!(
        STORE_LAYOUT_VERSION, 1,
        "the store layout version is promised by {SECTION}"
    );
}

#[test]
fn the_context_key_events_are_pinned() {
    assert_eq!(
        CONTEXT_KEY_EVENTS,
        [
            "transitioned",
            "context_added",
            "context_removed",
            "context_cleared",
        ],
        "the events that set or supersede a context key are promised by {SECTION}"
    );
}

/// One log line of each key-setting type, parsed as a reader parses a state
/// log. Parsed rather than built field by field, since payloads may gain
/// fields additively.
#[test]
fn each_context_key_event_parses_to_its_variant() {
    let lines = [
        r#"{"seq":1,"timestamp":"2026-05-24T00:00:00Z","type":"transitioned","payload":{"from":"a","to":"b","condition_type":"auto","context_assignments":{"k":"v"}}}"#,
        r#"{"seq":2,"timestamp":"2026-05-24T00:00:00Z","type":"context_added","payload":{"key":"k","hash":"00","size":0}}"#,
        r#"{"seq":3,"timestamp":"2026-05-24T00:00:00Z","type":"context_removed","payload":{"key":"k"}}"#,
        r#"{"seq":4,"timestamp":"2026-05-24T00:00:00Z","type":"context_cleared","payload":{"state":"b","keys":["k"],"entry_seq":1}}"#,
    ];
    for (literal, line) in CONTEXT_KEY_EVENTS.iter().zip(lines) {
        let event: Event = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("a {literal} line must parse ({SECTION}): {e}"));
        let variant_matches = match *literal {
            "transitioned" => matches!(event.payload, EventPayload::Transitioned { .. }),
            "context_added" => matches!(event.payload, EventPayload::ContextAdded { .. }),
            "context_removed" => matches!(event.payload, EventPayload::ContextRemoved { .. }),
            "context_cleared" => matches!(event.payload, EventPayload::ContextCleared { .. }),
            other => panic!("{other} is not one of the events promised by {SECTION}"),
        };
        assert!(
            variant_matches,
            "a {literal} line must parse to its own variant, as promised by {SECTION}"
        );
        assert_eq!(
            event.payload.type_name(),
            *literal,
            "the {literal} variant's type name is promised by {SECTION}"
        );
    }
}

#[test]
fn the_link_and_pointer_areas_are_pinned() {
    assert_eq!(LINKS_AREA, "koto/links", "promised by {CHAIN}");
    assert_eq!(
        LinkKind::Continues.as_str(),
        "continues",
        "promised by {CHAIN}"
    );
    assert_eq!(
        LinkKind::DispatchedBy.as_str(),
        "dispatched-by",
        "promised by {CHAIN}"
    );
    assert_eq!(
        SUPERSEDED_BY_KEY, "koto/superseded-by",
        "promised by {CHAIN}"
    );
    assert_eq!(
        CONTINUED_BY_AREA, "koto/continued-by",
        "promised by {CHAIN}"
    );
    assert_eq!(DISPATCHED_AREA, "koto/dispatched", "promised by {CHAIN}");
    assert_eq!(
        CONTINUED_BY_SINCE, ".continued-by-since",
        "promised by {CHAIN}"
    );
    assert_eq!(
        PointerArea::Holds.key(),
        "koto/holds",
        "promised by {SECTION}"
    );
    assert_eq!(
        PointerArea::ContinuedBy.key(),
        "koto/continued-by",
        "promised by {CHAIN}"
    );
    assert_eq!(
        PointerArea::Dispatched.key(),
        "koto/dispatched",
        "promised by {CHAIN}"
    );
}

#[test]
fn koto_writes_the_continued_by_area_the_reader_reads() {
    // The cloud backend's writer keeps its own copy of the prefix, with
    // the trailing slash a bucket key needs.
    assert_eq!(
        koto::session::continues_bucket::CONTINUED_BY,
        format!("{CONTINUED_BY_AREA}/"),
        "koto's writer must record under the area promised by {CHAIN}"
    );
}

/// The bodies the chain and reports reads parse, as literals an older
/// writer could have written. Extra fields are ignored.
#[test]
fn each_chain_record_body_parses() {
    let link = LinkRecord::parse(
        br#"{"v":1,"session":"p","session_id":"id-p","at":"2026-05-24T00:00:00Z","extra":0}"#,
    )
    .unwrap_or_else(|| panic!("a continues link body must parse ({CHAIN})"));
    assert_eq!(
        (link.v, link.peer.as_str(), link.peer_session_id.as_deref()),
        (1, "p", Some("id-p"))
    );

    let by = DispatchedByLink::parse(
        br#"{"v":1,"session":"m","session_id":"id-m","at":"2026-05-24T00:00:00Z","via":"init"}"#,
    )
    .unwrap_or_else(|| panic!("a dispatched-by link body must parse ({CHAIN})"));
    assert_eq!(
        (
            by.peer.as_str(),
            by.session_id.as_deref(),
            by.via.as_deref()
        ),
        ("m", Some("id-m"), Some("init"))
    );

    let pointer = Pointer::parse(
        "s",
        br#"{"v":1,"holder_session_id":"id-s","at":"2026-05-24T00:00:00Z"}"#,
    )
    .unwrap_or_else(|| panic!("a pointer body must parse ({CHAIN})"));
    assert_eq!(pointer.holder_session_id, "id-s");

    let marker = SupersedeMarker::parse(
        br#"{"v":1,"successor":{"name":"s","id":"id-s"},"actor":{},"time":"2026-05-24T00:00:00Z","decisions_through":null}"#,
    )
    .unwrap_or_else(|e| panic!("a superseded-by marker must parse ({CHAIN}): {e}"));
    assert_eq!(
        (marker.successor.name.as_str(), marker.successor.id.as_str()),
        ("s", "id-s")
    );

    let log = concat!(
        r#"{"schema_version":1,"workflow":"p","template_hash":"00","created_at":"2026-05-24T00:00:00Z"}"#,
        "\n",
        r#"{"seq":1,"timestamp":"2026-05-24T00:00:00Z","type":"session_superseded","payload":{"by":"s","by_session_id":"id-s","actor":{},"at":"2026-05-24T00:00:00Z","replaced":true}}"#,
        "\n",
    );
    let fence = superseded_by_in_log(log)
        .unwrap_or_else(|| panic!("a session_superseded fence must parse ({CHAIN})"));
    assert_eq!(
        (
            fence.by.as_str(),
            fence.by_session_id.as_str(),
            fence.replaced
        ),
        ("s", "id-s", true)
    );

    let since = ContinuedBySince::parse(br#"{"v":1,"at":"2026-05-24T00:00:00Z"}"#)
        .unwrap_or_else(|| panic!("the continued-by stamp must parse ({CHAIN})"));
    assert_eq!(since.at, "2026-05-24T00:00:00Z");
    assert_eq!(
        ContinuedBySince::parse(br#"{"v":2,"at":"2026-05-24T00:00:00Z"}"#),
        None,
        "a stamp at another version isn't this one ({CHAIN})"
    );
}
