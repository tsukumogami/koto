//! A template state's `wait:` marker (PLAN-declared-waits step 6,
//! DESIGN-declared-waits.md Decision 3): the engine records the state's wait
//! when the workflow enters the state and on every tick that stays in it,
//! keeps a wait the agent declared since the entry when a tick only looks,
//! and ends the wait `transition` on leaving or rewinding, or
//! `session-ended` at a terminal state. A tick that errors writes nothing.
//!
//! The compile checks live beside the compiler
//! (`src/template/compile.rs`); this file drives the real binary.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const PR: &str = "https://github.com/o/r/pull/1";

/// `start` routes on `go`; `await_ci` is marked, leaves for `other` when
/// `ready.flag` exists (no evidence, so the transition is the only write),
/// comes back to itself on `again`, and ends on `finish`.
const DEFINITION: &str = r#"---
name: wt
version: "1.0"
initial_state: start
variables:
  PR_URL:
    description: "the pull request"
    required: true
states:
  start:
    accepts:
      go:
        type: enum
        values: [wait, finish]
        required: true
    transitions:
      - target: await_ci
        when:
          go: wait
      - target: done
        when:
          go: finish
  await_ci:
    wait:
      - kind: checks
        ref: "{{PR_URL}}"
        checks: ["build"]
        signal: { kind: watcher, name: ci-relay }
      - kind: task
        task: "context:task.id"
    gates:
      ready:
        type: command
        command: "test -f ready.flag"
    accepts:
      verdict:
        type: enum
        values: [again, finish]
        required: true
    transitions:
      - target: other
        when:
          gates.ready.exit_code: 0
      - target: await_ci
        when:
          gates.ready.exit_code: 1
          verdict: again
      - target: done
        when:
          gates.ready.exit_code: 1
          verdict: finish
  other:
    accepts:
      go:
        type: enum
        values: [back, finish]
        required: true
    transitions:
      - target: await_ci
        when:
          go: back
      - target: done
        when:
          go: finish
  done:
    terminal: true
---

## start

Start.

## await_ci

Wait for CI.

## other

Other.

## done

Done.
"#;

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

fn state_file(dir: &Path, name: &str) -> PathBuf {
    dir.join("sessions")
        .join(name)
        .join(format!("koto-{name}.state.jsonl"))
}

