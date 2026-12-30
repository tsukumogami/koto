//! Integration tests for `koto session workflows`: the workflows an agent
//! session's anchors hold, read end to end through the CLI.
//!
//! `koto init` and `koto next` under `KOTO_ANCHOR` write the held-by link
//! and the anchor's holds pointer (`<anchor>/ctx/koto/holds/<W>`). The read
//! cases still plant the pointer over the one koto wrote, so the first-held
//! time they assert is fixed; the writer's own cases plant nothing.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_fs::TempDir;
use koto_session_reader::chain::{
    self, Budget, ChainSource, FinishedRecord, Limits, LinkKind, LinkRecord, PointerArea,
    PointerListing, ReadError, SessionLog, StoreKind, WorkflowsOptions, WorkflowsRead,
};
use koto_session_reader::source::LocalDirSource;
use koto_session_reader::template::types::PathTemplate;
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
        "KOTO_HOME",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir);
    cmd.env("HOME", dir);
    cmd.env("KOTO_SESSIONS_BASE", dir.join("sessions"));
    // The template cache too, so `cache` names where koto compiles to.
    cmd.env("XDG_CACHE_HOME", dir.join("cache"));
    cmd
}

/// koto's compiled-template cache under `koto_cmd`.
fn cache(dir: &Path) -> PathBuf {
    dir.join("cache/koto")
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

/// Take `holds_recorded` off `anchor`'s header, as a previous release
/// would have written it.
fn strip_holds_mark(dir: &Path, anchor: &str) {
    let path = sessions(dir)
        .join(anchor)
        .join(format!("koto-{anchor}.state.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut head: Value = serde_json::from_str(&lines[0]).unwrap();
    head.as_object_mut().unwrap().remove("holds_recorded");
    lines[0] = head.to_string();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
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
    // An anchor opened as new records its holds, so the read is whole.
    assert_eq!(read["complete"], true);
    assert_eq!(read["stop"], Value::Null);
    assert_eq!(
        read["anchors"],
        json!([{ "name": "anchor-h1", "holds": "recorded" }])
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
            "state_title",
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
                "state_title": null,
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
    assert_eq!(out.stdout, "w1\tc\t3/5\tcurrent\n");

    // An anchor a previous release opened carries no mark.
    strip_holds_mark(dir, "anchor-h1");
    let out = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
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

    assert_eq!(read["complete"], true);

    let out = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
    assert_eq!(out.stdout, "");
}

// ===== The writer =====

fn pointer_path(dir: &Path, anchor: &str, workflow: &str) -> PathBuf {
    sessions(dir)
        .join(anchor)
        .join("ctx/koto/holds")
        .join(workflow)
}

fn init_under(dir: &Path, name: &str, anchor: &str) -> Out {
    init_with(dir, name, &[("KOTO_ANCHOR", anchor)])
}

/// `koto init` of `name` from the chain template with `env` set.
fn init_with(dir: &Path, name: &str, env: &[(&str, &str)]) -> Out {
    let template = dir.join("chain.md");
    run_env(
        dir,
        &["init", name, "--template", template.to_str().unwrap()],
        env,
    )
}

fn next_under(dir: &Path, name: &str, anchor: &str) -> Out {
    run_env(
        dir,
        &[
            "next",
            name,
            "--with-data",
            r#"{"status":"go"}"#,
            "--no-cleanup",
        ],
        &[("KOTO_ANCHOR", anchor)],
    )
}

#[test]
fn koto_init_under_an_anchor_writes_the_pointer_the_read_lists() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    let anchor_log = log_lines(dir, "anchor-h1").len();
    // The open's own events would hold the activity throttle shut under the
    // default idle period, so the init runs with a 1s period (a 100ms
    // throttle) once the open is 300ms old, and the first hold's activity
    // goes through.
    std::thread::sleep(std::time::Duration::from_millis(300));
    ok(
        init_with(
            dir,
            "w1",
            &[
                ("KOTO_ANCHOR", "anchor-h1"),
                ("KOTO_RETENTION_IDLE_PERIOD", "1s"),
            ],
        ),
        "init",
    );

    let path = pointer_path(dir, "anchor-h1", "w1");
    let meta = std::fs::metadata(&path).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        keys(&body),
        BTreeSet::from(["v", "holder_session_id", "at"])
    );
    assert_eq!(body["v"], 1);
    assert_eq!(body["holder_session_id"], header(dir, "w1")["session_id"]);
    let at = body["at"].as_str().unwrap();
    assert_eq!(at.len(), "2026-01-01T00:00:00.000Z".len(), "{at}");
    assert!(at.ends_with('Z'), "{at}");

    // The anchor is marked, and the first hold appended its activity and
    // nothing else.
    assert_eq!(header(dir, "anchor-h1")["holds_recorded"], true);
    let lines = log_lines(dir, "anchor-h1");
    assert_eq!(lines.len(), anchor_log + 1);
    assert_eq!(lines.last().unwrap()["type"], "anchor_activity");

    let read = workflows(dir, "h1");
    let w = &read["workflows"][0];
    assert_eq!(w["name"], "w1");
    assert_eq!(w["anchor"], "anchor-h1");
    assert_eq!(w["first_held_at"], at);
    assert_eq!(read["current"], "w1");

    // A tick that finds the pointer leaves it as it was.
    let bytes = std::fs::read(&path).unwrap();
    ok(next_under(dir, "w1", "anchor-h1"), "next");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn a_deleted_pointer_is_written_again_by_the_next_tick() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(init_under(dir, "w1", "anchor-h1"), "init");
    let path = pointer_path(dir, "anchor-h1", "w1");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(workflows(dir, "h1")["workflows"], json!([]));

    ok(next_under(dir, "w1", "anchor-h1"), "next");
    assert!(path.is_file());
    assert_eq!(workflows(dir, "h1")["workflows"][0]["name"], "w1");
}

#[test]
fn the_read_and_an_anchor_open_write_no_holds_area() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    let holds = sessions(dir).join("anchor-h1/ctx/koto/holds");
    assert!(!holds.exists());
    workflows(dir, "h1");
    let _ = run(dir, &["session", "workflows", "--harness-session", "h1"]);
    assert!(!holds.exists());
    // A continued open writes none either.
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "resume",
            ],
        ),
        "anchor open --source resume",
    );
    assert!(!holds.exists());
}

#[test]
fn the_holds_mark_does_not_change_status_or_origin_output() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(init_under(dir, "w1", "anchor-h1"), "init");
    let reads = [
        vec!["status", "anchor-h1"],
        vec!["session", "origin", "anchor-h1"],
        vec!["session", "origin", "w1"],
    ];
    let read_all = || -> Vec<(i32, String)> {
        reads
            .iter()
            .map(|args| {
                let out = run(dir, args);
                (out.code, out.stdout)
            })
            .collect()
    };
    let before = read_all();
    assert_eq!(before[1].0, 0, "{}", before[1].1);

    // The same anchor with the mark taken off its header reads the same.
    let path = sessions(dir).join("anchor-h1/koto-anchor-h1.state.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut head: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(head["holds_recorded"], true);
    head.as_object_mut().unwrap().remove("holds_recorded");
    lines[0] = head.to_string();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    assert_eq!(read_all(), before);
}

