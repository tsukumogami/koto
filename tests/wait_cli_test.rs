//! `koto wait set`, `clear` and `show` on one session (PLAN-declared-waits
//! step 1): a declared wait is recorded on the session's own log, reads as
//! armed by its task signal, and ends as `activity` at the session's next
//! evidence without koto writing anything to say so.
//!
//! Step 2: a wait recorded with `KOTO_ANCHOR` set carries the harness
//! session's id, is found from that id through the pointer on the root
//! anchor, and leaves a flag file the hook's `koto wait touch` ends it by.
//!
//! Step 3: `set` accepts each item kind with a well-formed target and
//! refuses the rest before writing anything, and the read computes `met`
//! for `session`, `need` and `time` items and gives every armed reason.
//!
//! Step 4: the read lists the session's open typed needs, each marked
//! blocking while the wait in effect names it, binds a dialog's
//! `[need <identity>]` tag to its blocking need, and reads a session cleaned
//! up after the wait was recorded as met, `note: "gone"`.
//!
//! Host-attested waits (koto#1028): `set --ended-by-host <program>` records
//! `activity_hook: host` and `ended_by`, reads armed with its needs
//! blocking, still ends at the session's next evidence, and is refused with
//! nothing written under `KOTO_ANCHOR` or with a malformed program name.
//!
//! Items nothing will end (koto#1031): `set` refuses one with
//! `item_needs_signal` and nothing written, or gives it the signal of the
//! wake program the session's root anchor records; a stop only that program
//! would end reads `watcher-off` while it's off.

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
    for name in [
        "KOTO_ANCHOR",
        "CLAUDE_CODE_SESSION_ID",
        "KOTO_AGENT_ID",
        "KOTO_RUN_MODE",
        "KOTO_AUTHORITY",
    ] {
        cmd.env_remove(name);
    }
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

// ---------------------------------------------------------------------
// Step 2: lookup by harness session id, the pointer, the flag and touch
// ---------------------------------------------------------------------

/// The flag and stamp directory under the test's koto home.
fn waits_dir(dir: &Path) -> PathBuf {
    dir.join("koto-home").join("waits")
}

/// Open the root anchor for harness session `h`.
fn open_anchor(dir: &Path, h: &str) {
    koto(dir)
        .args([
            "session",
            "anchor",
            "open",
            "--harness-session",
            h,
            "--source",
            "startup",
        ])
        .assert()
        .success();
}

/// `wait set wf` with `KOTO_ANCHOR` set to `anchor`.
fn set_under(dir: &Path, anchor: &str, task: &str) -> Value {
    let out = koto(dir)
        .env("KOTO_ANCHOR", anchor)
        .args(["wait", "set", "wf", "--items", &items(task)])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn show_harness(dir: &Path, h: &str, code: i32) -> Value {
    run(
        dir,
        &["wait", "show", "--harness-session", h, "--format", "v1"],
        code,
    )
}

/// Run `touch`, require exit 0 and empty stdout.
fn touch(dir: &Path, h: &str) {
    let out = koto(dir)
        .args(["wait", "touch", "--harness-session", h])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "touch printed {:?}", out.stdout);
}

fn pointer(dir: &Path, anchor: &str) -> std::process::Output {
    koto(dir)
        .args(["context", "get", anchor, "koto/wait/pointer"])
        .output()
        .unwrap()
}

/// Overwrite the pointer on `anchor-<h>` as a broken store would leave it.
fn plant_pointer(dir: &Path, h: &str, body: &str) {
    let path = dir
        .join("sessions")
        .join(format!("anchor-{h}"))
        .join("ctx")
        .join("koto")
        .join("wait")
        .join("pointer");
    assert!(path.is_file(), "the pointer lives at {}", path.display());
    std::fs::write(path, body).unwrap();
}

fn assert_refusal(r: &Value, code: &str) {
    assert_eq!(r["v"], 1);
    assert_eq!(r["error"]["code"], code, "{r}");
    for field in ["armed", "reason", "wait"] {
        assert!(r.get(field).is_none(), "{field} in a refusal: {r}");
    }
}

#[test]
fn a_wait_recorded_under_an_anchor_is_found_by_its_harness_id() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    let by_name = show(dir.path());
    assert_eq!(by_name["wait"]["harness_session"], "h1");
    let by_id = show_harness(dir.path(), "h1", 0);
    for field in ["session", "armed", "reason"] {
        assert_eq!(by_id[field], by_name[field], "{field}");
    }
    assert_eq!(by_id["wait"]["id"], by_name["wait"]["id"]);
}

#[test]
fn a_successor_anchor_writes_the_pointer_on_the_root() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let r = set_under(dir.path(), "anchor-h1-s2", "b7");
    assert_eq!(r["wait"]["harness_session"], "h1");
    let out = pointer(dir.path(), "anchor-h1");
    assert!(out.status.success());
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(p["session"], "wf");
    let seq = p["seq"].as_u64().unwrap();
    let recorded = of_type(&lines(dir.path()), "wait_recorded")[0]["seq"].clone();
    assert_eq!(recorded, seq);
    assert!(!pointer(dir.path(), "anchor-h1-s2").status.success());
    assert_eq!(
        show_harness(dir.path(), "h1", 0)["wait"]["id"],
        r["wait"]["id"]
    );
}

#[test]
fn the_flag_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    let flag = waits_dir(dir.path()).join("h1");
    assert!(std::fs::symlink_metadata(&flag).unwrap().is_file());
    assert_eq!(mode(&flag), 0o600);
    assert_eq!(mode(&waits_dir(dir.path())), 0o700);
}

#[test]
fn a_planted_symlink_at_the_flag_is_not_written_through() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    std::fs::create_dir_all(waits_dir(dir.path())).unwrap();
    let target = dir.path().join("target");
    std::fs::write(&target, b"keep me").unwrap();
    std::os::unix::fs::symlink(&target, waits_dir(dir.path()).join("h1")).unwrap();
    set_under(dir.path(), "anchor-h1", "b7");
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
}

