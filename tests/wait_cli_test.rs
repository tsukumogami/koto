//! `koto wait set`, `clear` and `show` on one session (PLAN-declared-waits
//! step 1): a declared wait is recorded on the session's own log, reads as
//! armed by its task signal, and ends as `activity` at the session's next
//! evidence without koto writing anything to say so.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A commit sha the checks item names.
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// Two states: `work` takes `verdict`, goes back to `work` on `again` and
/// to the terminal `done` on `finish`.
const DEFINITION: &str = r#"---
name: wf
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      verdict:
        type: enum
        values: [again, finish]
        required: true
    transitions:
      - target: work
        when:
          verdict: again
      - target: done
        when:
          verdict: finish
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

fn items(task: &str) -> String {
    format!(
        r#"[{{"kind":"checks","ref":"{SHA}","checks":["build"],"signal":{{"kind":"task","id":"{task}"}}}}]"#
    )
}

fn koto(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_HOME", dir.join("koto-home"));
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    cmd
}

fn state_file(dir: &Path) -> PathBuf {
    dir.join("sessions").join("wf").join("koto-wf.state.jsonl")
}

fn lines(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(state_file(dir))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn of_type<'a>(lines: &'a [Value], ty: &str) -> Vec<&'a Value> {
    lines.iter().filter(|l| l["type"] == ty).collect()
}

/// A temp dir holding the session `wf`, created from [`DEFINITION`].
fn session() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    koto(dir.path())
        .args(["init", "wf", "--from-stdin"])
        .write_stdin(DEFINITION)
        .assert()
        .success();
    dir
}

/// Run koto, require `code`, and parse stdout as one JSON object.
fn run(dir: &Path, args: &[&str], code: i32) -> Value {
    let out = koto(dir).args(args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "koto {args:?}: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "koto {args:?} printed no JSON ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn show(dir: &Path) -> Value {
    run(dir, &["wait", "show", "wf", "--format", "v1"], 0)
}

fn set(dir: &Path, task: &str) -> Value {
    run(dir, &["wait", "set", "wf", "--items", &items(task)], 0)
}

fn evidence(dir: &Path) {
    run(
        dir,
        &["next", "wf", "--with-data", r#"{"verdict":"again"}"#],
        0,
    );
}

#[test]
fn a_session_with_no_wait_reads_none_declared() {
    let dir = session();
    let r = show(dir.path());
    assert_eq!(r["v"], 1);
    assert_eq!(r["session"], "wf");
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "none-declared");
    assert!(r["wait"].is_null());
}

#[test]
fn a_declared_wait_reads_armed_by_its_task_signal() {
    let dir = session();
    let before = lines(dir.path());
    set(dir.path(), "b7");
    let r = show(dir.path());
    assert_eq!(r["armed"], true);
    assert_eq!(r["reason"], "task");
    let wait = &r["wait"];
    assert_eq!(wait["source"], "declared");
    assert!(wait["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(wait["recorded_at"]
        .as_str()
        .is_some_and(|t| t.contains('T')));
    assert!(wait["ended_at"].is_null());
    assert!(wait["ended_reason"].is_null());
    let listed = wait["items"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["kind"], "checks");
    assert_eq!(listed[0]["ref"], SHA);
    assert_eq!(listed[0]["checks"], serde_json::json!(["build"]));
    assert_eq!(listed[0]["met"], "unknown");
    assert_eq!(
        listed[0]["signal"],
        serde_json::json!({"kind": "task", "id": "b7"})
    );

    let after = lines(dir.path());
    assert_eq!(after.len(), before.len() + 1, "one new line");
    assert_eq!(of_type(&after, "wait_recorded").len(), 1);
    assert!(of_type(&after, "wait_ended").is_empty());
    assert_eq!(after[0]["schema_version"], before[0]["schema_version"]);
}

#[test]
fn items_from_a_file_read_the_same_as_inline_items() {
    let inline = session();
    set(inline.path(), "b7");
    let from_file = session();
    let file = from_file.path().join("items.json");
    std::fs::write(&file, items("b7")).unwrap();
    let arg = format!("@{}", file.display());
    run(from_file.path(), &["wait", "set", "wf", "--items", &arg], 0);

    // The wait's id and time differ by run; everything else is the same.
    let strip = |mut v: Value| {
        v["wait"]["id"] = Value::Null;
        v["wait"]["recorded_at"] = Value::Null;
        v
    };
    assert_eq!(strip(show(inline.path())), strip(show(from_file.path())));
}

#[test]
fn reads_and_a_look_only_tick_leave_the_wait_in_effect() {
    let dir = session();
    set(dir.path(), "b7");
    show(dir.path());
    show(dir.path());
    run(dir.path(), &["next", "wf"], 0);
    let r = show(dir.path());
    assert_eq!(r["armed"], true);
    assert_eq!(r["reason"], "task");
    assert!(r["wait"]["ended_reason"].is_null());
}

#[test]
fn the_next_evidence_ends_the_wait_as_activity_with_no_write_of_its_own() {
    let dir = session();
    let declared = set(dir.path(), "b7");
    let before = lines(dir.path());
    evidence(dir.path());
    let r = show(dir.path());
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "none-declared");
    let wait = &r["wait"];
    assert_eq!(wait["ended_reason"], "activity");
    let after = lines(dir.path());
    let submitted = of_type(&after[before.len()..], "evidence_submitted");
    assert_eq!(submitted.len(), 1);
    assert_eq!(wait["ended_at"], submitted[0]["timestamp"]);
    assert_eq!(wait["id"], declared["wait"]["id"]);
    assert_eq!(wait["source"], declared["wait"]["source"]);
    assert_eq!(wait["items"], declared["wait"]["items"]);
    assert!(of_type(&after, "wait_ended").is_empty());
}

#[test]
fn clear_ends_the_wait_in_effect_as_cleared() {
    let dir = session();
    let declared = set(dir.path(), "b7");
    let printed = run(dir.path(), &["wait", "clear", "wf"], 0);
    let r = show(dir.path());
    assert_eq!(printed, r);
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "none-declared");
    assert_eq!(r["wait"]["ended_reason"], "cleared");
    let after = lines(dir.path());
    let ended = of_type(&after, "wait_ended");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["payload"]["wait_id"], declared["wait"]["id"]);
    assert_eq!(ended[0]["payload"]["reason"], "cleared");
}

