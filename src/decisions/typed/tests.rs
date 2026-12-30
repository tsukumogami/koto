use super::*;
use serde_json::json;

const SID: &str = "harness-1";
const IDENTITY: &str = "0f3c00000000000a/000000000001";
const OTHER: &str = "77aa00000000000b/000000000001";
const AT: &str = "2026-12-03T12:00:00.000Z";

fn at() -> SystemTime {
    crate::engine::wake::parse_rfc3339_millis(AT).unwrap()
}

/// A minute after the turn started.
fn now() -> SystemTime {
    at() + Duration::from_secs(60)
}

/// Raised before the turn.
fn asked() -> Option<SystemTime> {
    Some(at() - Duration::from_secs(600))
}

/// A user entry of turn `pid` at turn index `index`, with `labels` merged.
fn entry(pid: &str, index: u64, text: &str, labels: Value) -> Value {
    let mut e = json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": SID,
        "promptId": pid,
        "turnPromptId": pid,
        "turnPosition": {"promptIndex": index, "turnIndex": index},
        "timestamp": AT,
        "message": {"role": "user", "content": text},
    });
    for (k, v) in labels.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn typed_labels() -> Value {
    json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed"})
}

fn typed(pid: &str, index: u64, text: &str) -> Value {
    entry(pid, index, text, typed_labels())
}

/// The labels of a message a hosting program states a person sent.
fn stated_labels() -> Value {
    json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "sdk"})
}

/// A tool result inside turn `pid`: no origin labels.
fn tool_result(pid: &str) -> Value {
    json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": SID,
        "promptId": pid,
        "timestamp": AT,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
    })
}

/// An assistant entry in the session's own conversation saying `text`.
fn said(text: &str) -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "sessionId": SID,
        "timestamp": AT,
        "message": {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "..."},
            {"type": "text", "text": text},
        ]},
    })
}

/// The message putting the question to the person, by its header.
fn asks() -> Value {
    said(&format!(
        "One question waits on you, {}: defer part 3?",
        crate::decisions::prompt::tag(IDENTITY)
    ))
}

/// A record holding `rows` under a fresh projects root.
fn root_with(rows: &[Value]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("-proj");
    std::fs::create_dir_all(&project).unwrap();
    let body: String = rows.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(project.join(format!("{SID}.jsonl")), body).unwrap();
    dir
}

fn check(rows: &[Value], turn: &str, text_digest: &str) -> Result<Found, Check> {
    let root = root_with(rows);
    let pointer = Pointer {
        harness: SID.to_string(),
        turn: turn.to_string(),
    };
    verify(
        Some(root.path()),
        Some(SID),
        None,
        &pointer,
        text_digest,
        IDENTITY,
        asked(),
        now(),
    )
}

const REPLY: &str = "yes, defer part 3 and keep the issue open naming it";

fn brief_then(rows: Vec<Value>) -> Vec<Value> {
    let mut all = vec![typed("P1", 1, "the dispatch brief"), asks()];
    all.extend(rows);
    all
}

#[test]
fn a_typed_later_turn_passes_and_returns_its_text() {
    let rows = brief_then(vec![typed("P2", 2, REPLY), tool_result("P2")]);
    let found = check(&rows, "P2", &digest(REPLY)).unwrap();
    assert_eq!(found.text, REPLY);
    assert_eq!(found.at, AT);
}

#[test]
fn the_opening_turn_is_refused() {
    let rows = vec![typed("P1", 1, REPLY)];
    assert_eq!(check(&rows, "P1", &digest(REPLY)), Err(Check::Opening));
}

#[test]
fn a_turn_with_no_position_is_refused_as_opening() {
    let mut e = typed("P2", 2, REPLY);
    e.as_object_mut().unwrap().remove("turnPosition");
    let rows = brief_then(vec![e]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::Opening));
}

#[test]
fn turns_no_person_typed_are_refused() {
    for labels in [
        json!({"turnOrigin": "task_notification", "origin": {"kind": "task-notification"}, "promptSource": "system"}),
        json!({"turnOrigin": "scheduled", "origin": {"kind": "scheduled"}}),
        json!({"turnOrigin": "peer", "origin": {"kind": "peer"}}),
        json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "system"}),
        json!({"turnOrigin": "human", "origin": {"kind": "coordinator"}, "promptSource": "typed"}),
        json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed", "isMeta": true}),
        json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed", "rowSource": "hook"}),
    ] {
        let rows = brief_then(vec![entry("P2", 2, REPLY, labels.clone())]);
        assert_eq!(
            check(&rows, "P2", &digest(REPLY)),
            Err(Check::NotTyped),
            "{labels}"
        );
    }
}

