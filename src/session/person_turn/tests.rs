use super::*;
use serde_json::{json, Value};

const SID: &str = "0a6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e";
const AT: &str = "2026-12-03T12:00:00.000Z";
const SENTINEL: &str = "SENTINEL-7f3e9b1c-person-turn";

fn at() -> SystemTime {
    crate::engine::wake::parse_rfc3339_millis(AT).unwrap()
}

/// A minute after the input.
fn now() -> SystemTime {
    at() + Duration::from_secs(60)
}

/// A person's typed input, with `labels` merged over it (a `null` removes
/// the key).
fn typed_with(labels: Value) -> Value {
    let mut e = json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": SID,
        "timestamp": AT,
        "turnOrigin": "human",
        "origin": {"kind": "human"},
        "promptSource": "typed",
        "promptId": "p1",
        "message": {"role": "user", "content": format!("set it {SENTINEL}")},
    });
    for (k, v) in labels.as_object().unwrap() {
        if v.is_null() {
            e.as_object_mut().unwrap().remove(k);
        } else {
            e[k] = v.clone();
        }
    }
    e
}

fn typed() -> Value {
    typed_with(json!({}))
}

fn tool_result() -> Value {
    json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": SID,
        "timestamp": AT,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": SENTINEL},
        ]},
    })
}

fn said() -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "sessionId": SID,
        "timestamp": AT,
        "message": {"role": "assistant", "content": [{"type": "text", "text": SENTINEL}]},
    })
}

/// A label-free turn companion, as a skill's expanded text is written.
fn companion() -> Value {
    json!({
        "type": "user",
        "isSidechain": false,
        "isMeta": true,
        "turnCompanion": true,
        "sessionId": SID,
        "timestamp": AT,
        "message": {"role": "user", "content": [{"type": "text", "text": SENTINEL}]},
    })
}

fn queued(origin: Value, meta: bool) -> Value {
    let mut a = json!({
        "type": "queued_command",
        "commandMode": "prompt",
        "prompt": SENTINEL,
        "origin": origin,
        "timestamp": AT,
    });
    if meta {
        a["isMeta"] = json!(true);
    }
    json!({
        "type": "attachment",
        "isSidechain": false,
        "sessionId": SID,
        "timestamp": AT,
        "attachment": a,
    })
}

fn task_notification() -> Value {
    typed_with(json!({
        "turnOrigin": "task_notification",
        "origin": {"kind": "task-notification"},
        "promptSource": "system",
        "rowSource": "recorded",
    }))
}

fn self_wake() -> Value {
    typed_with(json!({
        "turnOrigin": "scheduled",
        "origin": null,
        "promptSource": "system",
        "isMeta": true,
        "wakeupSource": "schedule_wakeup",
    }))
}

fn lines(entries: &[Value]) -> String {
    entries.iter().map(|e| format!("{e}\n")).collect()
}

/// A projects root holding `content` as the transcript of `SID`.
fn root_with(content: &[u8]) -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("-home-person-project");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{SID}.jsonl")), content).unwrap();
    tmp
}

fn check_at(content: &[u8], when: SystemTime) -> Result<(), Refusal> {
    let tmp = root_with(content);
    latest_input_is_person(Some(tmp.path()), SID, when)
}

fn check(entries: &[Value]) -> Result<(), Refusal> {
    check_at(lines(entries).as_bytes(), now())
}

#[test]
fn person_turn_accepts_each_person_shape() {
    assert_eq!(check(&[typed()]), Ok(()));
    for source in ["typed", "queued", "suggestion_accepted"] {
        let e = typed_with(json!({ "promptSource": source }));
        assert_eq!(check(&[e]), Ok(()), "{source}");
    }
    // Turn origin and prompt source absent, or null.
    assert_eq!(
        check(&[typed_with(
            json!({"turnOrigin": null, "promptSource": null})
        )]),
        Ok(())
    );
    let mut nulls = typed();
    nulls["turnOrigin"] = Value::Null;
    nulls["promptSource"] = Value::Null;
    assert_eq!(check(&[nulls]), Ok(()));
    // What follows inside the turn isn't an input.
    assert_eq!(
        check(&[typed(), said(), tool_result(), companion(), said()]),
        Ok(())
    );
    // A person typing while a turn runs, entered as a queued command.
    assert_eq!(
        check(&[task_notification(), queued(json!({"kind": "human"}), false)]),
        Ok(())
    );
    // Exactly 600 seconds old still counts; a little ahead of the clock too.
    let content = lines(&[typed()]);
    assert_eq!(
        check_at(content.as_bytes(), at() + Duration::from_secs(600)),
        Ok(())
    );
    assert_eq!(
        check_at(content.as_bytes(), at() - Duration::from_secs(30)),
        Ok(())
    );
}