#[test]
fn a_symlinked_holds_area_is_left_alone_and_the_tick_succeeds() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let koto = sessions(dir).join("anchor-h1/ctx/koto");
    std::fs::create_dir_all(&koto).unwrap();
    std::os::unix::fs::symlink(&elsewhere, koto.join("holds")).unwrap();

    // A twin workspace with no symlink: the ticks print the same.
    let twin = setup();
    open(twin.path(), "h1");

    for d in [dir, twin.path()] {
        ok(init_under(d, "w1", "anchor-h1"), "init");
    }
    // Each output with its own workspace path written as `<ws>`.
    let outs: Vec<(i32, String, String)> = [dir, twin.path()]
        .into_iter()
        .map(|d| {
            let out = next_under(d, "w1", "anchor-h1");
            let ws = d.to_string_lossy().into_owned();
            (
                out.code,
                out.stdout.replace(&ws, "<ws>"),
                out.stderr.replace(&ws, "<ws>"),
            )
        })
        .collect();
    assert_eq!(outs[0].0, 0, "{}", outs[0].2);
    assert_eq!(outs[0], outs[1]);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(std::fs::symlink_metadata(koto.join("holds"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(pointer_path(twin.path(), "anchor-h1", "w1").is_file());
}

#[test]
fn a_hold_never_brings_back_a_removed_anchor_directory() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(init_under(dir, "w1", "anchor-h1"), "init");
    std::fs::remove_dir_all(sessions(dir).join("anchor-h1")).unwrap();
    let _ = next_under(dir, "w1", "anchor-h1");
    assert!(!sessions(dir).join("anchor-h1").exists());
}

/// What retention and `hierarchy` say about the store: the prune preview's
/// plan, what it would remove and each kept session's rule, and for each
/// named session its keepers and its members' edges.
fn retention_view(dir: &Path, names: &[&str]) -> Value {
    let prune: Value =
        serde_json::from_str(&ok(run(dir, &["session", "prune", "--all"]), "prune preview").stdout)
            .unwrap();
    let kept: Vec<Value> = prune["kept"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|k| json!([k["name"], k["rule"]]))
        .collect();
    let hierarchies: Vec<Value> = names
        .iter()
        .map(|name| {
            let h: Value = serde_json::from_str(
                &ok(
                    run(dir, &["session", "hierarchy", name, "--json"]),
                    "hierarchy",
                )
                .stdout,
            )
            .unwrap();
            let members: Vec<Value> = h["members"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|m| json!([m["name"], m["alive"], m["close_kind"], m["joined_by"]]))
                .collect();
            json!({ "kept": h["kept"], "keepers": h["keepers"], "members": members })
        })
        .collect();
    json!({
        "plan": prune["plan"],
        "remove": prune["remove"],
        "kept": kept,
        "hierarchies": hierarchies,
    })
}

#[test]
fn pointers_change_no_retention_verdict_prune_set_or_hierarchy_edge() {
    let tmp = setup();
    let dir = tmp.path();
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "startup",
                "--observed-key",
                "k1",
            ],
        ),
        "anchor open",
    );
    open(dir, "h2");
    ok(init_under(dir, "w1", "anchor-h1"), "init w1");
    ok(init_under(dir, "w2", "anchor-h2"), "init w2");
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "close",
                "--key=k1",
                "--harness-session=h1",
            ],
        ),
        "close",
    );
    // The closed anchor has no successor, so it is still the live anchor and
    // a tick after it closed writes its pointer again.
    std::fs::remove_file(pointer_path(dir, "anchor-h1", "w1")).unwrap();
    ok(
        run_env(
            dir,
            &["next", "w1", "--no-cleanup"],
            &[("KOTO_ANCHOR", "anchor-h1")],
        ),
        "next after close",
    );
    assert!(pointer_path(dir, "anchor-h1", "w1").is_file());
    assert!(pointer_path(dir, "anchor-h2", "w2").is_file());

    let names = ["w1", "w2", "anchor-h1", "anchor-h2"];
    let with_pointers = retention_view(dir, &names);
    for (anchor, wf) in [("anchor-h1", "w1"), ("anchor-h2", "w2")] {
        std::fs::remove_file(pointer_path(dir, anchor, wf)).unwrap();
    }
    assert_eq!(retention_view(dir, &names), with_pointers);
}

// ===== Several workflows and sessions =====
//
// These cases plant no pointer, except the one about a pointer with nothing
// behind it: `koto init` and `koto next` under `KOTO_ANCHOR` write them, so
// each `first_held_at` is the time koto took. Two koto processes run one
// after the other don't choose which millisecond they land in, so a case
// that asserts an order pauses between the commands that make it.

/// Long enough that two commands run one after the other land in different
/// milliseconds.
fn pause() {
    std::thread::sleep(std::time::Duration::from_millis(10));
}

fn names(read: &Value) -> Vec<&str> {
    read["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect()
}

/// The `at` koto wrote in `anchor`'s pointer to `workflow`.
fn pointer_at(dir: &Path, anchor: &str, workflow: &str) -> String {
    let body: Value =
        serde_json::from_slice(&std::fs::read(pointer_path(dir, anchor, workflow)).unwrap())
            .unwrap();
    body["at"].as_str().unwrap().to_string()
}

/// Tick `name` under `anchor` `times` times.
fn tick(dir: &Path, name: &str, anchor: &str, times: usize) {
    for _ in 0..times {
        ok(next_under(dir, name, anchor), "next");
    }
}

#[test]
fn workflows_list_in_start_order_and_current_follows_the_newest_live_move() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    // Named against the order they start in, so a sort by name fails.
    for name in ["zeta", "mid", "alpha"] {
        pause();
        ok(init_under(dir, name, "anchor-h1"), "init");
    }

    let read = workflows(dir, "h1");
    assert_eq!(names(&read), ["zeta", "mid", "alpha"]);
    for w in read["workflows"].as_array().unwrap() {
        let name = w["name"].as_str().unwrap();
        assert_eq!(w["anchor"], "anchor-h1", "{name}");
        assert_eq!(
            w["first_held_at"],
            pointer_at(dir, "anchor-h1", name),
            "{name}"
        );
    }
    // The last one started has the newest move so far.
    assert_eq!(read["current"], "alpha");

    // The first one started, ticked last, is current.
    pause();
    tick(dir, "mid", "anchor-h1", 1);
    pause();
    tick(dir, "zeta", "anchor-h1", 1);
    assert_eq!(workflows(dir, "h1")["current"], "zeta");

    // At its success terminal it is past, and current moves to the live
    // workflow with the next newest move. The order doesn't change.
    tick(dir, "zeta", "anchor-h1", 3);
    let read = workflows(dir, "h1");
    assert_eq!(names(&read), ["zeta", "mid", "alpha"]);
    assert_eq!(read["workflows"][0]["current_state"], "e");
    assert_eq!(read["workflows"][0]["terminal"], true);
    assert_eq!(read["current"], "mid");

    // With every workflow terminal, nothing is current.
    tick(dir, "mid", "anchor-h1", 3);
    tick(dir, "alpha", "anchor-h1", 4);
    let read = workflows(dir, "h1");
    assert_eq!(names(&read), ["zeta", "mid", "alpha"]);
    for w in read["workflows"].as_array().unwrap() {
        assert_eq!(w["terminal"], true, "{}", w["name"]);
    }
    assert_eq!(read["current"], Value::Null);
}

