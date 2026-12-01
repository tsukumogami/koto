//! Integration tests for `koto session workflows`: the workflows an agent
//! session's anchors hold, read end to end through the CLI.
//!
//! koto doesn't write holds pointers yet, so each test plants the pointer
//! an anchor would keep (`<anchor>/ctx/koto/holds/<W>`) beside the held-by
//! link `koto init` writes from `KOTO_ANCHOR`. Everything else (the
//! anchors, the workflows, their moves) comes from koto itself.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::{json, Value};

// ===== Harness =====

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    for var in [
        "CLAUDE_CODE_SESSION_ID",
        "KOTO_SESSION_BACKEND",
        "KOTO_ANCHOR",
        "KOTO_DISPATCHER_ANCHOR",
        "KOTO_RETENTION_IDLE_PERIOD",
        "KOTO_WORKFLOWS_DIR",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    cmd
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
    let mut cmd = koto_cmd(dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let output = cmd.args(args).output().unwrap();
    Out {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

fn run(dir: &Path, args: &[&str]) -> Out {
    run_env(dir, args, &[])
}

fn ok(out: Out, what: &str) -> Out {
    assert_eq!(out.code, 0, "{what}\n{}\n{}", out.stdout, out.stderr);
    out
}

/// A five-state chain: `a` through `d` each move on with `status: go`, and
/// `e` is the one terminal. A fixed path, so a position has a total of 5.
const TEMPLATE: &str = r#"---
name: chain
version: "1.0"
initial_state: a
states:
  a:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: b
        when:
          status: go
  b:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: c
        when:
          status: go
  c:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: d
        when:
          status: go
  d:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: e
        when:
          status: go
  e:
    terminal: true
---

## a

A.

## b

B.

## c

C.

## d

D.

## e

E.
"#;

fn setup() -> TempDir {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("chain.md"), TEMPLATE).unwrap();
    tmp
}

fn sessions(dir: &Path) -> PathBuf {
    dir.join("sessions")
}

/// Open the anchor for harness session `harness`.
fn open(dir: &Path, harness: &str) {
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                harness,
                "--source",
                "startup",
            ],
        ),
        "anchor open",
    );
}