#[test]
fn person_turn_refuses_whatever_no_person_typed() {
    let cases: Vec<(&str, Vec<Value>, Refusal)> = vec![
        (
            "task notification",
            vec![typed(), task_notification()],
            Refusal::NotPerson,
        ),
        (
            "peer message mid-turn",
            vec![
                typed(),
                said(),
                queued(json!({"kind": "peer", "body": SENTINEL}), true),
            ],
            Refusal::Meta,
        ),
        (
            "peer message mid-turn, not meta",
            vec![
                typed(),
                queued(json!({"kind": "peer", "body": SENTINEL}), false),
            ],
            Refusal::NotPerson,
        ),
        (
            "task notification mid-turn",
            vec![
                typed(),
                queued(
                    json!({"kind": "task-notification", "producer": "session-task"}),
                    false,
                ),
            ],
            Refusal::NotPerson,
        ),
        (
            "queued command with no origin",
            vec![typed(), queued(Value::Null, false)],
            Refusal::NotPerson,
        ),
        ("self-wake", vec![typed(), self_wake()], Refusal::Meta),
        (
            "wake-up source on a person-shaped line",
            vec![typed_with(json!({"wakeupSource": "schedule_wakeup"}))],
            Refusal::NotPerson,
        ),
        (
            "peer turn",
            vec![typed_with(
                json!({"turnOrigin": "peer", "origin": {"kind": "peer"}, "promptSource": "system"}),
            )],
            Refusal::NotPerson,
        ),
        (
            "unknown origin kind",
            vec![typed_with(json!({"origin": {"kind": "coordinator"}}))],
            Refusal::NotPerson,
        ),
        (
            "unknown turn origin",
            vec![typed_with(json!({"turnOrigin": "nested_session"}))],
            Refusal::NotPerson,
        ),
        (
            "unknown prompt source",
            vec![typed_with(json!({"promptSource": "cli_argument"}))],
            Refusal::NotPerson,
        ),
        (
            "origin with no kind",
            vec![typed_with(json!({"origin": {}}))],
            Refusal::NotPerson,
        ),
        (
            "origin not an object",
            vec![typed_with(json!({"origin": "human"}))],
            Refusal::NotPerson,
        ),
        (
            "turn origin human, no origin",
            vec![typed_with(json!({"origin": null}))],
            Refusal::NotPerson,
        ),
        (
            "local command output",
            vec![
                typed(),
                json!({"type": "user", "isSidechain": false, "sessionId": SID,
                       "timestamp": AT, "rowSource": "local",
                       "message": {"role": "user", "content": SENTINEL}}),
            ],
            Refusal::NotPerson,
        ),
        (
            "sidechain",
            vec![typed_with(json!({"isSidechain": true}))],
            Refusal::Sidechain,
        ),
        (
            "no sidechain flag",
            vec![typed_with(json!({"isSidechain": null}))],
            Refusal::Sidechain,
        ),
        (
            "meta",
            vec![typed_with(json!({"isMeta": true}))],
            Refusal::Meta,
        ),
        (
            "compact replay",
            vec![typed_with(
                json!({"isCompactSummary": true, "isVisibleInTranscriptOnly": true}),
            )],
            Refusal::Compact,
        ),
        (
            "another session id",
            vec![typed_with(
                json!({"sessionId": "1b6f2c1e-0433-4c4b-9d2e-5f0a1b2c3d4e"}),
            )],
            Refusal::Session,
        ),
        (
            "no session id",
            vec![typed_with(json!({"sessionId": null}))],
            Refusal::Session,
        ),
        (
            "no time",
            vec![typed_with(json!({"timestamp": null}))],
            Refusal::Time,
        ),
        (
            "bad time",
            vec![typed_with(json!({"timestamp": "yesterday"}))],
            Refusal::Time,
        ),
        (
            "no input at all",
            vec![said(), tool_result()],
            Refusal::NoInput,
        ),
    ];
    for (what, entries, want) in cases {
        assert_eq!(check(&entries), Err(want), "{what}");
    }
}