#[test]
fn a_successor_anchor_lists_with_the_one_before_it_in_family_order() {
    let tmp = setup();
    let dir = tmp.path();
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "startup",
                "--observed-key",
                "k1",
            ],
        ),
        "anchor open",
    );
    // Named against the order they start in, so a sort by name fails.
    ok(init_under(dir, "zeta", "anchor-h1"), "init zeta");
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "close",
                "--key=k1",
                "--harness-session=h1",
            ],
        ),
        "close",
    );
    // The family's first anchor reads closed, so the next open is its
    // successor.
    open(dir, "h1");
    assert!(sessions(dir)
        .join("anchor-h1-s2/koto-anchor-h1-s2.state.jsonl")
        .is_file());

    // A shell that still names the closed anchor holds through its
    // successor, the live anchor, so `zeta` gains a pointer there; the
    // closed anchor keeps the one it got before it closed and gains nothing.
    pause();
    tick(dir, "zeta", "anchor-h1", 1);
    assert!(pointer_path(dir, "anchor-h1-s2", "zeta").is_file());
    assert_ne!(
        pointer_at(dir, "anchor-h1", "zeta"),
        pointer_at(dir, "anchor-h1-s2", "zeta")
    );
    pause();
    ok(init_under(dir, "alpha", "anchor-h1-s2"), "init alpha");

    let read = workflows(dir, "h1");
    let anchors: Vec<&str> = read["anchors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(anchors, ["anchor-h1", "anchor-h1-s2"]);
    // `zeta` lists once, under the earliest anchor that holds it.
    assert_eq!(names(&read), ["zeta", "alpha"]);
    let zeta = &read["workflows"][0];
    assert_eq!(zeta["anchor"], "anchor-h1");
    assert_eq!(zeta["first_held_at"], pointer_at(dir, "anchor-h1", "zeta"));
    let alpha = &read["workflows"][1];
    assert_eq!(alpha["anchor"], "anchor-h1-s2");
    assert_eq!(
        alpha["first_held_at"],
        pointer_at(dir, "anchor-h1-s2", "alpha")
    );
    assert_eq!(read["current"], "alpha");
}

#[test]
fn a_workflow_first_held_by_a_closed_anchor_with_no_successor_lists_complete() {
    let tmp = setup();
    let dir = tmp.path();
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "startup",
                "--observed-key",
                "k1",
            ],
        ),
        "anchor open",
    );
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "close",
                "--key=k1",
                "--harness-session=h1",
            ],
        ),
        "close",
    );
    // No open follows the close, so the closed anchor is the family's only
    // one and the live anchor for a shell that still names it.
    assert!(!sessions(dir).join("anchor-h1-s2").exists());
    let anchor_log = log_lines(dir, "anchor-h1").len();
    // As in the first case above: a 1s idle period (a 100ms throttle) once
    // the open is 300ms old, so the hold's activity goes through.
    std::thread::sleep(std::time::Duration::from_millis(300));
    ok(
        init_with(
            dir,
            "w1",
            &[
                ("KOTO_ANCHOR", "anchor-h1"),
                ("KOTO_RETENTION_IDLE_PERIOD", "1s"),
            ],
        ),
        "init",
    );

    // The pointer sits beside the activity event, in the closed anchor.
    assert!(pointer_path(dir, "anchor-h1", "w1").is_file());
    let lines = log_lines(dir, "anchor-h1");
    assert_eq!(lines.len(), anchor_log + 1);
    assert_eq!(lines.last().unwrap()["type"], "anchor_activity");

    let read = workflows(dir, "h1");
    assert_eq!(names(&read), ["w1"]);
    assert_eq!(read["workflows"][0]["anchor"], "anchor-h1");
    assert_eq!(
        read["workflows"][0]["first_held_at"],
        pointer_at(dir, "anchor-h1", "w1")
    );
    assert_eq!(read["anchors"][0]["holds"], "recorded");
    assert_eq!(read["stop"], Value::Null);
    assert_eq!(read["complete"], true);
}

#[test]
fn two_harness_sessions_read_apart() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "demo");
    open(dir, "other");
    // Demo's two are named against the order they start in, so a sort by
    // name fails here too.
    for (name, anchor) in [
        ("dz", "anchor-demo"),
        ("o1", "anchor-other"),
        ("da", "anchor-demo"),
    ] {
        pause();
        ok(init_under(dir, name, anchor), "init");
    }
    pause();
    tick(dir, "dz", "anchor-demo", 1);
    // The other session's workflow moves last.
    pause();
    tick(dir, "o1", "anchor-other", 1);

    // Which workflows a read lists, in what order, which is current and
    // which anchors it walked. The anchors' `holds` and the read's
    // completeness are left out: they describe the anchors, not which
    // session a workflow belongs to.
    let listing = |read: &Value| -> Value {
        let anchors: Vec<Value> = read["anchors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].clone())
            .collect();
        json!({
            "workflows": read["workflows"],
            "current": read["current"],
            "anchors": anchors,
        })
    };
    let demo = listing(&workflows(dir, "demo"));
    assert_eq!(names(&demo), ["dz", "da"]);
    assert_eq!(demo["current"], "dz");
    assert_eq!(demo["anchors"], json!(["anchor-demo"]));
    let other = listing(&workflows(dir, "other"));
    assert_eq!(names(&other), ["o1"]);
    assert_eq!(other["current"], "o1");
    assert_eq!(other["anchors"], json!(["anchor-other"]));

    // The case about a pointer with nothing behind it, the one pointer
    // these cases plant. It sits here because it needs a workflow another
    // session holds. A pointer under demo's anchor for `o1`, dated before
    // anything demo held, has no held-by link behind it: demo still lists
    // none of it, and the other session still lists `o1` under its own
    // anchor.
    assert!(!sessions(dir)
        .join("o1/ctx/koto/links/held-by/anchor-demo")
        .exists());
    let o1_id = header(dir, "o1")["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    plant_pointer(dir, "anchor-demo", "o1", &o1_id, "2026-01-01T00:00:00.000Z");
    let after = listing(&workflows(dir, "demo"));
    assert!(!names(&after).contains(&"o1"));
    assert_eq!(after, demo);
    let after = listing(&workflows(dir, "other"));
    assert_eq!(after, other);
    assert_eq!(after["workflows"][0]["anchor"], "anchor-other");
    assert_eq!(
        after["workflows"][0]["first_held_at"],
        pointer_at(dir, "anchor-other", "o1")
    );
}

// ===== Damaged, removed and earlier data =====
//
// Each case asserts only the fields it is about, so later work on limits
// and on the bucket read doesn't have to rewrite them.

/// The entry for `name` in `read`.
fn entry<'a>(read: &'a Value, name: &str) -> &'a Value {
    read["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["name"] == name)
        .unwrap_or_else(|| panic!("{name} isn't listed: {read}"))
}