#[test]
fn a_pointer_that_does_not_match_its_record_is_store_unreadable() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");

    // A record whose harness_session is not h1.
    open_anchor(dir.path(), "h9");
    let other = set_under(dir.path(), "anchor-h9", "b8");
    let seq9 = lines(dir.path())
        .iter()
        .find(|l| l["type"] == "wait_recorded" && l["payload"]["wait_id"] == other["wait"]["id"])
        .unwrap()["seq"]
        .as_u64()
        .unwrap();
    plant_pointer(
        dir.path(),
        "h1",
        &format!(r#"{{"v":1,"session":"wf","seq":{seq9}}}"#),
    );
    let out = koto(dir.path())
        .args(["wait", "show", "--harness-session", "h1", "--format", "v1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.trim().lines().count(), 1, "one object: {text}");
    let r: Value = serde_json::from_str(text.trim()).unwrap();
    assert_refusal(&r, "store_unreadable");

    // A sequence holding no wait record.
    plant_pointer(dir.path(), "h1", r#"{"v":1,"session":"wf","seq":1}"#);
    assert_refusal(&show_harness(dir.path(), "h1", 3), "store_unreadable");
}

#[test]
fn an_anchor_with_no_pointer_reads_none_declared() {
    let dir = session();
    open_anchor(dir.path(), "h2");
    let r = show_harness(dir.path(), "h2", 0);
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "none-declared");
    assert!(r["wait"].is_null());
}

#[test]
fn a_harness_id_with_no_anchor_is_no_anchor() {
    let dir = session();
    let r = show_harness(dir.path(), "nobody", 1);
    assert_refusal(&r, "no_anchor");
    assert!(r["error"]["message"].as_str().unwrap().contains("nobody"));
}

#[test]
fn a_malformed_harness_id_is_no_anchor_and_creates_nothing() {
    let dir = session();
    assert_refusal(&show_harness(dir.path(), "bad/id", 1), "no_anchor");
    assert!(!waits_dir(dir.path()).exists());
}

#[test]
fn show_by_an_unknown_name_is_still_unknown_session() {
    let dir = session();
    assert_refusal(
        &run(
            dir.path(),
            &["wait", "show", "no-such-session", "--format", "v1"],
            1,
        ),
        "unknown_session",
    );
}

#[test]
fn an_anchor_id_failing_the_pattern_records_the_wait_and_nothing_else() {
    for bad in ["x".repeat(129), "a.b".to_string()] {
        let dir = session();
        open_anchor(dir.path(), "h1");
        let r = set_under(dir.path(), &format!("anchor-{bad}"), "b7");
        assert_eq!(show(dir.path())["wait"]["id"], r["wait"]["id"]);
        assert!(r["wait"]["harness_session"].is_null());
        assert!(!pointer(dir.path(), "anchor-h1").status.success());
        assert!(
            !waits_dir(dir.path()).exists()
                || std::fs::read_dir(waits_dir(dir.path()))
                    .unwrap()
                    .next()
                    .is_none()
        );
    }
}

#[test]
fn touch_ends_the_wait_as_activity_and_removes_the_flag() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    let flag = waits_dir(dir.path()).join("h1");
    assert!(flag.exists());
    touch(dir.path(), "h1");
    assert!(!flag.exists());
    let r = show(dir.path());
    assert_eq!(r["armed"], false);
    assert_eq!(r["wait"]["ended_reason"], "activity");
    assert!(r["wait"]["ended_at"].is_string());
    let ends = of_type(&lines(dir.path()), "wait_ended").len();
    assert_eq!(ends, 1);

    // Again, with the wait already ended: no second end.
    touch(dir.path(), "h1");
    assert_eq!(of_type(&lines(dir.path()), "wait_ended").len(), ends);
}

#[test]
fn touch_leaves_a_wait_from_another_harness_session_standing() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    open_anchor(dir.path(), "h9");
    set_under(dir.path(), "anchor-h1", "b7");
    set_under(dir.path(), "anchor-h9", "b8");
    let seq9 = of_type(&lines(dir.path()), "wait_recorded")[1]["seq"]
        .as_u64()
        .unwrap();
    plant_pointer(
        dir.path(),
        "h1",
        &format!(r#"{{"v":1,"session":"wf","seq":{seq9}}}"#),
    );
    std::fs::write(waits_dir(dir.path()).join("h1"), b"").unwrap();
    touch(dir.path(), "h1");
    let r = show(dir.path());
    assert!(r["wait"]["ended_at"].is_null(), "{r}");
    assert!(!waits_dir(dir.path()).join("h1").exists());
}

#[test]
fn touch_removes_the_flag_when_the_session_cannot_be_read() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    std::fs::write(state_file(dir.path()), b"not a log\n").unwrap();
    touch(dir.path(), "h1");
    assert!(!waits_dir(dir.path()).join("h1").exists());
}

/// Rewrite `anchor-<h>`'s header to record a cloud store, so this local
/// process's writes to it are refused as a store mismatch.
fn move_anchor_to_cloud(dir: &Path, h: &str) {
    let path = dir
        .join("sessions")
        .join(format!("anchor-{h}"))
        .join(format!("koto-anchor-{h}.state.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(first).unwrap();
    header["origin"]["store"] = serde_json::json!({"kind": "cloud", "base": "/h", "bucket": "b"});
    std::fs::write(&path, format!("{header}\n{rest}")).unwrap();
}

#[test]
fn touch_refused_by_the_store_guard_still_removes_the_flag() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    let flag = waits_dir(dir.path()).join("h1");
    assert!(flag.exists());
    move_anchor_to_cloud(dir.path(), "h1");
    let out = koto(dir.path())
        .env_remove("KOTO_SESSION_BACKEND")
        .args(["wait", "touch", "--harness-session", "h1"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("store_mismatch"));
    assert!(!flag.exists(), "a refused touch left its flag");
    // The refusal wrote nothing: the wait stands.
    assert!(show(dir.path())["wait"]["ended_at"].is_null());
}

#[test]
fn touch_with_a_malformed_id_changes_nothing() {
    let dir = session();
    let home = dir.path().join("koto-home");
    let listing = |p: &Path| -> Vec<PathBuf> { walkdir(p) };
    let before = listing(&home);
    touch(dir.path(), "bad/id");
    assert_eq!(listing(&home), before);
}

fn walkdir(p: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(p) {
        for e in entries.flatten() {
            out.push(e.path());
            out.extend(walkdir(&e.path()));
        }
    }
    out.sort();
    out
}

#[test]
fn clear_removes_the_flag() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    set_under(dir.path(), "anchor-h1", "b7");
    run(dir.path(), &["wait", "clear", "wf"], 0);
    assert!(!waits_dir(dir.path()).join("h1").exists());
}

#[test]
fn the_hook_stamp_sets_activity_hook() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let r = set_under(dir.path(), "anchor-h1", "b7");
    assert_eq!(r["wait"]["activity_hook"], "unseen");

    let stamp = waits_dir(dir.path()).join("h1.hook");
    std::fs::write(&stamp, b"").unwrap();
    let r = set_under(dir.path(), "anchor-h1", "b8");
    assert_eq!(show(dir.path())["wait"]["activity_hook"], "seen");
    assert_eq!(r["wait"]["activity_hook"], "seen");

    // No KOTO_ANCHOR: unseen whatever stamps exist.
    assert_eq!(set(dir.path(), "b9")["wait"]["activity_hook"], "unseen");

    // A stale stamp.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    std::fs::File::options()
        .write(true)
        .open(&stamp)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(
        set_under(dir.path(), "anchor-h1", "b10")["wait"]["activity_hook"],
        "unseen"
    );
}

#[test]
fn a_replace_under_the_same_harness_moves_the_pointer() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let first = set_under(dir.path(), "anchor-h1", "b7");
    let second = set_under(dir.path(), "anchor-h1", "b8");
    let log = lines(dir.path());
    let ended = of_type(&log, "wait_ended");
    assert_eq!(ended[0]["payload"]["wait_id"], first["wait"]["id"]);
    assert_eq!(ended[0]["payload"]["reason"], "replaced");
    assert_eq!(
        show_harness(dir.path(), "h1", 0)["wait"]["id"],
        second["wait"]["id"]
    );
    assert!(waits_dir(dir.path()).join("h1").exists());
}

/// Step 2's check, end to end.
#[test]
fn the_harness_walkthrough_reads_as_the_step_says() {
    let dir = session();
    open_anchor(dir.path(), "demo-1");
    let r = set_under(dir.path(), "anchor-demo-1", "b7");
    let by_id = show_harness(dir.path(), "demo-1", 0);
    assert_eq!(by_id["wait"]["id"], r["wait"]["id"]);
    assert_eq!(by_id["armed"], true);
    assert_eq!(by_id["reason"], "task");
    touch(dir.path(), "demo-1");
    assert!(!waits_dir(dir.path()).join("demo-1").exists());
    assert_eq!(show(dir.path())["wait"]["ended_reason"], "activity");
    assert_refusal(&show_harness(dir.path(), "nobody", 1), "no_anchor");
}

// Step 3: every item kind accepted or refused as the PRD says, and the read
// computes `met` and the armed reason
// -------------------------------------------------------------------------

/// Create another session `name` from [`DEFINITION`] next to `wf`.
fn init(dir: &Path, name: &str) {
    koto(dir)
        .args(["init", name, "--from-stdin"])
        .write_stdin(DEFINITION)
        .assert()
        .success();
}

/// `wait set wf --items <items>`, requiring exit 0; the read it prints.
fn set_items(dir: &Path, items: &Value) -> Value {
    run(
        dir,
        &["wait", "set", "wf", "--items", &items.to_string()],
        0,
    )
}

