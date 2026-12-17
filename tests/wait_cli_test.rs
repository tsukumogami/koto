//! `koto wait set`, `clear` and `show` on one session (PLAN-declared-waits
//! step 1): a declared wait is recorded on the session's own log, reads as
//! armed by its task signal, and ends as `activity` at the session's next
//! evidence without koto writing anything to say so.
//!
//! Step 2: a wait recorded with `KOTO_ANCHOR` set carries the harness
//! session's id, is found from that id through the pointer on the root
//! anchor, and leaves a flag file the hook's `koto wait touch` ends it by.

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
    cmd.env_remove("KOTO_ANCHOR");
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