fn lines(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(state_file(dir, "wf"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn of_type<'a>(lines: &'a [Value], ty: &str) -> Vec<&'a Value> {
    lines.iter().filter(|l| l["type"] == ty).collect()
}

fn output(cmd: &mut Command, args: &[&str], code: i32) -> Value {
    let out = cmd.args(args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "koto {args:?}: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
}

fn run(dir: &Path, args: &[&str]) -> Value {
    output(&mut koto(dir), args, 0)
}

/// `koto next wf --to <state>` from an agent session, so a move past the
/// `ready` gate has its decider.
fn move_to(dir: &Path, state: &str) -> Value {
    output(
        koto(dir).env(
            "CLAUDE_CODE_SESSION_ID",
            "0f0e0d0c-1111-4222-8333-444455556666",
        ),
        &["next", "wf", "--to", state, "--no-cleanup"],
        0,
    )
}

fn show(dir: &Path) -> Value {
    run(dir, &["wait", "show", "wf"])
}

/// A session `wf` from [`DEFINITION`] with `task.id` set, still in `start`.
fn session() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    koto(dir.path())
        .args([
            "init",
            "wf",
            "--from-stdin",
            "--var",
            &format!("PR_URL={PR}"),
        ])
        .write_stdin(DEFINITION)
        .assert()
        .success();
    koto(dir.path())
        .args(["context", "add", "wf", "task.id"])
        .write_stdin("b7\n")
        .assert()
        .success();
    dir
}

/// [`session`], moved into `await_ci`.
fn waiting() -> TempDir {
    let dir = session();
    let r = run(
        dir.path(),
        &["next", "wf", "--with-data", r#"{"go":"wait"}"#],
    );
    assert_eq!(r["state"], "await_ci", "{r}");
    dir
}

fn declare(dir: &Path) -> Value {
    run(
        dir,
        &[
            "wait",
            "set",
            "wf",
            "--items",
            r#"[{"kind":"event","event":"the owner says go","signal":{"kind":"schedule"}}]"#,
        ],
    )
}

#[test]
fn entering_a_marked_state_records_its_wait_with_targets_resolved() {
    let dir = waiting();
    let r = show(dir.path());
    let wait = &r["wait"];
    assert_eq!(wait["source"], json!({"state": "await_ci"}), "{r}");
    assert!(wait["ended_reason"].is_null(), "{r}");
    let items = wait["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["kind"], "checks");
    assert_eq!(items[0]["ref"], PR);
    assert_eq!(items[0]["checks"], json!(["build"]));
    assert_eq!(
        items[0]["signal"],
        json!({"kind": "watcher", "name": "ci-relay"})
    );
    assert_eq!(items[1]["kind"], "task");
    assert_eq!(items[1]["task"], "b7");
    assert_eq!(r["armed"], true, "{r}");
    assert_eq!(r["reason"], "task", "{r}");

    let log = lines(dir.path());
    assert_eq!(of_type(&log, "wait_recorded").len(), 1);
    // Recorded after the transition that entered the state, so that
    // activity doesn't end it.
    let entered = log
        .iter()
        .rposition(|l| l["type"] == "transitioned")
        .unwrap();
    let recorded = log
        .iter()
        .position(|l| l["type"] == "wait_recorded")
        .unwrap();
    assert!(entered < recorded);
}

#[test]
fn a_look_only_tick_keeps_the_state_wait_and_writes_nothing_more() {
    let dir = waiting();
    let first = show(dir.path())["wait"]["id"].clone();
    run(dir.path(), &["next", "wf"]);
    run(dir.path(), &["next", "wf"]);
    let log = lines(dir.path());
    assert_eq!(of_type(&log, "wait_recorded").len(), 1);
    assert!(of_type(&log, "wait_ended").is_empty());
    assert_eq!(show(dir.path())["wait"]["id"], first);
}

#[test]
fn a_look_only_tick_keeps_a_wait_the_agent_declared_since_entry() {
    let dir = waiting();
    let declared = declare(dir.path());
    run(dir.path(), &["next", "wf"]);
    let r = show(dir.path());
    assert_eq!(r["wait"]["id"], declared["wait"]["id"], "{r}");
    assert_eq!(r["wait"]["source"], "declared");
    assert!(r["wait"]["ended_reason"].is_null());
}

#[test]
fn a_look_only_tick_records_the_state_wait_again_once_activity_ended_it() {
    let dir = waiting();
    let first = show(dir.path())["wait"]["id"].clone();
    // A context write outside `koto/` is the session working.
    koto(dir.path())
        .args(["context", "add", "wf", "notes.md"])
        .write_stdin("x")
        .assert()
        .success();
    assert_eq!(show(dir.path())["wait"]["ended_reason"], "activity");
    run(dir.path(), &["next", "wf"]);
    let r = show(dir.path());
    assert_ne!(r["wait"]["id"], first);
    assert_eq!(r["wait"]["source"], json!({"state": "await_ci"}));
    assert!(r["wait"]["ended_reason"].is_null());
}

#[test]
fn a_staying_tick_with_evidence_ends_the_declaration_and_records_the_state_wait() {
    let dir = waiting();
    let declared = declare(dir.path());
    run(
        dir.path(),
        &["next", "wf", "--with-data", r#"{"verdict":"again"}"#],
    );
    let r = show(dir.path());
    assert_eq!(r["wait"]["source"], json!({"state": "await_ci"}), "{r}");
    assert!(r["wait"]["ended_reason"].is_null());
    let log = lines(dir.path());
    // The declaration ended at the evidence, as activity: nothing was
    // written to end it.
    let declared_id = &declared["wait"]["id"];
    assert!(!of_type(&log, "wait_ended")
        .iter()
        .any(|e| &e["payload"]["wait_id"] == declared_id));
    let submitted = log
        .iter()
        .rposition(|l| l["type"] == "evidence_submitted")
        .unwrap();
    let recorded = log
        .iter()
        .rposition(|l| l["type"] == "wait_recorded")
        .unwrap();
    assert!(submitted < recorded);
}

#[test]
fn leaving_a_marked_state_ends_its_wait_as_transition() {
    let dir = waiting();
    let id = show(dir.path())["wait"]["id"].clone();
    std::fs::write(dir.path().join("ready.flag"), b"").unwrap();
    let r = run(dir.path(), &["next", "wf"]);
    assert_eq!(r["state"], "other", "{r}");
    let r = show(dir.path());
    assert_eq!(r["wait"]["id"], id);
    assert_eq!(r["wait"]["ended_reason"], "transition", "{r}");
    let log = lines(dir.path());
    let ended = log
        .iter()
        .position(|l| l["type"] == "wait_ended" && l["payload"]["reason"] == "transition")
        .expect("wait_ended{transition}");
    let left = log
        .iter()
        .rposition(|l| l["type"] == "transitioned")
        .unwrap();
    assert!(ended < left, "the end goes before the transition");
    // `other` isn't marked: nothing new is recorded.
    assert_eq!(of_type(&log, "wait_recorded").len(), 1);
}

#[test]
fn a_directed_move_out_ends_the_wait_as_transition() {
    let dir = waiting();
    move_to(dir.path(), "other");
    assert_eq!(show(dir.path())["wait"]["ended_reason"], "transition");
}

#[test]
fn rewinding_out_of_a_marked_state_ends_its_wait_as_transition() {
    let dir = waiting();
    run(dir.path(), &["rewind", "wf"]);
    let r = show(dir.path());
    assert_eq!(r["wait"]["ended_reason"], "transition", "{r}");
    let log = lines(dir.path());
    let ended = log.iter().position(|l| l["type"] == "wait_ended").unwrap();
    let rewound = log.iter().position(|l| l["type"] == "rewound").unwrap();
    assert!(ended < rewound);
}

#[test]
fn reaching_a_terminal_state_ends_the_wait_as_session_ended() {
    let dir = waiting();
    move_to(dir.path(), "done");
    let log = lines(dir.path());
    let ended = of_type(&log, "wait_ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["payload"]["reason"], "session-ended");
}

#[test]
fn a_declared_wait_also_ends_at_a_terminal_state() {
    let dir = waiting();
    declare(dir.path());
    std::fs::write(dir.path().join("ready.flag"), b"").unwrap();
    run(dir.path(), &["next", "wf"]);
    declare(dir.path());
    move_to(dir.path(), "done");
    let log = lines(dir.path());
    let last = of_type(&log, "wait_ended")
        .last()
        .cloned()
        .cloned()
        .unwrap();
    assert_eq!(last["payload"]["reason"], "session-ended");
}

#[test]
fn a_tick_that_errors_writes_nothing() {
    let dir = waiting();
    let before = lines(dir.path());
    let out = koto(dir.path())
        .args(["next", "wf", "--with-data", r#"{"verdict":"bogus"}"#])
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert_eq!(lines(dir.path()), before);
}

#[test]
fn an_unset_context_key_records_nothing_and_says_why() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    koto(dir.path())
        .args([
            "init",
            "wf",
            "--from-stdin",
            "--var",
            &format!("PR_URL={PR}"),
        ])
        .write_stdin(DEFINITION)
        .assert()
        .success();
    let out = koto(dir.path())
        .args(["next", "wf", "--with-data", r#"{"go":"wait"}"#])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("task.id"), "{stderr}");
    assert!(of_type(&lines(dir.path()), "wait_recorded").is_empty());
}

// ===== Harness session: pointer and flag =====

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

#[test]
fn under_an_anchor_the_record_writes_the_pointer_and_raises_the_flag() {
    let dir = session();
    open_anchor(dir.path(), "h1");
    let flag = dir.path().join("koto-home").join("waits").join("h1");
    output(
        koto(dir.path()).env("KOTO_ANCHOR", "anchor-h1"),
        &["next", "wf", "--with-data", r#"{"go":"wait"}"#],
        0,
    );
    assert!(flag.exists(), "the flag is raised");
    let r = run(dir.path(), &["wait", "show", "--harness-session", "h1"]);
    assert_eq!(r["session"], "wf", "{r}");
    assert_eq!(r["wait"]["source"], json!({"state": "await_ci"}));
    assert_eq!(r["wait"]["harness_session"], "h1");

    // Leaving ends the wait and drops the flag.
    output(
        koto(dir.path()).env("KOTO_ANCHOR", "anchor-h1"),
        &["next", "wf", "--to", "other"],
        0,
    );
    assert!(!flag.exists(), "the flag is dropped");
}

// ===== Items with no signal =====

/// A marked state whose items name no signal: a time, and checks on a ref
/// taken from a variable.
const SIGNALLESS: &str = r#"---
name: sl
version: "1.0"
initial_state: hold
variables:
  PR_URL:
    description: "the pull request"
    required: true
states:
  hold:
    wait:
      - kind: time
        at: "2999-01-01T00:00:00Z"
      - kind: checks
        ref: "{{PR_URL}}"
        checks: ["build"]
    accepts:
      go:
        type: enum
        values: [done]
        required: true
    transitions:
      - target: done
        when:
          go: done
  done:
    terminal: true
---

## hold

Hold.

## done

Done.
"#;

/// The wait `wf` records from [`SIGNALLESS`] with `pr` as its ref, ticked
/// twice under `anchor-h1`, whose start was handed `wake` flags; the read,
/// having checked that neither tick warned and the second wrote nothing.
fn signalless(pr: &str, wake: &[&str]) -> Value {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    koto(dir.path())
        .args(["session", "anchor", "open", "--harness-session", "h1"])
        .args(["--source", "startup"])
        .args(wake)
        .assert()
        .success();
    koto(dir.path())
        .args(["init", "wf", "--from-stdin", "--var"])
        .arg(format!("PR_URL={pr}"))
        .write_stdin(SIGNALLESS)
        .assert()
        .success();
    for _ in 0..2 {
        let out = koto(dir.path())
            .env("KOTO_ANCHOR", "anchor-h1")
            .args(["next", "wf"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(of_type(&lines(dir.path()), "wait_recorded").len(), 1);
    show(dir.path())
}

#[test]
fn a_state_waits_signalless_items_get_the_wake_programs_signal_once_resolved() {
    let waker = json!({"kind": "watcher", "name": "waker"});
    let wake = ["--wake-watcher", "waker"];
    let r = signalless(PR, &wake);
    assert_eq!(r["wait"]["items"][0]["signal"], waker, "{r}");
    assert_eq!(r["wait"]["items"][1]["signal"], waker, "{r}");
    assert_eq!(r["reason"], "watcher", "{r}");

    // A ref in another form is judged as it resolved: it gets no signal.
    let r = signalless("https://github.com/o/r/pull/1/files", &wake);
    assert_eq!(r["wait"]["items"][0]["signal"], waker, "{r}");
    assert!(r["wait"]["items"][1].get("signal").is_none(), "{r}");
}

#[test]
fn a_state_waits_signalless_items_are_recorded_as_they_are_with_no_wake_program() {
    let r = signalless(PR, &[]);
    for item in r["wait"]["items"].as_array().unwrap() {
        assert!(item.get("signal").is_none(), "{r}");
    }
    assert_eq!(r["armed"], false, "{r}");
    assert_eq!(r["reason"], "no-signal", "{r}");
}

// ===== children: true =====

const COORDINATOR: &str = r#"---
name: coord
version: "1.0"
initial_state: await_children
states:
  await_children:
    wait:
      - kind: session
        children: true
    accepts:
      go:
        type: enum
        values: [done]
        required: true
    transitions:
      - target: done
        when:
          go: done
  done:
    terminal: true
---

## await_children

Wait.

## done

Done.
"#;

const CHILD: &str = r#"---
name: child
version: "1.0"
initial_state: work
states:
  work:
    terminal: true
---

## work

Work.
"#;

#[test]
fn children_true_resolves_to_the_sessions_the_coordinator_dispatched() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    koto(dir.path())
        .args(["init", "wf", "--from-stdin"])
        .write_stdin(COORDINATOR)
        .assert()
        .success();
    // No children yet: nothing to wait for, nothing recorded.
    run(dir.path(), &["next", "wf"]);
    assert!(of_type(&lines(dir.path()), "wait_recorded").is_empty());

    let child_template = dir.path().join("child.md");
    std::fs::write(&child_template, CHILD).unwrap();
    let spawn = |child: &str| {
        koto(dir.path())
            .args(["init", child, "--parent", "wf", "--template"])
            .arg(&child_template)
            .assert()
            .success();
    };
    spawn("wf.b");
    spawn("wf.a");
    run(dir.path(), &["next", "wf"]);
    let r = show(dir.path());
    let items = r["wait"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{r}");
    assert_eq!(items[0]["kind"], "session");
    assert_eq!(items[0]["sessions"], json!(["wf.a", "wf.b"]));
    assert!(items[0].get("children").is_none());

    // A third child changes the items: the next tick records again.
    spawn("wf.c");
    run(dir.path(), &["next", "wf"]);
    let r = show(dir.path());
    assert_eq!(
        r["wait"]["items"][0]["sessions"],
        json!(["wf.a", "wf.b", "wf.c"])
    );
    let log = lines(dir.path());
    assert_eq!(of_type(&log, "wait_recorded").len(), 2);
    assert_eq!(
        of_type(&log, "wait_ended")[0]["payload"]["reason"],
        "replaced"
    );
}

// ===== Templates without the marker =====

/// The shipped templates' hashes, taken before the `wait` field existed:
/// a template that doesn't use the marker compiles to the same bytes.
const SHIPPED: &[(&str, &str)] = &[
    (
        "plugins/koto-skills/skills/koto-author/koto-templates/koto-author.md",
        "a41515f10d92d4dc777aeaaa6d3045a71e567f7e046535a813e3226aabc3bf0e",
    ),
    (
        "plugins/koto-skills/skills/koto-author/references/examples/complex-workflow.md",
        "4095476095f267414889d010c9d5c94b665ab9ac65ba0a2f2a0e083b120db4da",
    ),
    (
        "plugins/koto-skills/skills/koto-author/references/examples/batch-coordinator.md",
        "115defc386a012db042a88266493dd973c992e45236300b7b4805c0dde2d772f",
    ),
    (
        "plugins/koto-skills/skills/koto-author/references/examples/evidence-routing-workflow.md",
        "df892704f4504d4aac09aef52b58699348db3d7fbdbda56f9b5bf503b4617bfd",
    ),
    (
        "plugins/koto-skills/skills/koto-author/references/examples/batch-worker.md",
        "0c85e9ef0528a9c90267f1e64b69ff18b909a4dcc95fa7316f17f825491fe560",
    ),
];

#[test]
fn shipped_templates_keep_their_hashes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = TempDir::new().unwrap();
    for (path, hash) in SHIPPED {
        let out = koto(dir.path())
            .args(["template", "compile"])
            .arg(root.join(path))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{path}");
        let printed = String::from_utf8_lossy(&out.stdout);
        assert!(
            printed.trim().ends_with(&format!("{hash}.json")),
            "{path} compiled to {printed}, not {hash}"
        );
    }
}

#[test]
fn a_template_without_the_marker_compiles_with_no_wait_field() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("t.md");
    std::fs::write(&src, CHILD).unwrap();
    let out = koto(dir.path())
        .args(["template", "compile"])
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let compiled = std::fs::read_to_string(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert!(!compiled.contains("\"wait\""), "{compiled}");
}