/// The compiled template `name`'s log records.
fn compiled_template(dir: &Path, name: &str) -> PathBuf {
    let init = log_lines(dir, name)
        .into_iter()
        .find(|e| e["type"] == "workflow_initialized")
        .unwrap();
    PathBuf::from(init["payload"]["template_path"].as_str().unwrap())
}

/// `a` and `b` held by `anchor-h1`, each on its own compiled template, with
/// `a` ticked last so that, undamaged, it is current.
fn two_held(dir: &Path) {
    // A body of its own, so `a`'s compiled template isn't `b`'s.
    let own = TEMPLATE.replace("\nA.\n", "\nA, on its own template.\n");
    std::fs::write(dir.join("chain-a.md"), own).unwrap();
    open(dir, "h1");
    let template = dir.join("chain-a.md");
    ok(
        run_env(
            dir,
            &["init", "a", "--template", template.to_str().unwrap()],
            &[("KOTO_ANCHOR", "anchor-h1")],
        ),
        "init a",
    );
    pause();
    ok(init_under(dir, "b", "anchor-h1"), "init b");
    pause();
    tick(dir, "b", "anchor-h1", 1);
    pause();
    tick(dir, "a", "anchor-h1", 1);
    assert_ne!(compiled_template(dir, "a"), compiled_template(dir, "b"));
    assert_eq!(workflows(dir, "h1")["current"], "a");
}

#[test]
fn a_family_opened_by_this_release_is_complete() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let read = workflows(dir, "h1");
    assert_eq!(read["anchors"][0]["holds"], "recorded");
    assert_eq!(read["stop"], Value::Null);
    assert_eq!(read["complete"], true);
}

#[test]
fn a_reopened_anchor_predates_the_record() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(run(dir, &["session", "cleanup", "anchor-h1"]), "cleanup");
    ok(
        run(
            dir,
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "compact",
            ],
        ),
        "anchor open --source compact",
    );
    assert_eq!(header(dir, "anchor-h1").get("holds_recorded"), None);
    let read = workflows(dir, "h1");
    assert_eq!(read["anchors"][0]["holds"], "predates_record");
    assert_eq!(read["stop"], "pointers_predate_record");
    assert_eq!(read["complete"], false);
}

#[test]
fn a_damaged_template_lists_the_workflow_partial_and_leaves_the_rest() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let b_before = entry(&workflows(dir, "h1"), "b").clone();
    let compiled = compiled_template(dir, "a");
    let original = std::fs::read(&compiled).unwrap();

    for what in ["deleted", "invalid JSON", "over 32 MiB"] {
        match what {
            "deleted" => std::fs::remove_file(&compiled).unwrap(),
            "invalid JSON" => std::fs::write(&compiled, "{").unwrap(),
            _ => {
                let mut big = original.clone();
                big.resize((32 << 20) + 1, b' ');
                std::fs::write(&compiled, big).unwrap()
            }
        }
        let read = workflows(dir, "h1");
        let a = entry(&read, "a");
        assert_eq!(a["read"], "partial", "{what}: {a}");
        assert_eq!(a["unreadable"], json!(["template"]), "{what}");
        assert_eq!(a["current_state"], "b", "{what}");
        assert_eq!(a["transitions"].as_array().map(Vec::len), Some(2), "{what}");
        assert_eq!(a["position"]["state"], "unknown", "{what}");
        assert_eq!(entry(&read, "b"), &b_before, "{what}");
        assert_eq!(read["current"], "b", "{what}");
        std::fs::write(&compiled, &original).unwrap();
    }
}

#[test]
fn a_damaged_log_or_link_names_the_part_and_is_never_current() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let b_before = entry(&workflows(dir, "h1"), "b").clone();

    let link = sessions(dir).join("a/ctx/koto/links/held-by/anchor-h1");
    let link_body = std::fs::read(&link).unwrap();
    std::fs::write(&link, "{").unwrap();
    let read = workflows(dir, "h1");
    let a = entry(&read, "a");
    assert_eq!(a["read"], "partial");
    assert_eq!(a["unreadable"], json!(["link"]));
    assert_eq!(entry(&read, "b"), &b_before);
    assert_eq!(read["current"], "b");
    std::fs::write(&link, link_body).unwrap();

    let log = sessions(dir).join("a/koto-a.state.jsonl");
    std::fs::write(&log, "not a log\n").unwrap();
    let read = workflows(dir, "h1");
    let a = entry(&read, "a");
    assert_eq!(a["read"], "partial");
    assert_eq!(a["unreadable"], json!(["log"]));
    assert_eq!(entry(&read, "b"), &b_before);
    assert_eq!(read["current"], "b");
}

#[test]
fn a_removed_workflow_takes_its_finished_record_only_when_it_names_the_held_session() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    // Lone, so koto removes it at its terminal: its held-by link is the
    // only edge it has.
    drop_held_by(dir, "b");
    // From `b` to `d`, kept; then to `e`, the terminal, without the flag.
    for _ in 0..2 {
        go(dir, "b");
    }
    ok(
        run(dir, &["next", "b", "--with-data", r#"{"status":"go"}"#]),
        "next to the terminal",
    );
    assert!(!sessions(dir).join("b").exists(), "koto kept b");
    let record_path = sessions(dir).join(".finished/b.json");
    let record: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();

    let read = workflows(dir, "h1");
    let b = entry(&read, "b");
    assert_eq!(b["read"], "removed");
    assert_eq!(b["current_state"], "e");
    assert_eq!(b["terminal"], true);
    assert_eq!(b["finished_at"], record["finished_at"]);
    assert_ne!(read["current"], "b");

    // A record for another session of the name, or one naming another
    // name, says nothing about the session the pointer held.
    let original = std::fs::read(&record_path).unwrap();
    let mut other = record.clone();
    other["session_id"] = json!("another-session");
    let mut renamed = record.clone();
    renamed["name"] = json!("c");
    for planted in [other, renamed] {
        std::fs::write(&record_path, planted.to_string()).unwrap();
        let b = entry(&workflows(dir, "h1"), "b").clone();
        assert_eq!(b["read"], "removed");
        assert_eq!(b["current_state"], Value::Null);
        assert_eq!(b["terminal"], Value::Null);
        assert_eq!(b["finished_at"], Value::Null);
    }
    std::fs::write(&record_path, original).unwrap();

    // No record at all.
    std::fs::remove_file(&record_path).unwrap();
    let b = entry(&workflows(dir, "h1"), "b").clone();
    assert_eq!(b["read"], "removed");
    assert_eq!(b["current_state"], Value::Null);
    assert_eq!(b["terminal"], Value::Null);
    assert_eq!(b["finished_at"], Value::Null);
}

#[test]
fn a_workflow_created_again_under_its_name_is_held_from_its_creation() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(init_under(dir, "w", "anchor-h1"), "init w");
    let first_id = header(dir, "w")["session_id"].clone();
    pause();
    ok(init_under(dir, "x", "anchor-h1"), "init x");
    pause();
    ok(run(dir, &["session", "cleanup", "w"]), "cleanup w");
    pause();
    ok(init_under(dir, "w", "anchor-h1"), "init w again");
    let again = header(dir, "w");
    assert_ne!(again["session_id"], first_id);
    // The tick found the old pointer and left it: it still names the first
    // session.
    let pointer: Value =
        serde_json::from_slice(&std::fs::read(pointer_path(dir, "anchor-h1", "w")).unwrap())
            .unwrap();
    assert_eq!(pointer["holder_session_id"], first_id);

    let read = workflows(dir, "h1");
    assert_eq!(names(&read), ["x", "w"]);
    assert_eq!(entry(&read, "w")["first_held_at"], again["created_at"]);
    assert_eq!(entry(&read, "w")["session_id"], again["session_id"]);
}