/// Start workflow `name` under `anchor` (which writes its held-by link)
/// and plant the anchor's holds pointer to it, written at `at`.
fn start(dir: &Path, name: &str, anchor: &str, at: &str) {
    let template = dir.join("chain.md");
    ok(
        run_env(
            dir,
            &["init", name, "--template", template.to_str().unwrap()],
            &[("KOTO_ANCHOR", anchor)],
        ),
        "init",
    );
    assert!(
        sessions(dir)
            .join(name)
            .join("ctx/koto/links/held-by")
            .join(anchor)
            .is_file(),
        "init wrote no held-by link"
    );
    let session_id = header(dir, name)["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    plant_pointer(dir, anchor, name, &session_id, at);
}

fn plant_pointer(dir: &Path, anchor: &str, workflow: &str, session_id: &str, at: &str) {
    let holds = sessions(dir).join(anchor).join("ctx/koto/holds");
    std::fs::create_dir_all(&holds).unwrap();
    let path = holds.join(workflow);
    let body = json!({ "v": 1, "holder_session_id": session_id, "at": at });
    std::fs::write(&path, body.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn log_lines(dir: &Path, name: &str) -> Vec<Value> {
    let path = sessions(dir)
        .join(name)
        .join(format!("koto-{name}.state.jsonl"));
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn header(dir: &Path, name: &str) -> Value {
    log_lines(dir, name).remove(0)
}

/// Move `name` on one state with evidence.
fn go(dir: &Path, name: &str) {
    ok(
        run(
            dir,
            &[
                "next",
                name,
                "--with-data",
                r#"{"status":"go"}"#,
                "--no-cleanup",
            ],
        ),
        "next",
    );
}

fn workflows(dir: &Path, harness: &str) -> Value {
    let out = ok(
        run(
            dir,
            &[
                "session",
                "workflows",
                "--harness-session",
                harness,
                "--json",
            ],
        ),
        "session workflows",
    );
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    serde_json::from_str(&out.stdout).unwrap()
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

/// Assert a refusal: exit `code`, nothing on stdout, and exactly `body` as
/// one JSON object on stderr.
fn refused(out: &Out, code: i32, body: Value) {
    assert_eq!(out.code, code, "{}\n{}", out.stdout, out.stderr);
    assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
    let got: Value = serde_json::from_str(out.stderr.trim())
        .unwrap_or_else(|e| panic!("stderr isn't one JSON object ({e}): {}", out.stderr));
    assert_eq!(got, body);
}

// ===== The read =====

#[test]
fn a_workflow_reads_with_its_state_transitions_and_position() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    start(dir, "w1", "anchor-h1", "2026-01-01T10:00:00Z");
    go(dir, "w1");
    go(dir, "w1");

    let read = workflows(dir, "h1");
    assert_eq!(
        keys(&read),
        BTreeSet::from([
            "v",
            "harness_session",
            "store",
            "complete",
            "stop",
            "refused",
            "anchors",
            "current",
            "workflows",
        ])
    );
    assert_eq!(read["v"], 1);
    assert_eq!(read["harness_session"], "h1");
    assert_eq!(read["store"], "local");
    assert_eq!(read["refused"], 0);
    // No anchor records its holds yet, so the read can't say it's whole.
    assert_eq!(read["complete"], false);
    assert_eq!(read["stop"], "pointers_predate_record");
    assert_eq!(
        read["anchors"],
        json!([{ "name": "anchor-h1", "holds": "predates_record" }])
    );
    assert_eq!(read["current"], "w1");

    let workflows = read["workflows"].as_array().unwrap();
    assert_eq!(workflows.len(), 1);
    let w = &workflows[0];
    assert_eq!(
        keys(w),
        BTreeSet::from([
            "name",
            "session_id",
            "anchor",
            "first_held_at",
            "read",
            "unreadable",
            "current_state",
            "terminal",
            "finished_at",
            "transitions",
            "position",
        ])
    );
    assert_eq!(w["name"], "w1");
    assert_eq!(w["session_id"], header(dir, "w1")["session_id"]);
    assert_eq!(w["anchor"], "anchor-h1");
    assert_eq!(w["first_held_at"], "2026-01-01T10:00:00Z");
    assert_eq!(w["read"], "ok");
    assert_eq!(w["unreadable"], json!([]));
    assert_eq!(w["current_state"], "c");
    let status = ok(run(dir, &["status", "w1"]), "status").stdout;
    let status: Value =
        serde_json::from_str(status.lines().rfind(|l| !l.trim().is_empty()).unwrap()).unwrap();
    assert_eq!(w["current_state"], status["current_state"]);
    assert_eq!(w["terminal"], false);
    assert_eq!(w["finished_at"], Value::Null);
    assert_eq!(
        w["position"],
        json!({ "state": "with_total", "n": 3, "m": 5 })
    );

    // One transition per state change in the log, in order, each `at` the
    // event's timestamp byte for byte.
    let moves: Vec<Value> = log_lines(dir, "w1")
        .into_iter()
        .skip(1)
        .filter(|e| e["type"] == "transitioned")
        .map(|e| {
            json!({
                "from": e["payload"]["from"],
                "to": e["payload"]["to"],
                "at": e["timestamp"],
                "kind": "ordinary",
            })
        })
        .collect();
    assert_eq!(moves.len(), 3);
    assert_eq!(w["transitions"], Value::Array(moves));
    assert_eq!(w["transitions"][0]["from"], Value::Null);
    assert_eq!(w["transitions"][0]["to"], "a");
}

#[test]
fn the_text_form_prints_a_line_per_workflow_and_why_it_is_incomplete() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    start(dir, "w1", "anchor-h1", "2026-01-01T10:00:00Z");
    go(dir, "w1");
    go(dir, "w1");

    let out = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "w1\tc\t3/5\tcurrent\nincomplete: pointers_predate_record\n"
    );
}

#[test]
fn directed_moves_and_rewinds_are_told_apart_and_a_terminal_is_not_current() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    start(dir, "w1", "anchor-h1", "2026-01-01T10:00:00Z");
    let w = &workflows(dir, "h1")["workflows"][0];
    assert_eq!(w["current_state"], "a");
    assert_eq!(
        w["position"],
        json!({ "state": "with_total", "n": 1, "m": 5 })
    );

    // One ordinary move, one directed jump, one rewind from the third
    // state back to the second.
    go(dir, "w1");
    ok(
        run(dir, &["next", "w1", "--to", "c", "--no-cleanup"]),
        "next --to c",
    );
    ok(run(dir, &["rewind", "w1"]), "rewind");

    let w = &workflows(dir, "h1")["workflows"][0];
    assert_eq!(w["current_state"], "b");
    assert_eq!(
        w["position"],
        json!({ "state": "with_total", "n": 2, "m": 5 })
    );
    let moves: Vec<(Value, Value, Value)> = w["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["from"].clone(), t["to"].clone(), t["kind"].clone()))
        .collect();
    assert_eq!(
        moves,
        [
            (Value::Null, json!("a"), json!("ordinary")),
            (json!("a"), json!("b"), json!("ordinary")),
            (json!("b"), json!("c"), json!("directed")),
            (json!("c"), json!("b"), json!("rewind")),
        ]
    );

    go(dir, "w1");
    go(dir, "w1");
    go(dir, "w1");
    let read = workflows(dir, "h1");
    let w = &read["workflows"][0];
    assert_eq!(w["current_state"], "e");
    assert_eq!(w["terminal"], true);
    assert_eq!(
        w["position"],
        json!({ "state": "with_total", "n": 5, "m": 5 })
    );
    assert_eq!(read["current"], Value::Null);

    let out = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
    assert!(
        out.stdout.starts_with("w1\te\t5/5\tpast\n"),
        "{}",
        out.stdout
    );
}

#[test]
fn workflows_sort_by_first_hold_and_the_newest_move_is_current() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    // Named against the order they were held in, so a sort by name fails.
    start(dir, "zeta", "anchor-h1", "2026-01-01T09:00:00Z");
    start(dir, "alpha", "anchor-h1", "2026-01-01T10:00:00Z");
    go(dir, "zeta");

    let read = workflows(dir, "h1");
    let names: Vec<&str> = read["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["zeta", "alpha"]);
    assert_eq!(read["current"], "zeta");
}

#[test]
fn a_pointer_the_workflow_does_not_bear_out_is_dropped() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    open(dir, "h2");
    // w1 is held by h2; a pointer under h1 has no held-by link behind it.
    start(dir, "w1", "anchor-h2", "2026-01-01T10:00:00Z");
    plant_pointer(dir, "anchor-h1", "w1", "x", "2026-01-01T10:00:00Z");

    assert_eq!(workflows(dir, "h1")["workflows"], json!([]));
    assert_eq!(workflows(dir, "h2")["workflows"][0]["name"], "w1");
}

#[test]
fn an_anchor_with_no_workflows_reads_an_empty_list() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    let read = workflows(dir, "h1");
    assert_eq!(read["workflows"], json!([]));
    assert_eq!(read["current"], Value::Null);

    let out = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
    assert_eq!(out.stdout, "incomplete: pointers_predate_record\n");
}

