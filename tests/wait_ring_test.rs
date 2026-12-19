//! A waited-on session's end, or an answered need, wakes the waiter
//! (PLAN-declared-waits step 7; DESIGN-declared-waits.md, Decision 5).
//!
//! Recording a wait with a `session` item writes
//! `koto/links/waited-by/<waiter>` on each named session. A named session's
//! terminal tick reads those links and rings `<koto home>/wakes/<waiter>`
//! for each waiter whose wait in effect still names it, and for a waiter
//! whose log can't be read. A `need` item's waiter is the need's raiser,
//! which an answer already rings. `koto retry`'s rewind out of a marked
//! state ends the state's wait as `transition`, like every other rewind.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Two states: `work` takes `verdict` and goes to the terminal `done` on
/// `finish`, or stays on `again`.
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

fn lines(dir: &Path, name: &str) -> Vec<Value> {
    std::fs::read_to_string(state_file(dir, name))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn of_type<'a>(lines: &'a [Value], ty: &str) -> Vec<&'a Value> {
    lines.iter().filter(|l| l["type"] == ty).collect()
}

/// Run koto, require `code`, and parse the last line of stdout as JSON
/// (`Null` when there is none).
fn run(dir: &Path, args: &[&str], code: i32) -> Value {
    let out = koto(dir).args(args).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "koto {args:?}: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
    serde_json::from_str(last).unwrap_or(Value::Null)
}

fn temp() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
    dir
}

/// Create session `name` from [`DEFINITION`].
fn init(dir: &Path, name: &str) {
    koto(dir)
        .args(["init", name, "--from-stdin"])
        .write_stdin(DEFINITION)
        .assert()
        .success();
}

fn set(dir: &Path, waiter: &str, items: &Value) -> Value {
    run(
        dir,
        &["wait", "set", waiter, "--items", &items.to_string()],
        0,
    )
}

fn show(dir: &Path, name: &str) -> Value {
    run(dir, &["wait", "show", name], 0)
}

/// Drive a [`DEFINITION`] session to its terminal state.
fn finish(dir: &Path, name: &str) {
    run(
        dir,
        &[
            "next",
            name,
            "--with-data",
            r#"{"verdict":"finish"}"#,
            "--no-cleanup",
        ],
        0,
    );
}

/// How many wakes `<koto home>/wakes/<name>` holds (0 when it doesn't exist).
fn wakes(dir: &Path, name: &str) -> usize {
    std::fs::read_to_string(dir.join("koto-home").join("wakes").join(name))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// Whether `session` holds a waited-by link to `waiter`.
fn linked(dir: &Path, session: &str, waiter: &str) -> bool {
    let key = format!("koto/links/waited-by/{waiter}");
    koto(dir)
        .args(["context", "exists", session, &key])
        .output()
        .unwrap()
        .status
        .success()
}

/// Every path under `p`.
fn walk(p: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            out.push(path.clone());
            if path.is_dir() {
                out.extend(walk(&path));
            }
        }
    }
    out
}

fn assert_in_effect(dir: &Path, waiter: &str) {
    let r = show(dir, waiter);
    assert!(r["wait"].is_object(), "{r}");
    assert!(r["wait"]["ended_reason"].is_null(), "{r}");
}

// ===== ad-hoc `koto wait set` =====

#[test]
fn a_wait_on_two_sessions_links_both_and_rings_only_while_it_names_them() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a", "b"] {
        init(d, name);
    }
    set(
        d,
        "wf",
        &json!([{"kind": "session", "sessions": ["a", "b"]}]),
    );
    assert!(linked(d, "a", "wf"));
    assert!(linked(d, "b", "wf"));
    // The links are on the named sessions: the waiter's wait stands.
    assert_in_effect(d, "wf");
    // Nothing on the named sessions' logs reads as their own activity.
    let a_log = lines(d, "a");
    let added = of_type(&a_log, "context_added");
    assert_eq!(added.len(), 1, "{a_log:?}");
    assert_eq!(added[0]["payload"]["key"], "koto/links/waited-by/wf");

    // One named session ends: its tick rings the waiter once.
    assert_eq!(wakes(d, "wf"), 0);
    finish(d, "a");
    assert_eq!(wakes(d, "wf"), 1);
    assert_in_effect(d, "wf");

    // The waiter's wait is replaced by one that no longer names `b`; `b`'s
    // link stays, and its end rings nothing.
    set(
        d,
        "wf",
        &json!([{"kind": "time", "at": "2999-01-01T00:00:00Z", "signal": {"kind": "schedule"}}]),
    );
    assert!(linked(d, "b", "wf"));
    finish(d, "b");
    assert_eq!(wakes(d, "wf"), 1);
}