#[test]
fn a_store_the_previous_release_left_reads_the_stop_until_a_tick_records_a_hold() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    ok(init_under(dir, "r", "anchor-h1"), "init r");
    ok(init_under(dir, "f", "anchor-h1"), "init f");
    for _ in 0..4 {
        go(dir, "f");
    }
    // As the previous release left it: an unmarked anchor and no pointers.
    strip_holds_mark(dir, "anchor-h1");
    std::fs::remove_dir_all(sessions(dir).join("anchor-h1/ctx/koto/holds")).unwrap();

    let read = workflows(dir, "h1");
    assert_eq!(read["complete"], false);
    assert_eq!(read["stop"], "pointers_predate_record");
    assert_eq!(read["workflows"], json!([]));

    ok(next_under(dir, "r", "anchor-h1"), "next r");
    let read = workflows(dir, "h1");
    // r is listed; f, never ticked again, is still only covered by the stop.
    assert_eq!(names(&read), ["r"]);
    assert_eq!(read["stop"], "pointers_predate_record");

    // An anchor opened under this release has no stop.
    open(dir, "h2");
    ok(init_under(dir, "s", "anchor-h2"), "init s");
    assert_eq!(workflows(dir, "h2")["stop"], Value::Null);
}

#[test]
fn an_anchor_whose_log_is_invalid_exits_3() {
    let tmp = setup();
    let dir = tmp.path();
    open(dir, "h1");
    std::fs::write(
        sessions(dir).join("anchor-h1/koto-anchor-h1.state.jsonl"),
        "not a log\n",
    )
    .unwrap();
    for json in [true, false] {
        let mut args = vec!["session", "workflows", "--harness-session", "h1"];
        if json {
            args.push("--json");
        }
        let out = run(dir, &args);
        assert_eq!(out.code, 3, "{}\n{}", out.stdout, out.stderr);
        assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
        let body: Value = serde_json::from_str(out.stderr.trim()).unwrap();
        assert_eq!(keys(&body), BTreeSet::from(["error", "command"]));
        assert_eq!(body["command"], "session workflows");
    }
}

// ===== The writer on the cloud backend =====

const BUCKET: &str = "koto-holds";

/// The remote prefix koto derives for a workspace.
fn prefix_of(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = std::fs::canonicalize(dir).unwrap();
    hex::encode(Sha256::digest(canonical.to_string_lossy().as_bytes()))[..16].to_string()
}

/// koto on the cloud backend against `s3`, from an empty environment: a
/// scratch `HOME` and the workspace `ws`.
fn cloud_run(s3: &fake_s3::FakeS3, home: &Path, ws: &Path, args: &[&str], anchor: &str) -> Out {
    let mut cmd = koto_command::koto();
    cmd.env_clear()
        .current_dir(ws)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint())
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
        .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
        .args(args);
    if !anchor.is_empty() {
        cmd.env("KOTO_ANCHOR", anchor);
    }
    let output = cmd.output().unwrap();
    Out {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

#[test]
fn on_the_cloud_backend_the_pointer_is_one_put_and_a_tick_one_listing() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let root = TempDir::new().unwrap();
    let mk = |p: PathBuf| {
        std::fs::create_dir_all(&p).unwrap();
        std::fs::canonicalize(p).unwrap()
    };
    let home = mk(root.path().join("home"));
    let ws = mk(root.path().join("ws"));
    std::fs::write(ws.join("chain.md"), TEMPLATE).unwrap();
    let run = |args: &[&str], anchor: &str| cloud_run(&s3, &home, &ws, args, anchor);

    ok(
        run(
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "startup",
            ],
            "",
        ),
        "anchor open",
    );
    s3.clear_requests();
    ok(
        run(&["init", "w1", "--template", "chain.md"], "anchor-h1"),
        "init",
    );

    let p = prefix_of(&ws);
    let key = format!("{p}/anchor-h1/ctx/koto/holds/{p}/w1");
    let holds_requests = |s3: &fake_s3::FakeS3| -> Vec<fake_s3::Request> {
        s3.requests()
            .into_iter()
            .filter(|r| {
                r.key.contains("/ctx/koto/holds/")
                    || r.list_prefix
                        .as_deref()
                        .is_some_and(|l| l.contains("/ctx/koto/holds"))
            })
            .collect()
    };
    let puts = holds_requests(&s3);
    assert_eq!(puts.len(), 1, "{puts:?}");
    assert_eq!(
        (puts[0].method.as_str(), puts[0].key.as_str()),
        ("PUT", key.as_str())
    );
    let body = s3.object(&key).unwrap();
    let mirror = home.join(".koto/sessions/anchor-h1/ctx/koto/holds/w1");
    assert_eq!(std::fs::read(&mirror).unwrap(), body);
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        keys(&parsed),
        BTreeSet::from(["v", "holder_session_id", "at"])
    );

    // A tick compares the anchor's pointers with the bucket, which is one
    // listing (with a check window of 0, as here, every tick does), and
    // writes nothing.
    s3.clear_requests();
    ok(
        run(
            &[
                "next",
                "w1",
                "--with-data",
                r#"{"status":"go"}"#,
                "--no-cleanup",
            ],
            "anchor-h1",
        ),
        "next",
    );
    let asked: Vec<_> = holds_requests(&s3)
        .into_iter()
        .map(|r| (r.method, r.list_prefix))
        .collect();
    let listing = format!("{p}/anchor-h1/ctx/koto/holds/");
    assert_eq!(asked, [("GET".to_string(), Some(listing))]);
    assert_eq!(std::fs::read(&mirror).unwrap(), body);
    assert_eq!(s3.object(&key).unwrap(), body);
}