#[test]
fn a_turn_its_host_states_a_person_sent_passes() {
    let rows = brief_then(vec![entry("P2", 2, REPLY, stated_labels())]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)).unwrap().text, REPLY);
}

/// A hosted turn needs every part of the statement, and a label koto refuses
/// wins over it.
#[test]
fn a_hosted_turn_without_the_whole_statement_is_refused() {
    let with = |key: &str, value: Value| {
        let mut labels = stated_labels();
        labels[key] = value;
        labels
    };
    let mut no_origin = stated_labels();
    no_origin.as_object_mut().unwrap().remove("origin");
    let mut no_turn = stated_labels();
    no_turn.as_object_mut().unwrap().remove("turnOrigin");
    for labels in [
        no_origin,
        no_turn,
        with("origin", Value::Null),
        with("origin", json!("human")),
        with("origin", json!({})),
        with("origin", json!({"kind": null})),
        with("origin", json!({"kind": "peer"})),
        with("turnOrigin", Value::Null),
        with("turnOrigin", json!("peer")),
        with("turnOrigin", json!("scheduled")),
        with("turnOrigin", json!("task_notification")),
        with("turnOrigin", json!("system")),
        with("isMeta", json!(true)),
        with("hookText", json!(true)),
        with("rowSource", json!("hook")),
    ] {
        let rows = brief_then(vec![entry("P2", 2, REPLY, labels.clone())]);
        assert_eq!(
            check(&rows, "P2", &digest(REPLY)),
            Err(Check::NotTyped),
            "{labels}"
        );
    }
}

/// The statement stands in for the typed label and for nothing else.
#[test]
fn a_stated_turn_passes_the_same_checks_as_a_typed_one() {
    let stated = |pid: &str, index: u64| entry(pid, index, REPLY, stated_labels());
    let check = |rows: &[Value], turn: &str| check(rows, turn, &digest(REPLY));

    assert_eq!(check(&[stated("P1", 1)], "P1"), Err(Check::Opening));
    let mut copy = stated("P2", 2);
    copy["promptId"] = json!("COPY");
    assert_eq!(check(&brief_then(vec![copy]), "P2"), Err(Check::Opening));
    let later = vec![stated("P2", 2), typed("P3", 3, "something else")];
    assert_eq!(check(&brief_then(later), "P2"), Err(Check::Latest));
    let twice = vec![stated("P2", 2), typed("P2", 2, REPLY)];
    assert_eq!(check(&brief_then(twice), "P2"), Err(Check::Shape));
    let hook = entry("P2", 2, "hook says", json!({"rowSource": "hook"}));
    let with_hook = vec![stated("P2", 2), hook];
    assert_eq!(check(&brief_then(with_hook), "P2"), Err(Check::NotTyped));
    let mut aside = stated("P2", 2);
    aside["isSidechain"] = json!(true);
    assert_eq!(check(&brief_then(vec![aside]), "P2"), Err(Check::Sidechain));
}

#[test]
fn a_host_states_a_turn_only_in_the_commands_own_record() {
    let rows = brief_then(vec![
        entry("P2", 2, REPLY, stated_labels()),
        tool_result("P2"),
        typed("P3", 3, REPLY),
    ]);
    let root = root_with(&rows);
    let pointer = |turn: &str| Pointer::parse(&format!("{SID}/{turn}")).unwrap();
    let stated = |observed, turn| stated(Some(root.path()), observed, &pointer(turn));
    assert!(stated(Some(SID), "P2"));
    assert!(!stated(Some(SID), "P3"), "labelled typed");
    assert!(!stated(Some(SID), "P9"), "not in the record");
    assert!(!stated(Some("other"), "P2"));
    assert!(!stated(None, "P2"));
    assert!(!super::stated(None, Some(SID), &pointer("P2")));
}

#[test]
fn a_turn_with_no_labels_is_refused() {
    let rows = brief_then(vec![tool_result("P2")]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::NotTyped));
}

#[test]
fn a_hook_row_inside_a_typed_turn_is_refused() {
    let hook = entry("P2", 2, "hook says", json!({"rowSource": "hook"}));
    let rows = brief_then(vec![typed("P2", 2, REPLY), hook]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::NotTyped));
}

#[test]
fn only_the_latest_turn_is_cited() {
    let rows = brief_then(vec![
        typed("P2", 2, REPLY),
        typed("P3", 3, "something else"),
    ]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::Latest));
}