#[test]
fn a_waited_on_session_is_still_removed_at_its_terminal_and_still_rings() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a"] {
        init(d, name);
    }
    set(d, "wf", &json!([{"kind": "session", "sessions": ["a"]}]));
    // The link only routes the wake: it keeps nothing, so `a` finishing
    // without --no-cleanup is removed, and its waiter is rung first.
    run(
        d,
        &["next", "a", "--with-data", r#"{"verdict":"finish"}"#],
        0,
    );
    assert!(!d.join("sessions").join("a").exists());
    assert_eq!(wakes(d, "wf"), 1);
}

#[test]
fn a_waiter_whose_wait_ended_is_not_rung() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a"] {
        init(d, name);
    }
    set(d, "wf", &json!([{"kind": "session", "sessions": ["a"]}]));
    run(d, &["wait", "clear", "wf"], 0);
    finish(d, "a");
    assert_eq!(wakes(d, "wf"), 0);
}

#[test]
fn a_waiter_whose_log_cannot_be_read_is_rung_and_the_tick_succeeds() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a"] {
        init(d, name);
    }
    set(d, "wf", &json!([{"kind": "session", "sessions": ["a"]}]));
    std::fs::write(state_file(d, "wf"), "not a log\n").unwrap();
    finish(d, "a");
    assert_eq!(wakes(d, "wf"), 1);
}

#[test]
fn a_ring_that_fails_does_not_fail_the_terminal_tick() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a"] {
        init(d, name);
    }
    set(d, "wf", &json!([{"kind": "session", "sessions": ["a"]}]));
    // A directory where the wake file goes: the ring is refused.
    let wake = d.join("koto-home").join("wakes").join("wf");
    std::fs::create_dir_all(&wake).unwrap();
    let out = koto(d)
        .args([
            "next",
            "a",
            "--with-data",
            r#"{"verdict":"finish"}"#,
            "--no-cleanup",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("could not deliver a wake"), "{stderr}");
    assert!(wake.is_dir());
}

#[test]
fn a_name_failing_the_session_name_rule_writes_no_link() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "a"] {
        init(d, name);
    }
    let r = run(
        d,
        &[
            "wait",
            "set",
            "wf",
            "--items",
            &json!([{"kind": "session", "sessions": ["a", "../x"]}]).to_string(),
        ],
        2,
    );
    assert_eq!(r["error"]["code"], "invalid_items", "{r}");
    assert!(!linked(d, "a", "wf"));
    let any = walk(&d.join("sessions"))
        .into_iter()
        .any(|p| p.to_string_lossy().contains("waited-by"));
    assert!(!any, "a waited-by key was written");
}

// ===== `children: true` =====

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

#[test]
fn a_coordinator_waiting_on_its_children_is_rung_as_each_one_ends() {
    let dir = temp();
    let d = dir.path();
    koto(d)
        .args(["init", "wf", "--from-stdin"])
        .write_stdin(COORDINATOR)
        .assert()
        .success();
    let child_template = d.join("child.md");
    std::fs::write(&child_template, DEFINITION).unwrap();
    for child in ["wf.a", "wf.b"] {
        koto(d)
            .args(["init", child, "--parent", "wf", "--template"])
            .arg(&child_template)
            .assert()
            .success();
    }
    run(d, &["next", "wf"], 0);
    assert_eq!(
        show(d, "wf")["wait"]["items"][0]["sessions"],
        json!(["wf.a", "wf.b"])
    );
    assert!(linked(d, "wf.a", "wf"));
    assert!(linked(d, "wf.b", "wf"));

    finish(d, "wf.a");
    assert_eq!(wakes(d, "wf"), 1);
    assert_in_effect(d, "wf");
    finish(d, "wf.b");
    assert_eq!(wakes(d, "wf"), 2);
}

// ===== `need` items =====