#[test]
fn on_the_cloud_backend_the_read_lists_what_the_bucket_holds() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let root = TempDir::new().unwrap();
    let mk = |p: PathBuf| {
        std::fs::create_dir_all(&p).unwrap();
        std::fs::canonicalize(p).unwrap()
    };
    let home = mk(root.path().join("home"));
    let ws = mk(root.path().join("ws"));
    std::fs::write(ws.join("chain.md"), TEMPLATE).unwrap();
    let run = |args: &[&str], anchor: &str| cloud_run(&s3, &home, &ws, args, anchor);
    ok(
        run(
            &[
                "session",
                "anchor",
                "open",
                "--harness-session",
                "h1",
                "--source",
                "startup",
            ],
            "",
        ),
        "anchor open",
    );
    ok(
        run(&["init", "w1", "--template", "chain.md"], "anchor-h1"),
        "init",
    );

    // The mirror's copy of the workflow is gone: only the bucket has it.
    std::fs::remove_dir_all(home.join(".koto/sessions/w1")).unwrap();
    s3.clear_requests();
    let out = ok(
        run(
            &["session", "workflows", "--harness-session", "h1", "--json"],
            "",
        ),
        "workflows",
    );
    let read: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(read["store"], "bucket");
    assert_eq!(read["complete"], true, "{read}");
    assert_eq!(names(&read), ["w1"]);
    assert_eq!(read["workflows"][0]["read"], "ok", "{read}");
    assert_eq!(read["current"], "w1");

    // The holds area is listed in the bucket, under this workspace's prefix,
    // and the read writes nothing there.
    let p = prefix_of(&ws);
    let requests = s3.requests();
    let holds = format!("{p}/anchor-h1/ctx/koto/holds/");
    assert!(
        requests
            .iter()
            .any(|r| r.list_prefix.as_deref() == Some(holds.as_str())),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|r| !matches!(r.method.as_str(), "PUT" | "POST" | "DELETE")),
        "{requests:?}"
    );

    // The bucket's copy ends in part of an event.
    let key = format!("{p}/w1/koto-w1.state.jsonl");
    let mut log = s3.object(&key).unwrap();
    log.extend_from_slice(br#"{"seq":9,"timesta"#);
    s3.put(&key, &log);
    let out = ok(
        run(
            &["session", "workflows", "--harness-session", "h1", "--json"],
            "",
        ),
        "workflows",
    );
    let read: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(read["complete"], false, "{read}");
    assert_eq!(read["stop"], "truncated_tail", "{read}");
    assert_eq!(read["current"], "w1", "{read}");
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

// ===== Hostile and oversized stores =====

/// Apply `edit` to every event of `name`'s log, the header left alone.
fn rewrite_events(dir: &Path, name: &str, edit: impl Fn(&mut Value)) {
    let path = sessions(dir)
        .join(name)
        .join(format!("koto-{name}.state.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for line in lines.iter_mut().skip(1) {
        let mut event: Value = serde_json::from_str(line).unwrap();
        edit(&mut event);
        *line = event.to_string();
    }
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

/// Record `path` as `name`'s template.
fn set_template_path(dir: &Path, name: &str, path: &str) {
    rewrite_events(dir, name, |event| {
        if event["type"] == "workflow_initialized" {
            event["payload"]["template_path"] = json!(path);
        }
    });
}

/// Both forms of the read of `harness`, exit 0, with stderr empty: the
/// JSON, and the JSON and text output together.
fn both_forms(dir: &Path, harness: &str) -> (Value, String) {
    let read = workflows(dir, harness);
    let text = ok(
        run(dir, &["session", "workflows", "--harness-session", harness]),
        "text form",
    );
    assert!(text.stderr.is_empty(), "{}", text.stderr);
    (read.clone(), format!("{read}\n{}", text.stdout))
}

#[test]
fn a_template_path_outside_the_cache_is_never_opened_or_echoed() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let compiled = compiled_template(dir, "a");
    assert!(compiled.starts_with(cache(dir)), "{}", compiled.display());
    let file = compiled.file_name().unwrap().to_str().unwrap().to_string();
    let b_before = entry(&workflows(dir, "h1"), "b").clone();

    // Inside the cache, each a thing that isn't a regular file there.
    let fifo = cache(dir).join("fifo.json");
    let cpath = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    let a_dir = cache(dir).join("dir.json");
    std::fs::create_dir(&a_dir).unwrap();
    let out = cache(dir).join("out.json");
    std::os::unix::fs::symlink("/etc/hosts", &out).unwrap();
    // A `..` that comes back to the real template is refused all the same.
    let dotted = format!("{}/../koto/{file}", cache(dir).display());

    for planted in [
        "/etc/hosts".to_string(),
        dotted,
        out.display().to_string(),
        fifo.display().to_string(),
        a_dir.display().to_string(),
        "relative/t.json".to_string(),
    ] {
        set_template_path(dir, "a", &planted);
        let (read, output) = both_forms(dir, "h1");
        let a = entry(&read, "a");
        assert_eq!(a["read"], "partial", "{planted}: {a}");
        assert_eq!(a["unreadable"], json!(["template"]), "{planted}");
        assert_eq!(a["position"]["state"], "unknown", "{planted}");
        assert_eq!(entry(&read, "b"), &b_before, "{planted}");
        assert_eq!(read["current"], "b", "{planted}");
        assert!(!output.contains(&planted), "{planted} echoed: {output}");
        assert!(!output.contains("/etc/hosts"), "{output}");
    }

    set_template_path(dir, "a", compiled.to_str().unwrap());
    assert_eq!(entry(&workflows(dir, "h1"), "a")["read"], "ok");
}

#[test]
fn a_session_keeps_its_own_template_copy_readable() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let compiled = compiled_template(dir, "a");
    let file = compiled.file_name().unwrap();
    // As an imported session keeps it: the recorded cache path is gone,
    // and the copy sits beside the log under its content hash.
    std::fs::copy(&compiled, sessions(dir).join("a").join(file)).unwrap();
    std::fs::remove_file(&compiled).unwrap();
    let a = entry(&workflows(dir, "h1"), "a").clone();
    assert_eq!(a["read"], "ok", "{a}");
    assert_eq!(a["position"]["state"], "with_total");
}

#[test]
fn refused_holds_entries_are_counted_and_a_symlinked_holds_area_exits_3() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let before = workflows(dir, "h1");
    assert_eq!(before["complete"], true);

    let holds = sessions(dir).join("anchor-h1/ctx/koto/holds");
    let good = std::fs::read(holds.join("a")).unwrap();
    // Names no session can have; `../x` can't be a file name at all.
    for bad in ["has space", "9digit-first", "set~aside"] {
        std::fs::write(holds.join(bad), &good).unwrap();
    }
    // Valid names whose bodies are refused.
    std::fs::write(holds.join("big"), vec![b' '; 5 * 1024]).unwrap();
    std::fs::write(holds.join("garbled"), "{").unwrap();
    std::os::unix::fs::symlink(holds.join("a"), holds.join("linked")).unwrap();

    let (read, _) = both_forms(dir, "h1");
    assert_eq!(read["refused"], 6);
    assert_eq!(read["complete"], false);
    assert_eq!(read["stop"], Value::Null);
    assert_eq!(read["workflows"], before["workflows"]);
    let text = ok(
        run(dir, &["session", "workflows", "--harness-session", "h1"]),
        "text",
    );
    assert!(
        text.stdout.ends_with("incomplete: 6 refused\n"),
        "{}",
        text.stdout
    );

    // A symlinked holds area is never followed: the read fails.
    let real = sessions(dir).join("anchor-h1/ctx/koto/holds-real");
    std::fs::rename(&holds, &real).unwrap();
    std::os::unix::fs::symlink(&real, &holds).unwrap();
    for json in [true, false] {
        let mut args = vec!["session", "workflows", "--harness-session", "h1"];
        if json {
            args.push("--json");
        }
        let out = run(dir, &args);
        assert_eq!(out.code, 3, "{}\n{}", out.stdout, out.stderr);
        assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
        let body: Value = serde_json::from_str(out.stderr.trim()).unwrap();
        assert_eq!(keys(&body), BTreeSet::from(["error", "command"]));
    }
}