#[test]
fn person_turn_refuses_a_stale_or_future_input() {
    let content = lines(&[typed()]);
    assert_eq!(
        check_at(content.as_bytes(), at() + Duration::from_secs(601)),
        Err(Refusal::Stale)
    );
    assert_eq!(
        check_at(content.as_bytes(), at() - Duration::from_secs(61)),
        Err(Refusal::Time)
    );
}

#[test]
fn person_turn_refuses_a_transcript_it_cant_trust() {
    // No root, no transcript, two transcripts.
    assert_eq!(
        latest_input_is_person(None, SID, now()),
        Err(Refusal::Record)
    );
    let empty = tempfile::TempDir::new().unwrap();
    assert_eq!(
        latest_input_is_person(Some(empty.path()), SID, now()),
        Err(Refusal::Record)
    );
    let two = root_with(lines(&[typed()]).as_bytes());
    let other = two.path().join("-another-project");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join(format!("{SID}.jsonl")), lines(&[typed()])).unwrap();
    assert_eq!(
        latest_input_is_person(Some(two.path()), SID, now()),
        Err(Refusal::Record)
    );

    // A complete line that isn't a JSON object with a string type.
    for bad in [
        "not json\n",
        "[1,2]\n",
        "{\"type\":5}\n",
        "{\"no_type\":true}\n",
        "\n",
    ] {
        let content = format!("{}{bad}", lines(&[typed()]));
        assert_eq!(
            check_at(content.as_bytes(), now()),
            Err(Refusal::Format),
            "{bad:?}"
        );
    }

    // A trailing unterminated fragment is ignored, not parsed.
    let content = format!(
        "{}{{\"type\":\"user\",\"origin\":{{\"kind\":\"peer\"",
        lines(&[typed()])
    );
    assert_eq!(check_at(content.as_bytes(), now()), Ok(()));
}

#[test]
fn person_turn_reads_at_most_eight_mib() {
    let last = format!("{}\n", typed());
    let filler_line = |len: usize| {
        // An assistant line padded to `len` bytes, newline included.
        let base = json!({"type": "assistant", "isSidechain": false, "pad": ""}).to_string();
        let pad = len - base.len() - 1;
        let v = json!({"type": "assistant", "isSidechain": false, "pad": "x".repeat(pad)});
        format!("{v}\n")
    };
    let max = MAX_TRANSCRIPT_BYTES as usize;
    let exact = format!("{}{last}", filler_line(max - last.len()));
    assert_eq!(exact.len(), max);
    assert_eq!(check_at(exact.as_bytes(), now()), Ok(()));
    let over = format!("{}{last}", filler_line(max - last.len() + 1));
    assert_eq!(over.len(), max + 1);
    assert_eq!(check_at(over.as_bytes(), now()), Err(Refusal::TooLarge));
}

#[test]
fn person_turn_refusals_name_the_check_never_transcript_text() {
    let cases: [Vec<Value>; 4] = [
        vec![typed(), task_notification()],
        vec![
            typed(),
            queued(json!({"kind": "peer", "body": SENTINEL}), false),
        ],
        vec![typed_with(json!({"promptSource": SENTINEL}))],
        vec![typed_with(json!({"origin": {"kind": SENTINEL}}))],
    ];
    for entries in cases {
        let refusal = check(&entries).unwrap_err();
        let message = refusal.message();
        assert!(!message.contains(SENTINEL), "{message}");
        assert!(message.contains(refusal.name()), "{message}");
    }
}