/// `wait set wf --items <items>` refused with `invalid_items` and exit 2,
/// its message holding each of `says`; the state file unchanged. The
/// message.
fn refused(dir: &Path, items: &Value, says: &[&str]) -> String {
    let before = std::fs::read(state_file(dir)).unwrap();
    let r = run(
        dir,
        &["wait", "set", "wf", "--items", &items.to_string()],
        2,
    );
    assert_eq!(r["v"], 1, "{r}");
    assert_eq!(r["error"]["code"], "invalid_items", "{r}");
    let message = r["error"]["message"].as_str().unwrap().to_string();
    for s in says {
        assert!(message.contains(s), "{s:?} not in {message:?}");
    }
    assert_eq!(std::fs::read(state_file(dir)).unwrap(), before);
    message
}

fn refused_in_new_session(items: Value, says: &[&str]) -> String {
    let dir = session();
    refused(dir.path(), &items, says)
}

/// Raise a need in `name`, waiting on session `other`; its identity.
fn raise_need(dir: &Path, name: &str, other: &str) -> (String, String) {
    let recipient = format!("recipient=session:{other}");
    let out = koto(dir)
        .args([
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Which queue?",
            "--subject",
            "text=what about it?",
            "--subject",
            &recipient,
            "--by",
            "session",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "raise: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = v["id"].as_str().unwrap().to_string();
    let sid = v["decision"]["session"]["id"].as_str().unwrap();
    (format!("{sid}/{id}"), id)
}

/// The raiser `name` closes its need `id` with `outcome` (`withdrawn` or
/// `settled`).
fn close_need(dir: &Path, name: &str, id: &str, outcome: &str) {
    let evidence = format!("event:{name}:1");
    let mut args = vec![
        "decisions",
        "answer",
        name,
        id,
        "--in",
        name,
        "--outcome",
        outcome,
        "--by",
        "session",
    ];
    if outcome == "withdrawn" {
        args.extend_from_slice(&["--reason", "no longer needed"]);
    } else {
        args.extend_from_slice(&["--text", "settled", "--evidence", &evidence]);
    }
    let out = koto(dir).args(&args).output().unwrap();
    assert!(
        out.status.success(),
        "close: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn first_item(r: &Value) -> &Value {
    &r["wait"]["items"][0]
}

// Each kind accepted --------------------------------------------------------

#[test]
fn a_checks_item_is_accepted_and_reads_unknown() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"checks","ref":"https://github.com/o/r/pull/1",
            "checks":["build"],"signal":{"kind":"schedule"}}]),
    );
    assert_eq!(first_item(&r)["met"], "unknown");
    assert_eq!(r["reason"], "schedule");
}

#[test]
fn a_session_item_naming_a_live_session_is_accepted_and_arms_koto() {
    let dir = session();
    init(dir.path(), "other");
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"session","sessions":["other"]}]),
    );
    assert_eq!(first_item(&r)["met"], false);
    assert_eq!(r["armed"], true);
    assert_eq!(r["reason"], "koto");
}

#[test]
fn a_session_item_naming_a_terminal_session_is_accepted_and_met() {
    let dir = session();
    init(dir.path(), "other");
    run(
        dir.path(),
        &[
            "next",
            "other",
            "--with-data",
            r#"{"verdict":"finish"}"#,
            "--no-cleanup",
        ],
        0,
    );
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"session","sessions":["other"]}]),
    );
    assert_eq!(first_item(&r)["met"], true);
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "all-met");
}

#[test]
fn a_need_item_naming_an_open_need_of_this_session_is_met_only_once_settled() {
    let dir = session();
    init(dir.path(), "other");
    let (identity, id) = raise_need(dir.path(), "wf", "other");
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[identity]}]),
    );
    assert_eq!(first_item(&r)["met"], false);
    assert_eq!(r["reason"], "koto");
    assert_eq!(first_item(&show(dir.path()))["met"], false);
    close_need(dir.path(), "wf", &id, "settled");
    assert_eq!(first_item(&show(dir.path()))["met"], true);
}

#[test]
fn a_need_item_reads_met_once_withdrawn() {
    let dir = session();
    init(dir.path(), "other");
    let (identity, id) = raise_need(dir.path(), "wf", "other");
    set_items(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[identity]}]),
    );
    close_need(dir.path(), "wf", &id, "withdrawn");
    assert_eq!(first_item(&show(dir.path()))["met"], true);
}

#[test]
fn an_event_item_is_accepted_and_reads_unknown() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"event","event":"the release ships",
            "signal":{"kind":"schedule"}}]),
    );
    assert_eq!(first_item(&r)["met"], "unknown");
}

#[test]
fn a_time_item_in_the_past_is_accepted_and_met() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"time","at":"2000-01-01T00:00:00Z",
            "signal":{"kind":"schedule"}}]),
    );
    assert_eq!(first_item(&r)["met"], true);
    assert_eq!(r["reason"], "all-met");
    let s = show(dir.path());
    assert_eq!(first_item(&s)["met"], true);
    assert_eq!(s["reason"], "all-met");
}

#[test]
fn a_time_item_in_the_future_reads_unmet() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"time","at":"2999-01-01T00:00:00+02:00",
            "signal":{"kind":"schedule"}}]),
    );
    assert_eq!(first_item(&r)["met"], false);
}

#[test]
fn a_task_item_is_accepted_and_reads_unknown() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"task","task":"b7"}]),
    );
    assert_eq!(first_item(&r)["met"], "unknown");
    assert_eq!(r["reason"], "task");
}

#[test]
fn a_next_instruction_item_is_accepted_and_reads_unknown() {
    let dir = session();
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"next-instruction"}]),
    );
    assert_eq!(first_item(&r)["met"], "unknown");
    assert_eq!(r["reason"], "owner");
}

// Refusals --------------------------------------------------------------------

#[test]
fn an_unknown_kind_is_refused_naming_the_accepted_set() {
    refused_in_new_session(
        serde_json::json!([{"kind":"teleport"}]),
        &[
            "item 0",
            "teleport",
            "checks, session, need, event, time, task, next-instruction",
        ],
    );
}

#[test]
fn a_checks_item_without_ref_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"checks","checks":["build"]}]),
        &["item 0", "`ref`"],
    );
}

#[test]
fn a_checks_item_with_empty_checks_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e"},{"kind":"checks","ref":"abc","checks":[]}]),
        &["item 1", "`checks`"],
    );
}

#[test]
fn a_session_item_without_sessions_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"session"}]),
        &["item 0", "`sessions`"],
    );
}

#[test]
fn a_need_item_without_needs_is_refused() {
    refused_in_new_session(serde_json::json!([{"kind":"need"}]), &["item 0", "`needs`"]);
}

#[test]
fn an_event_item_without_event_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event"}]),
        &["item 0", "`event`"],
    );
}

#[test]
fn a_time_item_whose_at_is_not_rfc3339_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"time","at":"tomorrow"}]),
        &["item 0", "`at`", "RFC 3339"],
    );
}

#[test]
fn a_task_item_without_task_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"task","signal":{"kind":"task","id":"b7"}}]),
        &["item 0", "`task`"],
    );
}

#[test]
fn a_field_another_kind_takes_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e","ref":"abc"}]),
        &["item 0", "`ref`"],
    );
}

#[test]
fn next_instruction_with_another_item_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e"},{"kind":"next-instruction"}]),
        &["next-instruction"],
    );
}

#[test]
fn more_than_64_items_are_refused() {
    let items: Vec<Value> = (0..65)
        .map(|_| serde_json::json!({"kind":"event","event":"e"}))
        .collect();
    refused_in_new_session(Value::Array(items), &["64"]);
}

#[test]
fn an_event_over_200_characters_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e".repeat(201)}]),
        &["item 0", "`event`", "200"],
    );
}

#[test]
fn a_ref_over_2000_characters_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"checks","ref":"a".repeat(2001),"checks":["b"]}]),
        &["item 0", "`ref`", "2000"],
    );
}