/// Takes away `name`'s held-by links as if koto never wrote them: the link
/// files and their keys in the session's context manifest. A key left
/// listed with its file gone reads as a damaged context, and koto keeps a
/// session with a damaged context at its terminal.
fn drop_held_by(dir: &Path, name: &str) {
    let ctx = sessions(dir).join(name).join("ctx");
    std::fs::remove_dir_all(ctx.join("koto/links/held-by")).unwrap();
    let path = ctx.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let keys = manifest["keys"]
        .as_object_mut()
        .expect("the context manifest has keys");
    let before = keys.len();
    keys.retain(|key, _| !key.starts_with("koto/links/held-by/"));
    assert!(
        keys.len() < before,
        "{name}'s manifest lists no held-by link"
    );
    std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

/// `two_held`, with `b` run to its terminal and removed, leaving its
/// finished record. The record's path.
fn b_removed(dir: &Path) -> PathBuf {
    two_held(dir);
    drop_held_by(dir, "b");
    for _ in 0..2 {
        go(dir, "b");
    }
    ok(
        run(dir, &["next", "b", "--with-data", r#"{"status":"go"}"#]),
        "next to the terminal",
    );
    assert!(!sessions(dir).join("b").exists(), "koto kept b");
    sessions(dir).join(".finished/b.json")
}

#[test]
fn a_finished_record_that_cant_be_used_is_refused_and_a_missing_one_is_not() {
    let tmp = setup();
    let dir = tmp.path();
    let record_path = b_removed(dir);
    let original = std::fs::read(&record_path).unwrap();
    let record: Value = serde_json::from_slice(&original).unwrap();
    let records = sessions(dir).join(".finished");
    let aside = dir.join("aside");
    std::fs::create_dir(&aside).unwrap();

    let mut big = record.clone();
    big["pad"] = json!("x".repeat(65 * 1024));
    let mut renamed = record.clone();
    renamed["name"] = json!("c");
    let plant = |what: &str| match what {
        "over 64 KiB" => std::fs::write(&record_path, big.to_string()).unwrap(),
        "not JSON" => std::fs::write(&record_path, "{").unwrap(),
        "naming another workflow" => std::fs::write(&record_path, renamed.to_string()).unwrap(),
        "a symlinked record" => {
            std::fs::write(aside.join("b.json"), &original).unwrap();
            std::fs::remove_file(&record_path).unwrap();
            std::os::unix::fs::symlink(aside.join("b.json"), &record_path).unwrap();
        }
        _ => {
            let real = dir.join("finished-real");
            std::fs::rename(&records, &real).unwrap();
            std::os::unix::fs::symlink(&real, &records).unwrap();
        }
    };
    let restore = |what: &str| {
        if what == "a symlinked .finished" {
            std::fs::remove_file(&records).unwrap();
            std::fs::rename(dir.join("finished-real"), &records).unwrap();
        } else {
            let _ = std::fs::remove_file(&record_path);
            std::fs::write(&record_path, &original).unwrap();
        }
    };

    for what in [
        "over 64 KiB",
        "not JSON",
        "naming another workflow",
        "a symlinked record",
        "a symlinked .finished",
    ] {
        plant(what);
        let read = workflows(dir, "h1");
        let b = entry(&read, "b");
        assert_eq!(b["read"], "removed", "{what}");
        assert_eq!(b["current_state"], Value::Null, "{what}");
        assert_eq!(b["finished_at"], Value::Null, "{what}");
        assert_eq!(read["refused"], 1, "{what}");
        assert_eq!(read["complete"], false, "{what}");
        restore(what);
    }

    // A record for another session of the name is Ok, used for nothing.
    let mut other = record.clone();
    other["session_id"] = json!("another-session");
    std::fs::write(&record_path, other.to_string()).unwrap();
    let read = workflows(dir, "h1");
    assert_eq!(entry(&read, "b")["finished_at"], Value::Null);
    assert_eq!(read["refused"], 0);

    // No record at all: nulls, nothing counted.
    std::fs::remove_file(&record_path).unwrap();
    let read = workflows(dir, "h1");
    assert_eq!(entry(&read, "b")["finished_at"], Value::Null);
    assert_eq!(read["refused"], 0);
    assert_eq!(read["complete"], true);
}

#[test]
fn results_payloads_and_context_values_never_reach_the_output() {
    let tmp = setup();
    let dir = tmp.path();
    let record_path = b_removed(dir);
    let mut record: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    record["result"] = json!({"summary": "RESULT-MARKER"});
    record["execution_dir"] = json!("/EXECDIR-MARKER");
    std::fs::write(&record_path, record.to_string()).unwrap();

    std::fs::write(dir.join("note.txt"), "CONTEXT-MARKER").unwrap();
    ok(
        run(
            dir,
            &["context", "add", "a", "note", "--from-file", "note.txt"],
        ),
        "context add",
    );
    rewrite_events(dir, "a", |event| {
        if event["type"] == "evidence_submitted" {
            event["payload"]["fields"]["status"] = json!("EVIDENCE-MARKER");
        }
    });
    assert!(log_lines(dir, "a")
        .iter()
        .any(|e| e["type"] == "evidence_submitted"));

    let (read, output) = both_forms(dir, "h1");
    assert_eq!(entry(&read, "b")["read"], "removed");
    assert_eq!(entry(&read, "a")["read"], "ok");
    for marker in [
        "RESULT-MARKER",
        "EXECDIR-MARKER",
        "CONTEXT-MARKER",
        "EVIDENCE-MARKER",
    ] {
        assert!(!output.contains(marker), "{marker}: {output}");
    }
}

/// The library's read of `harness` on the store under `dir`, with
/// `limits`.
fn library_read(dir: &Path, harness: &str, limits: Limits) -> WorkflowsRead {
    let source = LocalDirSource::new(sessions(dir))
        .unwrap()
        .with_template_cache(cache(dir));
    let mut opts = WorkflowsOptions::default();
    opts.limits = limits;
    chain::session_workflows(&source, harness, opts).unwrap()
}

/// Asserts each entry `limited` lists is, field for field, the one
/// `unlimited` lists under its name.
fn assert_entries_match(limited: &WorkflowsRead, unlimited: &WorkflowsRead, what: &str) {
    for entry in &limited.workflows {
        let whole = unlimited
            .workflows
            .iter()
            .find(|w| w.name == entry.name)
            .unwrap_or_else(|| panic!("{what}: {} isn't in the unlimited read", entry.name));
        assert_eq!(entry, whole, "{what}");
    }
}

#[test]
fn a_limited_library_read_lists_each_entry_as_the_unlimited_read_does() {
    let tmp = setup();
    let dir = tmp.path();
    b_removed(dir);
    pause();
    ok(init_under(dir, "c", "anchor-h1"), "init c");
    let unlimited = library_read(dir, "h1", Limits::default());
    assert_eq!(unlimited.workflows.len(), 3);
    assert_eq!(unlimited.stop, None);

    // Three objects: the anchor's log, the name its successor would have,
    // and the holds listing. No pointer body fits.
    let mut limits = Limits::default();
    limits.requests = 3;
    let got = library_read(dir, "h1", limits);
    assert_eq!(got.stop, Some(chain::Stop::RequestBudget));
    assert_eq!(got.current, None);
    assert!(!got.complete);
    assert_entries_match(&got, &unlimited, "requests 3");

    let mut reached = false;
    for requests in 0..256 {
        let mut limits = Limits::default();
        limits.requests = requests;
        let got = library_read(dir, "h1", limits);
        assert_entries_match(&got, &unlimited, &format!("requests {requests}"));
        if got == unlimited {
            reached = true;
            break;
        }
        assert_eq!(
            got.stop,
            Some(chain::Stop::RequestBudget),
            "requests {requests}"
        );
    }
    assert!(reached);

    for shift in 0..24 {
        let mut limits = Limits::default();
        limits.bytes = 1 << shift;
        let got = library_read(dir, "h1", limits);
        assert_entries_match(&got, &unlimited, &format!("bytes {}", 1u64 << shift));
        if got != unlimited {
            assert_eq!(got.stop, Some(chain::Stop::RequestBudget));
        }
    }

    let mut limits = Limits::default();
    limits.pointers_per_holder = 1;
    let got = library_read(dir, "h1", limits);
    assert_eq!(got.workflows.len(), 1);
    assert_eq!(got.stop, Some(chain::Stop::RequestBudget));
    assert_entries_match(&got, &unlimited, "pointers_per_holder 1");
}

/// The fewest requests a read of `h1` needs to equal its unlimited read.
fn fewest_requests(dir: &Path, unlimited: &WorkflowsRead) -> usize {
    (0..512)
        .find(|&requests| {
            let mut limits = Limits::default();
            limits.requests = requests;
            library_read(dir, "h1", limits) == *unlimited
        })
        .expect("the read fits in 512 requests")
}

#[test]
fn a_crowded_holds_listing_costs_one_request_per_page() {
    let tmp = setup();
    let dir = tmp.path();
    two_held(dir);
    let unlimited = library_read(dir, "h1", Limits::default());
    let clean = fewest_requests(dir, &unlimited);

    // Dot-names are passed by without counting, so the read lists the
    // same workflows; only the listing's pages cost more.
    let holds = sessions(dir).join("anchor-h1/ctx/koto/holds");
    for i in 0..3 * chain::LISTING_PAGE {
        std::fs::write(holds.join(format!(".staged{i}")), "").unwrap();
    }
    let crowded = library_read(dir, "h1", Limits::default());
    assert_eq!(crowded, unlimited);
    // Two real entries and three pages of dot-names: three more pages.
    assert_eq!(fewest_requests(dir, &unlimited), clean + 3);

    let mut limits = Limits::default();
    limits.requests = clean;
    let got = library_read(dir, "h1", limits);
    assert_eq!(got.stop, Some(chain::Stop::RequestBudget));
    assert!(!got.complete);
    assert_entries_match(&got, &unlimited, "a crowded listing");
}

/// A [`ChainSource`] that counts every object the read opens through it.
struct Counting<'a> {
    inner: &'a LocalDirSource,
    opened: Cell<usize>,
}

impl Counting<'_> {
    fn bump(&self, n: usize) {
        self.opened.set(self.opened.get() + n);
    }
}

impl ChainSource for Counting<'_> {
    fn store(&self) -> StoreKind {
        self.inner.store()
    }
    fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError> {
        self.bump(1);
        self.inner.log(name, budget)
    }
    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<LinkRecord>, ReadError> {
        self.bump(1);
        self.inner.link(name, kind, peer, budget)
    }
    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
        budget: &Budget,
    ) -> Result<PointerListing, ReadError> {
        self.bump(1);
        let listing = self.inner.pointers(name, area, max, budget)?;
        self.bump(listing.pointers.len() + listing.refused as usize);
        Ok(listing)
    }
    fn template(&self, name: &str, path: &str, budget: &Budget) -> Result<PathTemplate, ReadError> {
        self.bump(1);
        self.inner.template(name, path, budget)
    }
    fn finished(&self, name: &str, budget: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
        self.bump(1);
        self.inner.finished(name, budget)
    }
}