// ===== Refusals =====

#[test]
fn an_id_no_anchor_was_opened_for_exits_4() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    for json in [true, false] {
        let mut args = vec!["session", "workflows", "--harness-session", "nope"];
        if json {
            args.push("--json");
        }
        refused(
            &run(dir, &args),
            4,
            json!({
                "error": "unknown harness session",
                "command": "session workflows",
                "unknown": ["nope"],
            }),
        );
    }
}

#[test]
fn a_malformed_id_exits_2() {
    let tmp = setup();
    let dir = tmp.path();
    let long = "a".repeat(129);
    for id in ["bad/id", "x-closed", "x-s2", "", long.as_str()] {
        let out = run(
            dir,
            &["session", "workflows", "--harness-session", id, "--json"],
        );
        assert_eq!(out.code, 2, "{id}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{id}: {}", out.stdout);
        let body: Value = serde_json::from_str(out.stderr.trim()).unwrap();
        assert_eq!(body["command"], "session workflows", "{id}");
        assert!(body["error"].is_string(), "{id}");
        assert!(body.get("unknown").is_none(), "{id}");
    }
}

#[test]
fn bad_usage_exits_2_with_the_verbs_error_object() {
    let tmp = setup();
    let dir = tmp.path();
    for args in [
        vec!["session", "workflows"],
        vec!["session", "workflows", "--json"],
        vec!["session", "workflows", "--bogus"],
        vec!["session", "workflows", "--harness-session"],
    ] {
        let out = run(dir, &args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{args:?}: {}", out.stdout);
        let body: Value = serde_json::from_str(out.stderr.trim())
            .unwrap_or_else(|e| panic!("{args:?} ({e}): {}", out.stderr));
        assert_eq!(body["command"], "session workflows", "{args:?}");
        assert!(body["error"].is_string(), "{args:?}");
    }

    // Help is still help.
    let out = ok(run(dir, &["session", "workflows", "--help"]), "help");
    assert!(out.stdout.contains("--harness-session"), "{}", out.stdout);
}