#[test]
fn a_digest_of_other_words_is_refused() {
    let rows = brief_then(vec![typed("P2", 2, REPLY)]);
    assert_eq!(
        check(&rows, "P2", &digest("no, keep part 3")),
        Err(Check::Digest)
    );
}

#[test]
fn a_sidechain_turn_is_refused() {
    let mut e = typed("P2", 2, REPLY);
    e["isSidechain"] = json!(true);
    let rows = brief_then(vec![e]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::Sidechain));
}

#[test]
fn an_unknown_turn_is_refused() {
    let rows = brief_then(vec![typed("P2", 2, REPLY)]);
    assert_eq!(check(&rows, "P9", &digest(REPLY)), Err(Check::Turn));
}

#[test]
fn a_turn_too_old_or_from_before_the_question_is_refused() {
    let rows = brief_then(vec![typed("P2", 2, REPLY)]);
    let root = root_with(&rows);
    let pointer = Pointer::parse(&format!("{SID}/P2")).unwrap();
    let late = at() + TURN_WINDOW + Duration::from_secs(1);
    assert_eq!(
        verify(
            Some(root.path()),
            Some(SID),
            None,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            asked(),
            late
        ),
        Err(Check::Window)
    );
    let ahead = at() - CLOCK_SKEW - Duration::from_secs(1);
    assert_eq!(
        verify(
            Some(root.path()),
            Some(SID),
            None,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            asked(),
            ahead
        ),
        Err(Check::Window)
    );
    let after = Some(at() + Duration::from_secs(1));
    assert_eq!(
        verify(
            Some(root.path()),
            Some(SID),
            None,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            after,
            now()
        ),
        Err(Check::Time)
    );
}

#[test]
fn another_harness_session_is_refused() {
    let rows = brief_then(vec![typed("P2", 2, REPLY)]);
    let root = root_with(&rows);
    let pointer = Pointer::parse(&format!("{SID}/P2")).unwrap();
    let run = |observed: Option<&str>, recorded: Option<&str>| {
        verify(
            Some(root.path()),
            observed,
            recorded,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            asked(),
            now(),
        )
    };
    assert_eq!(run(Some("other"), None), Err(Check::Session));
    assert_eq!(run(None, None), Err(Check::Session));
    assert_eq!(run(Some(SID), Some("other")), Err(Check::Session));
    assert!(run(Some(SID), Some(SID)).is_ok());
}

#[test]
fn a_restated_copy_of_a_turn_is_refused() {
    let mut e = typed("P2", 2, REPLY);
    e["turnPromptId"] = json!("P2");
    e["promptId"] = json!("COPY");
    let rows = brief_then(vec![e]);
    assert_eq!(check(&rows, "P2", &digest(REPLY)), Err(Check::Opening));
}

#[test]
fn text_items_are_joined_and_whitespace_normalizes() {
    let e = json!({"message": {"content": [
        {"type": "text", "text": "first"},
        {"type": "image"},
        {"type": "text", "text": "second"},
    ]}});
    assert_eq!(entry_text(&e).as_deref(), Some("first\nsecond"));
    assert_eq!(normalized("  a\n\tb  c "), "a b c");
}

#[test]
fn pointers_parse() {
    assert!(Pointer::parse("h/t").is_ok());
    assert!(Pointer::parse("h/t/1").is_err());
    assert!(Pointer::parse("h").is_err());
    assert!(Pointer::parse("h/t x").is_err());
}

#[test]
fn a_reader_without_the_typed_field_parses_the_prompt() {
    // A koto from before typed answers parses the prompt object with no
    // `typed` field and drops it. It parses, but what it then reads is not
    // verified: the seal and the signature both cover the field
    // (tests/decisions_typed_answer_test.rs and attest/tests.rs).
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct OlderPrompt {
        harness: String,
        call: String,
        position: u32,
        mark: super::super::decider::Sourced,
    }
    let pointer = Pointer::parse(&format!("{SID}/P2")).unwrap();
    let stored = pointer.verified(&Found {
        at: AT.to_string(),
        text: REPLY.to_string(),
        replied: String::new(),
        hosted: false,
    });
    let v = serde_json::to_value(&stored).unwrap();
    assert_eq!(v["typed"]["text"], REPLY);
    assert_eq!(v["typed"]["digest"], digest(REPLY));
    let older: OlderPrompt = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(older.call, "P2");
    assert_eq!(older.position, 1);
    assert_eq!(older.mark.value, super::super::prompt::VERIFIED);
    let back: super::super::prompt::Prompt = serde_json::from_value(v).unwrap();
    assert_eq!(back, stored);
}