/// The read of `h1` through a [`Counting`] source, and how many objects it
/// opened.
fn counted_read(dir: &Path) -> (WorkflowsRead, usize) {
    let source = LocalDirSource::new(sessions(dir))
        .unwrap()
        .with_template_cache(cache(dir));
    let counting = Counting {
        inner: &source,
        opened: Cell::new(0),
    };
    let read = chain::session_workflows(&counting, "h1", WorkflowsOptions::default()).unwrap();
    (read, counting.opened.get())
}

#[test]
fn the_read_costs_the_same_with_ten_thousand_unrelated_sessions() {
    let tmp = setup();
    let dir = tmp.path();
    b_removed(dir);
    let (alone, opened_alone) = counted_read(dir);
    assert!(opened_alone > 0);

    // Written directly, each with a readable log of its own.
    let head = log_lines(dir, "a").remove(0);
    for i in 0..10_000 {
        let name = format!("unrelated{i}");
        let session = sessions(dir).join(&name);
        std::fs::create_dir(&session).unwrap();
        std::fs::write(
            session.join(format!("koto-{name}.state.jsonl")),
            format!("{head}\n"),
        )
        .unwrap();
    }
    let (crowded, opened_crowded) = counted_read(dir);
    assert_eq!(opened_crowded, opened_alone);
    assert_eq!(crowded, alone);
}
