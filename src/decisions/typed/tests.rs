use super::*;
use serde_json::json;

const SID: &str = "harness-1";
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
        asked(),
        now(),
    )
}

const REPLY: &str = "yes, defer part 3 and keep the issue open naming it";

fn brief_then(rows: Vec<Value>) -> Vec<Value> {
    let mut all = vec![typed("P1", 1, "the dispatch brief")];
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
fn a_reader_without_the_typed_field_reads_the_prompt_unchanged() {
    // A koto from before typed answers parses the prompt object with no
    // `typed` field: the extra field is ignored, so it reads the answer as
    // a verified person answer, as it reads a prompt pick.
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