#[test]
fn a_control_character_in_any_string_is_refused() {
    for (items, field) in [
        (
            serde_json::json!([{"kind":"event","event":"red \u{1b}[31m alert"}]),
            "`event`",
        ),
        (
            serde_json::json!([{"kind":"checks","ref":"abc","checks":["a\tb"]}]),
            "`checks[0]`",
        ),
        (
            serde_json::json!([{"kind":"task","task":"b7","signal":{"kind":"task","id":"x\u{7}"}}]),
            "`signal.id`",
        ),
    ] {
        let message = refused_in_new_session(items, &["item 0", field, "control character"]);
        assert!(!message.contains('\u{1b}'), "{message:?}");
    }
}

#[test]
fn a_ref_carrying_credentials_is_refused_without_echoing_them() {
    let message = refused_in_new_session(
        serde_json::json!([{"kind":"checks","ref":"https://alice:hunter2@github.com/o/r/pull/1","checks":["build"]}]),
        &["item 0", "`ref`", "credentials"],
    );
    assert!(!message.contains("hunter2"), "{message}");
    assert!(!message.contains("alice"), "{message}");
}

#[test]
fn an_unknown_signal_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e","signal":{"kind":"pager"}}]),
        &["item 0", "signal"],
    );
}

#[test]
fn a_task_signal_without_id_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e","signal":{"kind":"task"}}]),
        &["item 0", "`signal.id`"],
    );
}

#[test]
fn a_watcher_signal_without_name_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e","signal":{"kind":"watcher"}}]),
        &["item 0", "`signal.name`"],
    );
}

#[test]
fn a_schedule_signal_with_extra_fields_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"event","event":"e","signal":{"kind":"schedule","at":"x"}}]),
        &["item 0", "signal.at"],
    );
}

#[test]
fn a_session_that_does_not_exist_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"session","sessions":["nobody"]}]),
        &["item 0", "`sessions[0]`", "nobody"],
    );
}

#[test]
fn a_session_name_failing_the_name_rule_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"session","sessions":["../etc"]}]),
        &["item 0", "`sessions[0]`"],
    );
}

#[test]
fn a_need_that_cannot_be_resolved_is_refused() {
    refused_in_new_session(
        serde_json::json!([{"kind":"need","needs":["not-an-identity"]}]),
        &["item 0", "`needs[0]`"],
    );
    let dir = session();
    init(dir.path(), "other");
    let (identity, _) = raise_need(dir.path(), "wf", "other");
    let (sid, did) = identity.split_once('/').unwrap();
    let unknown = format!("{sid}/{}", "9".repeat(did.len()));
    refused(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[unknown]}]),
        &["item 0", "can't resolve"],
    );
}

#[test]
fn a_need_already_settled_is_refused() {
    let dir = session();
    init(dir.path(), "other");
    let (identity, id) = raise_need(dir.path(), "wf", "other");
    close_need(dir.path(), "wf", &id, "settled");
    refused(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[identity]}]),
        &["item 0", "already settled"],
    );
}

#[test]
fn a_need_already_withdrawn_is_refused() {
    let dir = session();
    init(dir.path(), "other");
    let (identity, id) = raise_need(dir.path(), "wf", "other");
    close_need(dir.path(), "wf", &id, "withdrawn");
    refused(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[identity]}]),
        &["item 0", "already withdrawn"],
    );
}

#[test]
fn a_need_another_session_raised_is_refused() {
    let dir = session();
    init(dir.path(), "other");
    let (identity, _) = raise_need(dir.path(), "other", "wf");
    refused(
        dir.path(),
        &serde_json::json!([{"kind":"need","needs":[identity]}]),
        &["item 0", "'other' raised"],
    );
}

#[test]
fn a_refused_set_under_an_anchor_writes_no_record_pointer_or_flag() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let before = std::fs::read(state_file(dir.path())).unwrap();
    for bad in [
        serde_json::json!([{"kind":"teleport"}]),
        serde_json::json!([{"kind":"session","sessions":["nobody"]}]),
    ] {
        let out = koto(dir.path())
            .env("KOTO_ANCHOR", "anchor-h1")
            .args(["wait", "set", "wf", "--items", &bad.to_string()])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad}");
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(r["error"]["code"], "invalid_items");
    }
    assert_eq!(std::fs::read(state_file(dir.path())).unwrap(), before);
    assert!(!pointer(dir.path(), "anchor-h1").status.success());
    assert!(!waits_dir(dir.path()).join("h1").exists());
}

// Armed reasons, one case each --------------------------------------------------

fn reason_after(items: Value) -> (Value, Value) {
    let dir = session();
    init(dir.path(), "other");
    set_items(dir.path(), &items);
    let r = show(dir.path());
    (r["armed"].clone(), r["reason"].clone())
}

#[test]
fn reason_none_declared() {
    let dir = session();
    let r = show(dir.path());
    assert_eq!(
        (r["armed"].clone(), r["reason"].clone()),
        (Value::Bool(false), "none-declared".into())
    );
}

/// `set` refuses an item nothing will end, but an earlier koto recorded
/// such items, and those waits still read as they did.
#[test]
fn reason_no_signal_is_what_a_wait_recorded_before_the_refusal_reads() {
    let dir = session();
    let log = lines(dir.path());
    let last = log.last().unwrap();
    let planted = serde_json::json!({
        "seq": last["seq"].as_u64().unwrap() + 1,
        "timestamp": last["timestamp"],
        "type": "wait_recorded",
        "payload": {
            "wait_id": "w-planted",
            "source": "declared",
            "items": [{"kind":"event","event":"e"}],
            "activity_hook": "unseen",
        },
    });
    let mut text = std::fs::read_to_string(state_file(dir.path())).unwrap();
    text.push_str(&format!("{planted}\n"));
    std::fs::write(state_file(dir.path()), text).unwrap();
    let r = show(dir.path());
    assert_eq!(r["wait"]["id"], "w-planted", "{r}");
    assert_eq!(
        (r["armed"].clone(), r["reason"].clone()),
        (Value::Bool(false), "no-signal".into())
    );
}

#[test]
fn reason_all_met() {
    assert_eq!(
        reason_after(serde_json::json!([
            {"kind":"time","at":"2000-01-01T00:00:00Z","signal":{"kind":"schedule"}}
        ])),
        (Value::Bool(false), "all-met".into())
    );
}

#[test]
fn reason_koto() {
    assert_eq!(
        reason_after(serde_json::json!([
            {"kind":"event","event":"e","signal":{"kind":"task","id":"t"}},
            {"kind":"session","sessions":["other"]}
        ])),
        (Value::Bool(true), "koto".into())
    );
}

#[test]
fn reason_task() {
    assert_eq!(
        reason_after(serde_json::json!([
            {"kind":"event","event":"e","signal":{"kind":"schedule"}},
            {"kind":"task","task":"b7"}
        ])),
        (Value::Bool(true), "task".into())
    );
}

#[test]
fn reason_schedule() {
    assert_eq!(
        reason_after(serde_json::json!([
            {"kind":"event","event":"e","signal":{"kind":"watcher","name":"w"}},
            {"kind":"time","at":"2999-01-01T00:00:00Z","signal":{"kind":"schedule"}}
        ])),
        (Value::Bool(true), "schedule".into())
    );
}

#[test]
fn reason_watcher() {
    assert_eq!(
        reason_after(serde_json::json!([
            {"kind":"event","event":"e","signal":{"kind":"watcher","name":"w"}}
        ])),
        (Value::Bool(true), "watcher".into())
    );
}

#[test]
fn reason_owner() {
    assert_eq!(
        reason_after(serde_json::json!([{"kind":"next-instruction"}])),
        (Value::Bool(true), "owner".into())
    );
}