/// Raise a need in `name` addressed to session `other`; its identity and id.
fn raise_need(dir: &Path, name: &str, other: &str) -> (String, String) {
    let recipient = format!("recipient=session:{other}");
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
            "text=what about it?",
            "--subject",
            &recipient,
            "--by",
            "session",
        ],
        0,
    );
    let id = v["id"].as_str().unwrap().to_string();
    let sid = v["decision"]["session"]["id"].as_str().unwrap();
    (format!("{sid}/{id}"), id)
}

#[test]
fn answering_a_need_the_wait_names_rings_the_waiter() {
    let dir = temp();
    let d = dir.path();
    for name in ["wf", "helper"] {
        init(d, name);
    }
    let (identity, id) = raise_need(d, "wf", "helper");
    set(d, "wf", &json!([{"kind": "need", "needs": [identity]}]));
    let before = wakes(d, "wf");
    run(
        d,
        &[
            "decisions",
            "answer",
            "wf",
            &id,
            "--in",
            "helper",
            "--text",
            "the fast one",
            "--by",
            "session",
        ],
        0,
    );
    assert_eq!(wakes(d, "wf"), before + 1);
}

// ===== `koto retry` =====

/// A batch child with a marked `work` state.
const CHILD: &str = r#"---
name: batch-child
version: "1.0"
initial_state: work
states:
  work:
    wait:
      - kind: time
        at: "2999-01-01T00:00:00Z"
    accepts:
      marker:
        type: enum
        required: true
        values: [done, fail]
    transitions:
      - target: done
        when:
          marker: done
      - target: failed
        when:
          marker: fail
  done:
    terminal: true
  failed:
    terminal: true
    failure: true
---

## work

Work.

## done

Done.

## failed

Failed.
"#;

const PARENT: &str = r#"---
name: batch-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      finalize:
        type: enum
        required: false
        values: [yes]
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          finalize: yes
  summarize:
    terminal: true
---

## plan

Plan.

## summarize

Summarize.
"#;

#[test]
fn retry_out_of_a_marked_state_ends_its_wait_as_transition() {
    let dir = temp();
    let d = dir.path();
    std::fs::write(d.join("child.md"), CHILD).unwrap();
    let parent = d.join("parent.md");
    std::fs::write(&parent, PARENT).unwrap();
    run(
        d,
        &["init", "parent", "--template", parent.to_str().unwrap()],
        0,
    );
    let tasks = json!({"tasks": [{"name": "A", "waits_on": [], "vars": {}}]});
    run(d, &["next", "parent", "--with-data", &tasks.to_string()], 0);
    run(
        d,
        &[
            "next",
            "parent.A",
            "--no-cleanup",
            "--with-data",
            r#"{"marker":"fail"}"#,
        ],
        0,
    );
    run(d, &["next", "parent"], 0);

    // The child failed with a wait from its marked `work` state still in
    // effect. A tick reaching a terminal state ends it `session-ended`, so
    // the record is planted here: the case retry has to handle is the wait
    // the state being rewound out of recorded.
    let path = state_file(d, "parent.A");
    let log = lines(d, "parent.A");
    let seq = log.last().unwrap()["seq"].as_u64().unwrap() + 1;
    let planted = json!({
        "seq": seq,
        "timestamp": log.last().unwrap()["timestamp"],
        "type": "wait_recorded",
        "payload": {
            "wait_id": "w-planted",
            "source": {"state": "failed"},
            "items": [{"kind": "time", "at": "2999-01-01T00:00:00Z"}],
            "activity_hook": "unseen",
        },
    });
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(&format!("{planted}\n"));
    std::fs::write(&path, text).unwrap();
    assert_in_effect(d, "parent.A");

    let retry = json!({"retry_failed": {"children": ["A"]}});
    run(d, &["next", "parent", "--with-data", &retry.to_string()], 0);

    let log = lines(d, "parent.A");
    let ended: Vec<&Value> = of_type(&log, "wait_ended")
        .into_iter()
        .filter(|e| e["payload"]["wait_id"] == "w-planted")
        .collect();
    assert_eq!(ended.len(), 1, "{log:?}");
    assert_eq!(ended[0]["payload"]["reason"], "transition");
    let ended_at = log
        .iter()
        .position(|e| e["seq"] == ended[0]["seq"])
        .unwrap();
    let rewound_at = log
        .iter()
        .rposition(|e| e["type"] == "rewound")
        .expect("a rewound event");
    assert!(ended_at < rewound_at, "the end goes before the rewind");
}