#[test]
fn clear_with_no_wait_in_effect_changes_nothing() {
    // Never declared.
    let dir = session();
    let before = (show(dir.path()), lines(dir.path()));
    let printed = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(printed, before.0);
    assert_eq!(lines(dir.path()), before.1);

    // Declared, then ended by the session's evidence.
    set(dir.path(), "b7");
    evidence(dir.path());
    let before = (show(dir.path()), lines(dir.path()));
    let printed = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(printed, before.0);
    assert_eq!(lines(dir.path()), before.1);

    // Declared, then cleared: a second clear adds nothing.
    set(dir.path(), "b7");
    run(dir.path(), &["wait", "clear", "wf"], 0);
    let before = (show(dir.path()), lines(dir.path()));
    let printed = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(printed, before.0);
    assert_eq!(lines(dir.path()), before.1);
}

#[test]
fn a_second_set_replaces_the_wait_in_effect() {
    let dir = session();
    let first = set(dir.path(), "b7");
    set(dir.path(), "b8");
    let r = show(dir.path());
    assert_ne!(r["wait"]["id"], first["wait"]["id"]);
    assert_eq!(r["armed"], true);
    assert!(r["wait"]["ended_reason"].is_null());
    assert_eq!(r["wait"]["items"][0]["signal"]["id"], "b8");

    let after = lines(dir.path());
    let replaced = after
        .iter()
        .position(|l| {
            l["type"] == "wait_ended"
                && l["payload"]["wait_id"] == first["wait"]["id"]
                && l["payload"]["reason"] == "replaced"
        })
        .expect("the first wait ends as replaced");
    let second = after
        .iter()
        .position(|l| l["type"] == "wait_recorded" && l["payload"]["wait_id"] == r["wait"]["id"])
        .expect("the second wait is recorded");
    assert!(
        replaced < second,
        "replaced is written before the new record"
    );
}

#[test]
fn set_and_clear_are_not_activity() {
    let dir = session();
    set(dir.path(), "b7");
    run(dir.path(), &["wait", "clear", "wf"], 0);
    set(dir.path(), "b8");
    let r = show(dir.path());
    assert_eq!(r["armed"], true, "a wait declared after a clear: {r}");

    set(dir.path(), "b9");
    let r = show(dir.path());
    assert_eq!(r["armed"], true, "a wait declared by a replace: {r}");
    assert_eq!(r["reason"], "task");

    evidence(dir.path());
    assert_eq!(show(dir.path())["armed"], false);
}

#[test]
fn show_for_an_unknown_session_prints_the_error_object() {
    let dir = session();
    let r = run(dir.path(), &["wait", "show", "nope", "--format", "v1"], 1);
    assert_eq!(r["v"], 1);
    assert_eq!(r["error"]["code"], "unknown_session");
    assert!(r["error"]["message"].as_str().is_some());
    assert!(r.get("armed").is_none());
    assert!(r.get("wait").is_none());
}

#[test]
fn set_refuses_items_that_are_not_a_list_of_wait_items() {
    let dir = session();
    let before = lines(dir.path());
    for bad in ["[]", "{}", "not json", r#"[{"kind":"teleport"}]"#] {
        let r = run(dir.path(), &["wait", "set", "wf", "--items", bad], 2);
        assert_eq!(r["error"]["code"], "invalid_items", "{bad}");
    }
    assert_eq!(lines(dir.path()), before);
}

/// The step's check, end to end on one session.
#[test]
fn the_whole_sequence_reads_as_the_step_says() {
    let dir = session();
    let r = show(dir.path());
    assert_eq!(
        (r["armed"].clone(), r["reason"].clone()),
        (false.into(), "none-declared".into())
    );

    set(dir.path(), "b7");
    let r = show(dir.path());
    assert_eq!(r["armed"], true);
    assert_eq!(r["reason"], "task");
    assert_eq!(r["wait"]["items"][0]["met"], "unknown");
    assert!(r["wait"]["ended_reason"].is_null());

    evidence(dir.path());
    let r = show(dir.path());
    assert_eq!(r["armed"], false);
    assert_eq!(r["wait"]["ended_reason"], "activity");

    let first = set(dir.path(), "b7");
    assert_eq!(show(dir.path())["armed"], true);
    let second = set(dir.path(), "b8");
    assert_eq!(show(dir.path())["armed"], true);
    run(dir.path(), &["wait", "clear", "wf"], 0);
    let r = show(dir.path());
    assert_eq!(r["wait"]["ended_reason"], "cleared");
    assert_eq!(r["wait"]["id"], second["wait"]["id"]);

    let ends: Vec<(Value, Value)> = of_type(&lines(dir.path()), "wait_ended")
        .into_iter()
        .map(|l| {
            (
                l["payload"]["wait_id"].clone(),
                l["payload"]["reason"].clone(),
            )
        })
        .collect();
    assert_eq!(
        ends,
        vec![
            (first["wait"]["id"].clone(), "replaced".into()),
            (second["wait"]["id"].clone(), "cleared".into()),
        ]
    );
}