/// The step's check by hand, as a test: a refused kind prints the
/// `invalid_items` object and exits 2; a past `time` reads met and
/// `all-met`.
#[test]
fn the_step_3_check_reads_as_the_step_says() {
    let dir = session();
    let r = run(
        dir.path(),
        &["wait", "set", "wf", "--items", r#"[{"kind":"teleport"}]"#],
        2,
    );
    assert_eq!(r["error"]["code"], "invalid_items");
    run(
        dir.path(),
        &[
            "wait",
            "set",
            "wf",
            "--items",
            r#"[{"kind":"time","at":"2000-01-01T00:00:00Z","signal":{"kind":"schedule"}}]"#,
        ],
        0,
    );
    let s = show(dir.path());
    assert_eq!(first_item(&s)["met"], true);
    assert_eq!(s["reason"], "all-met");
}

// -------------------------------------------------------------------------
// Step 4: the read marks each open need blocking or not, and binds a tagged
// dialog to its need; a cleaned-up session reads met
// -------------------------------------------------------------------------

/// Raise a typed `ask` need in `name`, to the owner, citing an undecided
/// attempt recorded first; its identity.
fn raise_typed(dir: &Path, name: &str) -> String {
    let attempt = run(
        dir,
        &[
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide which queue",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ],
        0,
    );
    let basis = format!("{name}:{}", attempt["id"].as_str().unwrap());
    let need = dir.join("need.json");
    std::fs::write(
        &need,
        serde_json::json!({"need_kind": "ask", "context": "c", "problem": "p", "options": [
            {"label": "yes", "meaning": "confirmed", "reason": "r"},
            {"label": "no", "meaning": "declined", "reason": "r"},
        ]})
        .to_string(),
    )
    .unwrap();
    let v = run(
        dir,
        &[
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Which queue?",
            "--subject",
            "text=the default ships unless the owner says otherwise",
            "--subject",
            "recipient=person:owner",
            "--need-file",
            need.to_str().unwrap(),
            "--basis",
            &basis,
            "--by",
            "session",
        ],
        0,
    );
    let id = v["id"].as_str().unwrap();
    let sid = v["decision"]["session"]["id"].as_str().unwrap();
    format!("{sid}/{id}")
}

fn need_items(ids: &[&str]) -> Value {
    serde_json::json!([{"kind": "need", "needs": ids}])
}

/// `(identity, blocking)` for each listed need.
fn marks(r: &Value) -> Vec<(String, bool)> {
    r["needs"]
        .as_array()
        .unwrap_or_else(|| panic!("needs is not an array: {r}"))
        .iter()
        .map(|n| {
            (
                n["identity"].as_str().unwrap().to_string(),
                n["blocking"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn show_dialog(dir: &Path, text: &str) -> Value {
    run(
        dir,
        &[
            "wait",
            "show",
            "wf",
            "--format",
            "v1",
            "--dialog-text",
            text,
        ],
        0,
    )
}

#[test]
fn needs_is_an_empty_array_when_the_session_raised_none() {
    let dir = session();
    let r = show(dir.path());
    assert_eq!(r["needs"], serde_json::json!([]), "{r}");
    assert!(r.get("dialog_need").is_none(), "{r}");
}

#[test]
fn needs_lists_each_open_typed_need_with_its_tag() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    let r = show(dir.path());
    assert_eq!(
        r["needs"],
        serde_json::json!([{
            "identity": identity,
            "need_kind": "ask",
            "blocking": false,
            "dialog_tag": format!("[need {identity}]"),
        }]),
        "{r}"
    );
}

#[test]
fn needs_leaves_out_untyped_and_closed_needs() {
    let dir = session();
    init(dir.path(), "other");
    // An escalation to a session carries no need kind.
    raise_need(dir.path(), "wf", "other");
    assert_eq!(marks(&show(dir.path())), vec![]);
    let identity = raise_typed(dir.path(), "wf");
    let id = identity.rsplit('/').next().unwrap().to_string();
    assert_eq!(marks(&show(dir.path())), vec![(identity, false)]);
    close_need(dir.path(), "wf", &id, "withdrawn");
    assert_eq!(marks(&show(dir.path())), vec![]);
}

#[test]
fn a_need_the_wait_names_is_blocking_and_one_it_doesnt_is_not() {
    let dir = session();
    let named = raise_typed(dir.path(), "wf");
    let other = raise_typed(dir.path(), "wf");
    let r = set_items(dir.path(), &need_items(&[&named]));
    let expected = vec![(named, true), (other, false)];
    assert_eq!(marks(&r), expected);
    assert_eq!(marks(&show(dir.path())), expected);
}

#[test]
fn blocking_turns_off_when_a_replacing_wait_no_longer_names_the_need() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    set(dir.path(), "b7");
    assert_eq!(marks(&show(dir.path())), vec![(identity.clone(), false)]);
    set_items(dir.path(), &need_items(&[&identity]));
    assert_eq!(marks(&show(dir.path())), vec![(identity, true)]);
}

#[test]
fn blocking_turns_off_on_clear_and_back_on_with_a_new_set() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    let r = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(marks(&r), vec![(identity.clone(), false)]);
    assert_eq!(marks(&show(dir.path())), vec![(identity.clone(), false)]);
    set_items(dir.path(), &need_items(&[&identity]));
    assert_eq!(marks(&show(dir.path())), vec![(identity, true)]);
}

#[test]
fn blocking_turns_off_at_the_sessions_next_evidence() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    evidence(dir.path());
    let r = show(dir.path());
    assert_eq!(r["wait"]["ended_reason"], "activity");
    assert_eq!(marks(&r), vec![(identity.clone(), false)]);
    set_items(dir.path(), &need_items(&[&identity]));
    assert_eq!(marks(&show(dir.path())), vec![(identity, true)]);
}

#[test]
fn dialog_text_carrying_the_blocking_needs_tag_binds_it() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    let r = show_dialog(dir.path(), &format!("please answer [need {identity}]"));
    assert_eq!(r["dialog_need"], identity.as_str(), "{r}");
}

#[test]
fn dialog_text_with_no_tag_binds_nothing() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    let r = show_dialog(dir.path(), "please answer the question");
    assert_eq!(r["dialog_need"], Value::Null, "{r}");
    assert!(r.get("dialog_need").is_some(), "{r}");
}

#[test]
fn dialog_text_with_a_non_blocking_needs_tag_binds_nothing() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    let r = show_dialog(dir.path(), &format!("please answer [need {identity}]"));
    assert_eq!(marks(&r), vec![(identity, false)]);
    assert_eq!(r["dialog_need"], Value::Null, "{r}");
}

#[test]
fn dialog_text_with_another_sessions_needs_tag_binds_nothing() {
    let dir = session();
    init(dir.path(), "other");
    let mine = raise_typed(dir.path(), "wf");
    let theirs = raise_typed(dir.path(), "other");
    set_items(dir.path(), &need_items(&[&mine]));
    let r = show_dialog(dir.path(), &format!("please answer [need {theirs}]"));
    assert_eq!(r["dialog_need"], Value::Null, "{r}");
    assert_eq!(marks(&r), vec![(mine, true)]);
}

#[test]
fn dialog_text_is_read_from_a_file() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    let file = dir.path().join("dialog.txt");
    std::fs::write(&file, format!("a question\n[need {identity}]\n")).unwrap();
    let r = show_dialog(dir.path(), &format!("@{}", file.display()));
    assert_eq!(r["dialog_need"], identity.as_str(), "{r}");
}

#[test]
fn dialog_text_over_64_kib_is_refused_without_echoing_it() {
    let dir = session();
    let marker = "SECRETDIALOGMARKER";
    let big = marker.repeat(64 * 1024 / marker.len() + 1);
    assert!(big.len() > 64 * 1024);
    let file = dir.path().join("big.txt");
    std::fs::write(&file, &big).unwrap();
    let at = format!("@{}", file.display());
    for arg in [big.as_str(), at.as_str()] {
        let out = koto(dir.path())
            .args(["wait", "show", "wf", "--format", "v1", "--dialog-text", arg])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stdout.contains("SECRET") && !stderr.contains("SECRET"));
        let r: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(r["error"]["code"], "invalid_dialog_text", "{r}");
    }
    // Exactly the cap is taken.
    std::fs::write(&file, "x".repeat(64 * 1024)).unwrap();
    let r = show_dialog(dir.path(), &at);
    assert_eq!(r["dialog_need"], Value::Null, "{r}");
}