fn named_by(message: Value, identity: &str) -> Result<Found, Check> {
    let rows = vec![
        typed("P1", 1, "the dispatch brief"),
        message,
        typed("P2", 2, REPLY),
    ];
    let root = root_with(&rows);
    let pointer = Pointer::parse(&format!("{SID}/P2")).unwrap();
    verify(
        Some(root.path()),
        Some(SID),
        None,
        &pointer,
        &digest(REPLY),
        identity,
        asked(),
        now(),
    )
}

#[test]
fn the_message_replied_to_must_name_the_question() {
    let header = crate::decisions::prompt::tag(IDENTITY);
    // By its header, at the end of a sentence, or by its identity.
    assert!(named_by(said(&format!("Waiting on {header}.")), IDENTITY).is_ok());
    assert!(named_by(said(&format!("({IDENTITY}) defer it?")), IDENTITY).is_ok());
    // A message naming nothing, or another question only.
    assert_eq!(
        named_by(said("Defer part 3?"), IDENTITY),
        Err(Check::Unnamed)
    );
    let other = crate::decisions::prompt::tag(OTHER);
    assert_eq!(
        named_by(said(&format!("Waiting on {other}.")), IDENTITY),
        Err(Check::Unnamed)
    );
    // The header running into more id characters isn't the header.
    assert_eq!(
        named_by(said(&format!("{header}0 defer?")), IDENTITY),
        Err(Check::Unnamed)
    );
    assert_eq!(
        named_by(said(&format!("x{IDENTITY}9")), IDENTITY),
        Err(Check::Unnamed)
    );
}

#[test]
fn one_message_naming_two_questions_lets_one_reply_answer_both() {
    let both = said(&format!(
        "Two questions wait on you: {} and {}.",
        crate::decisions::prompt::tag(IDENTITY),
        crate::decisions::prompt::tag(OTHER)
    ));
    assert!(named_by(both.clone(), IDENTITY).is_ok());
    assert!(named_by(both, OTHER).is_ok());
}

#[test]
fn only_the_message_right_before_the_turn_counts() {
    // The question named in an earlier message, then a tool round and a
    // later message that names nothing: the reply answers the later one.
    let rows = vec![
        typed("P1", 1, "the dispatch brief"),
        asks(),
        tool_result("P1"),
        said("Done with the tests."),
        typed("P2", 2, REPLY),
    ];
    let root = root_with(&rows);
    let pointer = Pointer::parse(&format!("{SID}/P2")).unwrap();
    assert_eq!(
        verify(
            Some(root.path()),
            Some(SID),
            None,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            asked(),
            now()
        ),
        Err(Check::Unnamed)
    );
    // A subagent's message naming it doesn't count either.
    let mut side = asks();
    side["isSidechain"] = json!(true);
    let rows = vec![
        typed("P1", 1, "the dispatch brief"),
        side,
        typed("P2", 2, REPLY),
    ];
    let root = root_with(&rows);
    assert_eq!(
        verify(
            Some(root.path()),
            Some(SID),
            None,
            &pointer,
            &digest(REPLY),
            IDENTITY,
            asked(),
            now()
        ),
        Err(Check::Unnamed)
    );
    // A harness row between the message and the reply doesn't move it.
    let meta = entry("P1", 1, "caveat", json!({"isMeta": true}));
    assert!(check(
        &[
            typed("P1", 1, "the dispatch brief"),
            asks(),
            meta,
            typed("P2", 2, REPLY)
        ],
        "P2",
        &digest(REPLY)
    )
    .is_ok());
}

#[test]
fn secret_shapes_are_found() {
    assert!(holds_secret(&format!("use ghp_{}", "a".repeat(24))));
    assert!(holds_secret("-----BEGIN OPENSSH PRIVATE KEY-----"));
    assert!(holds_secret("AKIAABCDEFGHIJKLMNOP"));
    assert!(!holds_secret(REPLY));
}

#[test]
fn an_option_is_offered_only_as_whole_words_in_any_case() {
    assert!(offers("Defer it or keep it?", "Defer it"));
    assert!(offers("should we DEFER IT?", "defer it"));
    assert!(offers("(Postgres)", "Postgres"));
    assert!(!offers("Defer items or keep them?", "Defer it"));
    assert!(!offers("Postgresql or SQLite?", "Postgres"));
    assert!(!offers("Should part 3 wait?", "Defer it"));
    assert!(!offers("anything", "  "));
}