#[test]
fn show_by_harness_session_prints_the_same_needs_and_dialog_need() {
    let dir = session();
    open_anchor(dir.path(), "demo-4");
    let identity = raise_typed(dir.path(), "wf");
    let out = koto(dir.path())
        .env("KOTO_ANCHOR", "anchor-demo-4")
        .args([
            "wait",
            "set",
            "wf",
            "--items",
            &need_items(&[&identity]).to_string(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = format!("please answer [need {identity}]");
    let by_name = show_dialog(dir.path(), &text);
    let by_harness = run(
        dir.path(),
        &[
            "wait",
            "show",
            "--harness-session",
            "demo-4",
            "--format",
            "v1",
            "--dialog-text",
            &text,
        ],
        0,
    );
    assert_eq!(by_harness["needs"], by_name["needs"]);
    assert_eq!(by_harness["dialog_need"], identity.as_str());
    assert_eq!(marks(&by_harness), vec![(identity, true)]);
}

#[test]
fn a_read_that_cannot_list_the_needs_is_store_unreadable() {
    let dir = session();
    raise_typed(dir.path(), "wf");
    let decisions = dir
        .path()
        .join("sessions")
        .join("wf")
        .join("ctx")
        .join("koto")
        .join("decisions");
    assert!(
        decisions.is_dir(),
        "decisions live at {}",
        decisions.display()
    );
    std::fs::write(decisions.join("not-a-decision-id"), "junk").unwrap();
    let r = run(dir.path(), &["wait", "show", "wf", "--format", "v1"], 3);
    assert_refusal(&r, "store_unreadable");
    assert!(r.get("needs").is_none(), "{r}");
}

/// Plant an entry the decision store can't parse, so listing `wf`'s open
/// needs fails from here on.
fn break_decisions(dir: &Path) {
    raise_typed(dir, "wf");
    let decisions = dir
        .join("sessions")
        .join("wf")
        .join("ctx")
        .join("koto")
        .join("decisions");
    std::fs::write(decisions.join("not-a-decision-id"), "junk").unwrap();
}

/// Whether the log's last `wait_recorded` has a `wait_ended` after it,
/// read from the log itself, since the command's own read can't be given.
fn last_wait_ended(dir: &Path) -> bool {
    let log = lines(dir);
    let recorded = of_type(&log, "wait_recorded");
    let id = &recorded.last().expect("the log holds a wait")["payload"]["wait_id"];
    of_type(&log, "wait_ended")
        .iter()
        .any(|e| &e["payload"]["wait_id"] == id)
}

#[test]
fn set_whose_read_after_the_write_fails_exits_0_and_says_it_recorded() {
    let dir = session();
    break_decisions(dir.path());
    let r = set(dir.path(), "b7");
    assert_eq!(r["v"], 1, "{r}");
    assert_eq!(r["written"], "recorded", "{r}");
    assert_eq!(r["error"]["code"], "store_unreadable", "{r}");
    let message = r["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("the wait was recorded"), "{message}");
    assert!(r.get("armed").is_none(), "{r}");
    assert!(
        !last_wait_ended(dir.path()),
        "the recorded wait is in effect"
    );
}

#[test]
fn clear_whose_read_after_the_write_fails_exits_0_and_says_it_ended() {
    let dir = session();
    set(dir.path(), "b7");
    break_decisions(dir.path());
    let r = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(r["written"], "ended", "{r}");
    assert_eq!(r["error"]["code"], "store_unreadable", "{r}");
    let message = r["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("the wait was ended"), "{message}");
    assert!(last_wait_ended(dir.path()), "the wait was ended in the log");
}

#[test]
fn a_session_cleaned_up_after_the_wait_reads_met_gone_and_unarms_koto() {
    let dir = session();
    init(dir.path(), "other");
    let r = set_items(
        dir.path(),
        &serde_json::json!([{"kind":"session","sessions":["other"]}]),
    );
    assert_eq!(
        (r["armed"].clone(), r["reason"].clone()),
        (true.into(), "koto".into())
    );
    // Finishing without --no-cleanup removes the session.
    run(
        dir.path(),
        &["next", "other", "--with-data", r#"{"verdict":"finish"}"#],
        0,
    );
    assert!(!dir.path().join("sessions").join("other").exists());
    let r = show(dir.path());
    assert_eq!(first_item(&r)["met"], true, "{r}");
    assert_eq!(first_item(&r)["note"], "gone", "{r}");
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "all-met");
}

#[test]
fn a_session_whose_standing_cannot_be_read_reads_unknown_and_does_not_arm_koto() {
    use std::os::unix::fs::PermissionsExt;
    let dir = session();
    init(dir.path(), "other");
    set_items(
        dir.path(),
        &serde_json::json!([{"kind":"session","sessions":["other"]}]),
    );
    let other = dir.path().join("sessions").join("other");
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&other).is_ok();
    let r = if readable {
        None // running as root: permissions don't stop the read
    } else {
        Some(show(dir.path()))
    };
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
    let Some(r) = r else { return };
    assert_eq!(first_item(&r)["met"], "unknown", "{r}");
    assert!(first_item(&r).get("note").is_none(), "{r}");
    assert_eq!(r["armed"], false);
    assert_eq!(r["reason"], "no-signal");
}

/// The step's check by hand, as a test.
#[test]
fn the_step_4_check_reads_as_the_step_says() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_items(dir.path(), &need_items(&[&identity]));
    let text = format!("please answer [need {identity}]");
    let r = show_dialog(dir.path(), &text);
    assert_eq!(marks(&r), vec![(identity.clone(), true)]);
    assert_eq!(r["dialog_need"], identity.as_str());
    run(dir.path(), &["wait", "clear", "wf"], 0);
    let r = show_dialog(dir.path(), &text);
    assert_eq!(marks(&r), vec![(identity, false)]);
    assert_eq!(r["dialog_need"], Value::Null);
}

// Items nothing will end, and the wake program (koto#1031) ----------------

/// A ref a wake program is assumed to look up.
const PULL_URL: &str = "https://github.com/o/r/pull/1";

/// Open `anchor-<h>` with `--wake-watcher waker` and, when given, the path
/// that says it's on.
fn open_woken(dir: &Path, h: &str, on: Option<&Path>) {
    let mut cmd = koto(dir);
    cmd.args(["session", "anchor", "open", "--harness-session", h])
        .args(["--source", "startup", "--wake-watcher", "waker"]);
    if let Some(on) = on {
        cmd.arg("--wake-watcher-on").arg(on);
    }
    cmd.assert().success();
}

/// `wait set wf` from the agent session of `anchor`, requiring `code`; the
/// object it prints.
fn set_from(dir: &Path, anchor: Option<&str>, items: &Value, code: i32) -> Value {
    let mut cmd = koto(dir);
    if let Some(anchor) = anchor {
        cmd.env("KOTO_ANCHOR", anchor);
    }
    let out = cmd
        .args(["wait", "set", "wf", "--items", &items.to_string()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{items}: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// [`set_from`] refused with `item_needs_signal`, with nothing written
/// anywhere under the temp dir; the message.
fn needs_signal(dir: &Path, anchor: Option<&str>, items: &Value) -> String {
    let files = || {
        walkdir(dir)
            .into_iter()
            .map(|p| (std::fs::read(&p).ok(), p))
            .collect::<Vec<_>>()
    };
    let before = files();
    let r = set_from(dir, anchor, items, 2);
    assert_eq!(r["v"], 1, "{r}");
    assert_eq!(r["error"]["code"], "item_needs_signal", "{r}");
    assert_eq!(files(), before, "a refused set wrote something");
    r["error"]["message"].as_str().unwrap().to_string()
}

fn checks_on(r: &str) -> Value {
    serde_json::json!({"kind": "checks", "ref": r, "checks": ["build"]})
}

#[test]
fn an_event_with_no_signal_is_refused_whatever_the_session_records() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    open_woken(dir.path(), "h2", None);
    let items = serde_json::json!([
        {"kind": "task", "task": "b7"},
        {"kind": "event", "event": "the release ships"},
    ]);
    for anchor in [None, Some("anchor-h1"), Some("anchor-h2")] {
        assert_eq!(
            needs_signal(dir.path(), anchor, &items),
            "item 1 (event) has no signal; an event item must say what will wake the session"
        );
    }
}

#[test]
fn a_time_or_checks_item_with_no_signal_is_refused_with_no_wake_program() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let time = serde_json::json!({"kind": "time", "at": "2999-01-01T00:00:00Z"});
    for anchor in [None, Some("anchor-h1"), Some("anchor-gone")] {
        for (item, kind) in [(&time, "time"), (&checks_on(PULL_URL), "checks")] {
            assert_eq!(
                needs_signal(dir.path(), anchor, &serde_json::json!([item])),
                format!(
                    "item 0 ({kind}) has no signal, and no program that wakes stopped sessions \
                     started this one; add a \"signal\" saying what will wake the session"
                )
            );
        }
    }
}

#[test]
fn a_host_wait_finds_no_wake_program() {
    let dir = session();
    open_woken(dir.path(), "h1", None);
    let r = run(
        dir.path(),
        &[
            "wait",
            "set",
            "wf",
            "--ended-by-host",
            "waker",
            "--items",
            &serde_json::json!([checks_on(PULL_URL)]).to_string(),
        ],
        2,
    );
    assert_eq!(r["error"]["code"], "item_needs_signal", "{r}");
    assert!(of_type(&lines(dir.path()), "wait_recorded").is_empty());
}

#[test]
fn a_wake_program_signals_the_items_that_name_none() {
    let dir = session();
    open_woken(dir.path(), "h1", None);
    let mine = serde_json::json!({"kind": "watcher", "name": "mine"});
    let items = serde_json::json!([
        {"kind": "time", "at": "2999-01-01T00:00:00Z"},
        checks_on(PULL_URL),
        {"kind": "time", "at": "2999-01-01T00:00:00Z", "signal": mine},
        {"kind": "checks", "ref": SHA, "checks": ["build"], "signal": mine},
    ]);
    // A successor finds the program on the root, as it finds the pointer.
    for anchor in ["anchor-h1", "anchor-h1-s2"] {
        let r = set_from(dir.path(), Some(anchor), &items, 0);
        let waker = serde_json::json!({"kind": "watcher", "name": "waker"});
        let signals: Vec<&Value> = r["wait"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| &i["signal"])
            .collect();
        assert_eq!(signals, [&waker, &waker, &mine, &mine], "{r}");
        assert_eq!(
            (r["armed"].clone(), r["reason"].clone()),
            (true.into(), "watcher".into())
        );
    }
}

#[test]
fn a_checks_ref_in_another_form_is_refused_with_a_wake_program_too() {
    let dir = session();
    open_woken(dir.path(), "h1", None);
    // `is_pull_url`'s own test holds the whole list.
    for r in [SHA, "o/r#1", "https://github.com/o/r/pull/1/files"] {
        let items = serde_json::json!([checks_on(r)]);
        let message = needs_signal(dir.path(), Some("anchor-h1"), &items);
        for says in [
            "item 0 (checks)",
            "https://github.com/<owner>/<repo>/pull/<n>",
            "\"signal\"",
        ] {
            assert!(message.contains(says), "{r}: {message}");
        }
    }
}

#[test]
fn a_stop_only_an_off_wake_program_would_end_reads_watcher_off() {
    let dir = session();
    let on = dir.path().join("on");
    open_woken(dir.path(), "h1", Some(&on));
    let items = serde_json::json!([checks_on(PULL_URL)]);
    let standing = |r: &Value| (r["armed"].clone(), r["reason"].clone());
    let off = (Value::Bool(false), Value::from("watcher-off"));
    let armed = (Value::Bool(true), Value::from("watcher"));
    // Recorded with its signal while the program is off, so it arms as soon
    // as the file appears, and every later read looks again.
    let r = set_from(dir.path(), Some("anchor-h1"), &items, 0);
    assert_eq!(standing(&r), off, "{r}");
    std::fs::write(&on, "x").unwrap();
    assert_eq!(standing(&show(dir.path())), armed);
    assert_eq!(standing(&show_harness(dir.path(), "h1", 0)), armed);
    std::fs::write(&on, "").unwrap();
    assert_eq!(standing(&show(dir.path())), off);
    std::fs::remove_file(&on).unwrap();
    assert_eq!(standing(&show(dir.path())), off);
    let real = dir.path().join("real");
    std::fs::write(&real, "x").unwrap();
    std::os::unix::fs::symlink(&real, &on).unwrap();
    assert_eq!(standing(&show(dir.path())), off);
    assert_eq!(of_type(&lines(dir.path()), "wait_recorded").len(), 1);

    // Another program's signal isn't this one's to switch off.
    let other = serde_json::json!([{"kind": "event", "event": "e",
        "signal": {"kind": "watcher", "name": "other"}}]);
    let r = set_from(dir.path(), Some("anchor-h1"), &other, 0);
    assert_eq!(standing(&r), armed, "{r}");
}

/// What an open prints, with the flags `args` after the source.
fn open_prints(dir: &Path, args: &[&str]) -> String {
    let out = koto(dir)
        .args(["session", "anchor", "open", "--harness-session", "h1"])
        .args(["--source", "startup"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn an_open_records_clears_and_refuses_the_wake_program() {
    let dir = session();
    let d = dir.path();
    let wake = d.join("sessions/anchor-h1/ctx/koto/wake");
    let recorded = || {
        ["watcher", "watcher_on"].map(|f| std::fs::read_to_string(wake.join(f)).unwrap_or_default())
    };
    let both = ["--wake-watcher=waker", "--wake-watcher-on=/on"];
    let invalid = |out: &str| out.lines().any(|l| l == "wake_watcher=invalid");

    assert!(!invalid(&open_prints(d, &both)));
    assert_eq!(recorded(), ["waker", "/on"]);
    // An open told nothing leaves it; one that records what the start was
    // handed, and was handed none, clears it.
    open_prints(d, &[]);
    assert_eq!(recorded(), ["waker", "/on"]);
    assert!(!invalid(&open_prints(d, &["--record-authority"])));
    assert_eq!(recorded(), ["", ""]);
    open_prints(d, &both);
    assert!(!invalid(&open_prints(d, &["--wake-watcher="])));
    assert_eq!(recorded(), ["", ""]);

    // A malformed value records neither and says so, and the open succeeds.
    for bad in [
        ["--wake-watcher=a b", "--wake-watcher-on=/on"],
        ["--wake-watcher=waker", "--wake-watcher-on=on"],
        ["--wake-watcher=--x", "--wake-watcher-on=-y"],
    ] {
        open_prints(d, &both);
        let out = open_prints(d, &bad);
        assert!(invalid(&out), "{bad:?}: {out}");
        assert!(out.contains("anchor=anchor-h1\n"), "{bad:?}: {out}");
        assert_eq!(recorded(), ["", ""], "{bad:?}");
    }
}

#[test]
fn an_open_takes_a_value_that_is_not_utf8_as_malformed() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let dir = session();
    let out = koto(dir.path())
        .args(["session", "anchor", "open", "--harness-session", "h1"])
        .args(["--source", "startup", "--wake-watcher=waker"])
        .arg(OsStr::from_bytes(b"--wake-watcher-on=/on\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let printed = String::from_utf8(out.stdout).unwrap();
    assert!(printed.contains("wake_watcher=invalid\n"), "{printed}");
    assert!(!dir
        .path()
        .join("sessions/anchor-h1/ctx/koto/wake/watcher")
        .exists());
}

#[test]
fn a_need_item_lists_the_needs_that_closed_and_the_option_chosen() {
    let dir = session();
    init(dir.path(), "other");
    let picked = raise_typed(dir.path(), "wf");
    let dropped = raise_typed(dir.path(), "wf");
    let (plain, plain_id) = raise_need(dir.path(), "wf", "other");
    let open = raise_typed(dir.path(), "wf");
    let mut items = need_items(&[&picked, &dropped, &plain, &open]);
    items
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"kind": "task", "task": "b7"}));
    let r = set_items(dir.path(), &items);
    assert_eq!(first_item(&r)["closed"], serde_json::json!([]), "{r}");
    assert!(r["wait"]["items"][1].get("closed").is_none(), "{r}");

    let id = |identity: &str| identity.split_once('/').unwrap().1.to_string();
    run(
        dir.path(),
        &[
            "decisions",
            "answer",
            "wf",
            &id(&picked),
            "--by",
            "person:owner",
            "--program",
            "owner-app",
            "--option",
            "no",
        ],
        0,
    );
    close_need(dir.path(), "wf", &id(&dropped), "withdrawn");
    close_need(dir.path(), "wf", &plain_id, "settled");
    let r = show(dir.path());
    // The plain need's answer was free text, which is never shown.
    assert_eq!(
        first_item(&r)["closed"],
        serde_json::json!([
            {"identity": picked, "outcome": "settled", "option": "no"},
            {"identity": dropped, "outcome": "withdrawn"},
            {"identity": plain, "outcome": "settled"},
        ]),
        "{r}"
    );
    assert_eq!(first_item(&r)["met"], false, "{r}");
}

// Host-attested waits (koto#1028) ---------------------------------------

/// `wait set wf --items <items> --ended-by-host <program>` with no
/// `KOTO_ANCHOR`, requiring exit 0; the read it prints.
fn set_host(dir: &Path, items: &str, program: &str) -> Value {
    run(
        dir,
        &[
            "wait",
            "set",
            "wf",
            "--items",
            items,
            "--ended-by-host",
            program,
        ],
        0,
    )
}

/// `wait set --ended-by-host` refused with `code` and exit 2, with
/// `KOTO_ANCHOR` set to `anchor` when given; nothing written anywhere under
/// the temp dir.
fn refused_host(dir: &Path, anchor: Option<&str>, program: &str, code: &str) {
    let before = walkdir(dir)
        .into_iter()
        .map(|p| (std::fs::read(&p).ok(), p))
        .collect::<Vec<_>>();
    let mut cmd = koto(dir);
    if let Some(anchor) = anchor {
        cmd.env("KOTO_ANCHOR", anchor);
    }
    let out = cmd
        .args([
            "wait",
            "set",
            "wf",
            "--items",
            &items("b7"),
            "--ended-by-host",
            program,
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["v"], 1, "{r}");
    assert_eq!(r["error"]["code"], code, "{r}");
    let after = walkdir(dir)
        .into_iter()
        .map(|p| (std::fs::read(&p).ok(), p))
        .collect::<Vec<_>>();
    assert_eq!(after, before, "a refused set wrote something");
}

#[test]
fn a_host_wait_records_host_and_its_program_and_reads_armed() {
    let dir = session();
    let r = set_host(dir.path(), &items("b7"), "niwa");
    assert_eq!(r["wait"]["activity_hook"], "host", "{r}");
    assert_eq!(r["wait"]["ended_by"], "niwa", "{r}");
    assert_eq!(r["wait"]["harness_session"], Value::Null, "{r}");
    assert_eq!(r["armed"], true, "{r}");
    assert_eq!(r["reason"], "task", "{r}");
    assert_eq!(show(dir.path()), r);

    let log = lines(dir.path());
    let recorded = of_type(&log, "wait_recorded");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["payload"]["activity_hook"], "host");
    assert_eq!(recorded[0]["payload"]["ended_by"], "niwa");
    // No harness session, so no flag file for the hook.
    assert!(!waits_dir(dir.path()).exists() || walkdir(&waits_dir(dir.path())).is_empty());
}

#[test]
fn a_set_without_the_flag_records_no_ended_by() {
    let dir = session();
    let r = set(dir.path(), "b7");
    assert_eq!(r["wait"]["activity_hook"], "unseen", "{r}");
    assert!(r["wait"].get("ended_by").is_none(), "{r}");
    let log = lines(dir.path());
    let recorded = of_type(&log, "wait_recorded");
    assert!(recorded[0]["payload"].get("ended_by").is_none());
}

#[test]
fn a_plain_set_replacing_a_host_wait_drops_the_attestation() {
    let dir = session();
    let host = set_host(dir.path(), &items("b7"), "niwa");
    let plain = set(dir.path(), "b8");
    assert_eq!(plain["wait"]["activity_hook"], "unseen", "{plain}");
    assert!(plain["wait"].get("ended_by").is_none(), "{plain}");
    let log = lines(dir.path());
    let ended = of_type(&log, "wait_ended");
    assert_eq!(ended[0]["payload"]["wait_id"], host["wait"]["id"]);
    assert_eq!(ended[0]["payload"]["reason"], "replaced");
}

#[test]
fn ended_by_host_is_refused_under_koto_anchor_and_writes_nothing() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    refused_host(
        dir.path(),
        Some("anchor-h1"),
        "niwa",
        "ended_by_host_under_anchor",
    );
    // Any value counts as set, even one that names no anchor.
    refused_host(
        dir.path(),
        Some("not an anchor!"),
        "niwa",
        "ended_by_host_under_anchor",
    );
    assert!(of_type(&lines(dir.path()), "wait_recorded").is_empty());
    assert_eq!(show(dir.path())["reason"], "none-declared");
}

#[test]
fn an_ended_by_host_program_name_outside_the_rule_is_refused() {
    let dir = session();
    for program in ["", "has space", "a/b", "ni\u{e9}wa", &"x".repeat(65)] {
        refused_host(dir.path(), None, program, "invalid_ended_by");
    }
    // The longest name the rule allows is accepted.
    let longest = "a.b_c-".repeat(10) + "1234";
    assert_eq!(longest.len(), 64);
    let r = set_host(dir.path(), &items("b7"), &longest);
    assert_eq!(r["wait"]["ended_by"], longest.as_str());
}

#[test]
fn a_need_a_host_wait_names_is_blocking() {
    let dir = session();
    let named = raise_typed(dir.path(), "wf");
    let other = raise_typed(dir.path(), "wf");
    let r = set_host(dir.path(), &need_items(&[&named]).to_string(), "niwa");
    assert_eq!(r["wait"]["activity_hook"], "host", "{r}");
    assert_eq!(r["armed"], true, "{r}");
    assert_eq!(r["reason"], "koto", "{r}");
    let expected = vec![(named.clone(), true), (other, false)];
    assert_eq!(marks(&r), expected);
    assert_eq!(marks(&show(dir.path())), expected);
    let text = format!("please answer [need {named}]");
    assert_eq!(
        show_dialog(dir.path(), &text)["dialog_need"],
        named.as_str()
    );
}

#[test]
fn a_host_wait_still_ends_at_the_sessions_next_evidence() {
    let dir = session();
    let identity = raise_typed(dir.path(), "wf");
    set_host(dir.path(), &need_items(&[&identity]).to_string(), "niwa");
    evidence(dir.path());
    let r = show(dir.path());
    assert_eq!(r["wait"]["ended_reason"], "activity", "{r}");
    assert_eq!(r["wait"]["activity_hook"], "host", "{r}");
    assert_eq!(r["armed"], false, "{r}");
    assert_eq!(marks(&r), vec![(identity, false)]);
}

#[test]
fn a_host_wait_is_ended_by_clear() {
    let dir = session();
    set_host(dir.path(), &items("b7"), "niwa");
    let r = run(dir.path(), &["wait", "clear", "wf"], 0);
    assert_eq!(r["wait"]["ended_reason"], "cleared", "{r}");
    assert_eq!(r["armed"], false, "{r}");
}
