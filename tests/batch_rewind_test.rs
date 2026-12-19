//! Integration tests for rewind on a batch parent (DESIGN-parent-child-list.md,
//! Decision 3; step 5 of PLAN-parent-child-list.md).
//!
//! Validates:
//! 1. A rewind opens a new epoch and renames nothing: the old epoch's
//!    children stay at their names, byte for byte, and the new epoch's
//!    spawns take the first free name (`-2`, then `-3`).
//! 2. The `rewind` response reports `epoch` and no relocation fields, for a
//!    batch parent and for a plain workflow.
//! 3. A `child_completed` from an earlier epoch doesn't count in the new one.
//! 4. `koto workflows --children` lists the current epoch, `--epoch <N>` an
//!    earlier one.
//! 5. Tilde (`~`) in workflow names is rejected by `koto init`.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use assert_fs::TempDir;
use std::path::{Path, PathBuf};

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.current_dir(dir);
    cmd.env("KOTO_SESSIONS_BASE", sessions_base(dir));
    cmd.env("HOME", dir);
    cmd
}

fn sessions_base(dir: &Path) -> PathBuf {
    let base = dir.join("sessions");
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn session_state_path(dir: &Path, name: &str) -> PathBuf {
    sessions_base(dir)
        .join(name)
        .join(format!("koto-{}.state.jsonl", name))
}

fn session_names(dir: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_dir(sessions_base(dir))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect()
}

/// The parent's `child_registered` events, as `(task, name, epoch)`, in log
/// order.
fn registrations(dir: &Path, parent: &str) -> Vec<(String, String, u64)> {
    std::fs::read_to_string(session_state_path(dir, parent))
        .unwrap()
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|v| v["type"] == "child_registered")
        .map(|v| {
            (
                v["payload"]["task_name"].as_str().unwrap().to_string(),
                v["payload"]["name"].as_str().unwrap().to_string(),
                v["payload"]["epoch"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn run_koto(dir: &Path, args: &[&str]) -> (bool, serde_json::Value, String) {
    let output = koto_cmd(dir).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let last = stdout.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
    let json: serde_json::Value = serde_json::from_str(last).unwrap_or(serde_json::Value::Null);
    (output.status.success(), json, stderr)
}

/// Parent template with a `materialize_children` hook on the `plan`
/// state. Starts in `gather`, transitions to `plan` so rewind has
/// somewhere to go. The `plan` state has a `finalize` field that gates
/// the transition to `summarize`, so the parent stays in `plan` while
/// we drive children.
const PARENT_TEMPLATE: &str = r#"---
name: batch-parent
version: "1.0"
initial_state: gather
states:
  gather:
    transitions:
      - target: plan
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

## gather

Gather requirements.

## plan

Plan the batch.

## summarize

Summarize results.
"#;

/// Minimal child template.
const CHILD_TEMPLATE: &str = r#"---
name: batch-child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      marker:
        type: string
        required: true
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do the work.

## done

Done.
"#;

/// Simple non-batch template (no `materialize_children`).
const SIMPLE_TEMPLATE: &str = r#"---
name: simple-workflow
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: middle
  middle:
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Start.

## middle

Middle.

## done

Done.
"#;

fn write_batch_templates(dir: &Path) -> PathBuf {
    std::fs::write(dir.join("child.md"), CHILD_TEMPLATE).unwrap();
    let parent = dir.join("parent.md");
    std::fs::write(&parent, PARENT_TEMPLATE).unwrap();
    parent
}

fn write_simple_template(dir: &Path) -> PathBuf {
    let src = dir.join("simple.md");
    std::fs::write(&src, SIMPLE_TEMPLATE).unwrap();
    src
}

const TASKS: [&str; 3] = ["task-a", "task-b", "task-c"];

fn tasks_payload() -> String {
    serde_json::json!({
        "tasks": TASKS
            .iter()
            .map(|t| serde_json::json!({"name": t, "waits_on": [], "vars": {}}))
            .collect::<Vec<_>>()
    })
    .to_string()
}

/// Init `orch`, advance it into `plan` and submit the three-task batch.
fn spawn_batch(dir: &Path) {
    let parent_path = write_batch_templates(dir);
    let (ok, _, stderr) = run_koto(
        dir,
        &["init", "orch", "--template", parent_path.to_str().unwrap()],
    );
    assert!(ok, "parent init failed: {}", stderr);
    let (ok, _, stderr) = run_koto(dir, &["next", "orch"]);
    assert!(ok, "advance to plan failed: {}", stderr);
    let (ok, json, stderr) = run_koto(dir, &["next", "orch", "--with-data", &tasks_payload()]);
    assert!(ok, "submit tasks failed: stderr={} json={}", stderr, json);
}

/// Rewind `orch` out of `plan`, advance it back in and submit the batch
/// again. Returns the rewind's response.
fn rewind_and_resubmit(dir: &Path) -> serde_json::Value {
    let (ok, rewound, stderr) = run_koto(dir, &["rewind", "orch"]);
    assert!(ok, "rewind failed: stderr={} json={}", stderr, rewound);
    let (ok, json, stderr) = run_koto(dir, &["next", "orch"]);
    assert!(ok, "advance to plan failed: {} {}", stderr, json);
    let (ok, json, stderr) = run_koto(dir, &["next", "orch", "--with-data", &tasks_payload()]);
    assert!(ok, "resubmit failed: stderr={} json={}", stderr, json);
    rewound
}

/// The children-complete gate's output in a `koto next orch` response.
fn gate_children(json: &serde_json::Value) -> Vec<(String, String)> {
    let gate = json["blocking_conditions"]
        .as_array()
        .and_then(|b| b.iter().find(|c| c["name"] == "done"))
        .unwrap_or_else(|| panic!("no done gate in {}", json));
    let mut out: Vec<(String, String)> = gate["output"]["children"]
        .as_array()
        .expect("gate children")
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_string(),
                c["outcome"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn names_of(json: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = json
        .as_array()
        .expect("an array")
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

// -----------------------------------------------------------------------
// Test 1: a rewind opens a new epoch and renames nothing
// -----------------------------------------------------------------------

/// A three-task batch with two children finished, rewound out of the
/// batching state and resubmitted, renames no session. The three old
/// children stay at `orch.<task>` with byte-identical state files, and each
/// task's new child is `orch.<task>-2`, registered with epoch 1. The gate
/// lists only those, all pending, and `workflows --children` lists them;
/// `--epoch 0` lists the old three with their states.
#[test]
fn a_rewind_opens_a_new_epoch_and_renames_nothing() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    for task in ["task-a", "task-b"] {
        let (ok, _, stderr) = run_koto(
            dir,
            &[
                "next",
                &format!("orch.{}", task),
                "--with-data",
                r#"{"marker": "done"}"#,
            ],
        );
        assert!(ok, "finishing {} failed: {}", task, stderr);
    }
    // The parent collects the two finished children.
    let (ok, _, stderr) = run_koto(dir, &["next", "orch"]);
    assert!(ok, "parent advance failed: {}", stderr);

    let before = session_names(dir);
    let old_bytes: Vec<Vec<u8>> = TASKS
        .iter()
        .map(|t| std::fs::read(session_state_path(dir, &format!("orch.{}", t))).unwrap())
        .collect();

    let rewound = rewind_and_resubmit(dir);
    assert_eq!(rewound["epoch"].as_u64(), Some(1), "{}", rewound);
    assert!(
        rewound.get("superseded_branch").is_none() && rewound.get("children_relocated").is_none(),
        "the response carries no relocation fields: {}",
        rewound
    );

    let after = session_names(dir);
    assert!(
        before.is_subset(&after),
        "no session was renamed: before={:?} after={:?}",
        before,
        after
    );
    assert!(
        !after.iter().any(|n| n.contains('~')),
        "no epoch branch was made: {:?}",
        after
    );
    for (task, bytes) in TASKS.iter().zip(&old_bytes) {
        let path = session_state_path(dir, &format!("orch.{}", task));
        assert_eq!(
            &std::fs::read(&path).unwrap(),
            bytes,
            "orch.{} is byte for byte as it was",
            task
        );
    }
    let epoch_one: Vec<(String, String, u64)> = registrations(dir, "orch")
        .into_iter()
        .filter(|(_, _, e)| *e == 1)
        .collect();
    let mut expected: Vec<(String, String, u64)> = TASKS
        .iter()
        .map(|t| (t.to_string(), format!("orch.{}-2", t), 1))
        .collect();
    let mut got = epoch_one.clone();
    got.sort();
    expected.sort();
    assert_eq!(got, expected, "each task's new child is registered at -2");
    for task in TASKS {
        assert!(session_state_path(dir, &format!("orch.{}-2", task)).exists());
    }

    // The gate lists only the epoch-1 children, all pending: the epoch-0
    // completions of task-a and task-b count for nothing.
    let (ok, json, stderr) = run_koto(dir, &["next", "orch"]);
    assert!(ok, "parent advance failed: {}", stderr);
    let expected_gate: Vec<(String, String)> = TASKS
        .iter()
        .map(|t| (format!("orch.{}-2", t), "pending".to_string()))
        .collect();
    assert_eq!(gate_children(&json), expected_gate, "{}", json);

    let (ok, json, stderr) = run_koto(dir, &["workflows", "--children", "orch"]);
    assert!(ok, "workflows --children failed: {}", stderr);
    let current: Vec<String> = TASKS.iter().map(|t| format!("orch.{}-2", t)).collect();
    assert_eq!(names_of(&json), current, "{}", json);

    let (ok, json, stderr) = run_koto(dir, &["workflows", "--children", "orch", "--epoch", "0"]);
    assert!(ok, "workflows --children --epoch 0 failed: {}", stderr);
    let old: Vec<String> = TASKS.iter().map(|t| format!("orch.{}", t)).collect();
    assert_eq!(names_of(&json), old, "{}", json);
    let states: Vec<(String, String)> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(c["epoch"], 0, "{}", c);
            (
                c["task_name"].as_str().unwrap().to_string(),
                c["state"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        states,
        vec![
            ("task-a".to_string(), "done".to_string()),
            ("task-b".to_string(), "done".to_string()),
            ("task-c".to_string(), "work".to_string()),
        ]
    );
}

/// A second rewind gives `epoch: 2`, and its spawns skip the names both
/// earlier epochs hold: each task's child is `orch.<task>-3`.
#[test]
fn a_second_rewind_opens_epoch_two_and_skips_both_earlier_names() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    let first = rewind_and_resubmit(dir);
    assert_eq!(first["epoch"].as_u64(), Some(1), "{}", first);
    let second = rewind_and_resubmit(dir);
    assert_eq!(second["epoch"].as_u64(), Some(2), "{}", second);

    let mut epoch_two: Vec<(String, String, u64)> = registrations(dir, "orch")
        .into_iter()
        .filter(|(_, _, e)| *e == 2)
        .collect();
    epoch_two.sort();
    let expected: Vec<(String, String, u64)> = TASKS
        .iter()
        .map(|t| (t.to_string(), format!("orch.{}-3", t), 2))
        .collect();
    assert_eq!(epoch_two, expected);
    for task in TASKS {
        for name in [
            format!("orch.{}", task),
            format!("orch.{}-2", task),
            format!("orch.{}-3", task),
        ] {
            assert!(session_state_path(dir, &name).exists(), "{} exists", name);
        }
    }
    let (ok, json, _) = run_koto(dir, &["workflows", "--children", "orch", "--epoch", "1"]);
    assert!(ok);
    let one: Vec<String> = TASKS.iter().map(|t| format!("orch.{}-2", t)).collect();
    assert_eq!(names_of(&json), one, "{}", json);
}

// -----------------------------------------------------------------------
// Test 2: Non-batch rewind unchanged
// -----------------------------------------------------------------------

#[test]
fn non_batch_rewind_unchanged() {
    let tmp = TempDir::new().unwrap();
    let src = write_simple_template(tmp.path());
    let src_str = src.to_str().unwrap();

    // Init and advance twice so we can rewind.
    let (ok, _, stderr) = run_koto(tmp.path(), &["init", "simple-wf", "--template", src_str]);
    assert!(ok, "init failed: {}", stderr);

    // Append a transition event manually to advance to "middle". After `init`
    // the log holds seq 1 (workflow_initialized), seq 2 (transition to the
    // initial state), and seq 3 (the default intent_updated event recorded when
    // no --intent is supplied), so the manual transition is seq 4.
    let state_path = session_state_path(tmp.path(), "simple-wf");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&state_path)
            .unwrap();
        writeln!(
            f,
            r#"{{"seq":4,"timestamp":"2026-01-01T00:00:00Z","type":"transitioned","payload":{{"from":"start","to":"middle","condition_type":"gate"}}}}"#
        )
        .unwrap();
    }

    let (ok, json, stderr) = run_koto(tmp.path(), &["rewind", "simple-wf"]);
    assert!(
        ok,
        "rewind failed: stderr={} json={}",
        stderr,
        serde_json::to_string_pretty(&json).unwrap_or_default()
    );

    // A workflow with no batch to leave behind stays in epoch 0, and the
    // response carries no relocation fields.
    assert_eq!(json["epoch"].as_u64(), Some(0), "{}", json);
    assert!(
        json.get("superseded_branch").is_none() && json.get("children_relocated").is_none(),
        "no relocation fields: {}",
        json
    );
    assert_eq!(
        json["state"].as_str(),
        Some("start"),
        "should rewind to start"
    );
}

// -----------------------------------------------------------------------
// Test 3: Epoch filter -- stale ChildCompleted ignored after rewind
// -----------------------------------------------------------------------

#[test]
fn epoch_filter_stale_child_completed_ignored_after_rewind() {
    let tmp = TempDir::new().unwrap();
    let parent_path = write_batch_templates(tmp.path());

    // Initialize the parent.
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &[
            "init",
            "epoch-parent",
            "--template",
            parent_path.to_str().unwrap(),
        ],
    );
    assert!(ok, "parent init failed: {}", stderr);

    // Advance from gather to plan.
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "epoch-parent"]);
    assert!(ok, "advance to plan failed: {}", stderr);

    // Submit tasks and spawn children.
    let payload = serde_json::json!({
        "tasks": [
            {"name": "task-x", "waits_on": [], "vars": {}},
        ]
    });
    let payload_str = payload.to_string();
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &["next", "epoch-parent", "--with-data", &payload_str],
    );
    assert!(ok, "submit tasks failed: {}", stderr);

    // Drive child to completion (no cleanup so the parent log gets
    // a ChildCompleted event on the next tick).
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &[
            "next",
            "epoch-parent.task-x",
            "--no-cleanup",
            "--with-data",
            r#"{"marker": "done"}"#,
        ],
    );
    assert!(ok, "drive child failed: {}", stderr);

    // Tick the parent once more so it sees the terminal child and
    // appends a ChildCompleted event.
    let (ok, json, _) = run_koto(tmp.path(), &["next", "epoch-parent"]);
    assert!(ok, "parent tick after child done failed");

    // Verify the parent is still in `plan` (the transition to
    // summarize requires `finalize: yes`).
    assert_eq!(
        json["state"].as_str(),
        Some("plan"),
        "parent should still be in plan after child done, got: {}",
        serde_json::to_string_pretty(&json).unwrap_or_default()
    );

    // Now rewind the parent past the batch state.
    let (ok, json, stderr) = run_koto(tmp.path(), &["rewind", "epoch-parent"]);
    assert!(
        ok,
        "rewind failed: stderr={} json={}",
        stderr,
        serde_json::to_string_pretty(&json).unwrap_or_default()
    );
    assert_eq!(json["epoch"].as_u64(), Some(1), "{}", json);
    assert!(
        state_path_exists(tmp.path(), "epoch-parent.task-x"),
        "the old child stays at its name"
    );

    // After rewind the parent is back in `gather`. Advance to `plan`.
    // extract_tasks is epoch-aware — it ignores the pre-rewind evidence,
    // so the scheduler sees NoBatch (no tasks submitted in this epoch).
    let (ok, json, _) = run_koto(tmp.path(), &["next", "epoch-parent"]);
    assert!(ok, "advance to plan after rewind failed");
    assert!(
        json.get("scheduler").is_none()
            || json["scheduler"]["materialized_children"]
                .as_array()
                .is_none_or(|a| a.is_empty()),
        "scheduler should see NoBatch (stale evidence filtered): {}",
        serde_json::to_string_pretty(&json).unwrap_or_default()
    );

    // Now submit a fresh task list in the current epoch. The stale
    // ChildCompleted from the prior epoch must be ignored — task-x
    // should spawn fresh (Running), not be classified as terminal
    // from the old completion event.
    let fresh_payload = serde_json::json!({
        "tasks": [{"name": "task-x", "waits_on": [], "vars": {}}]
    });
    let (ok, json, stderr) = run_koto(
        tmp.path(),
        &[
            "next",
            "epoch-parent",
            "--with-data",
            &fresh_payload.to_string(),
        ],
    );
    assert!(ok, "fresh task submission failed: {}", stderr);

    let sched = json
        .get("scheduler")
        .expect("scheduler key present after fresh submission");
    let materialized = sched
        .get("materialized_children")
        .and_then(|v| v.as_array())
        .expect("materialized_children should be present");
    let task_x = materialized
        .iter()
        .find(|c| c["task"].as_str() == Some("task-x"))
        .expect("task-x should appear in materialized_children");

    assert_eq!(
        task_x["name"].as_str(),
        Some("epoch-parent.task-x-2"),
        "the new epoch's child takes the first free name: {:?}",
        sched
    );

    // Must be Running/pending (freshly spawned), NOT success. If the
    // epoch filter failed, the stale ChildCompleted would make the
    // scheduler think the child is already terminal.
    let outcome = task_x["outcome"].as_str().unwrap_or("");
    assert!(
        outcome == "running" || outcome == "pending",
        "task-x should be running/pending (freshly spawned), not terminal. \
         outcome={}, scheduler={:?}",
        outcome,
        sched
    );
}

// -----------------------------------------------------------------------
// Test 4: Tilde in session name rejected
// -----------------------------------------------------------------------

#[test]
fn tilde_in_workflow_name_rejected() {
    let tmp = TempDir::new().unwrap();
    let src = write_simple_template(tmp.path());
    let src_str = src.to_str().unwrap();

    let output = koto_cmd(tmp.path())
        .args(["init", "my~workflow", "--template", src_str])
        .output()
        .unwrap();

    assert!(!output.status.success(), "init with tilde should fail");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("error output should be JSON");
    let error = json["error"].as_str().expect("error field present");
    assert!(
        error.contains('~'),
        "error should mention the tilde character: {}",
        error
    );
}

// -----------------------------------------------------------------------
// Test 5: no superseded branch after a rewind
// -----------------------------------------------------------------------

/// A rewind makes no `<parent>~<N>` branch, so `koto status` reports no
/// `superseded_branches` before or after it, and `workflows --children
/// orch~1` lists nothing.
#[test]
fn a_rewind_leaves_no_superseded_branch() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    let (ok, json, _) = run_koto(tmp.path(), &["status", "orch"]);
    assert!(ok);
    assert!(json.get("superseded_branches").is_none(), "{}", json);

    let (ok, rewound, stderr) = run_koto(tmp.path(), &["rewind", "orch"]);
    assert!(ok, "rewind failed: {} {}", stderr, rewound);
    let mut linked: Vec<&str> = rewound["children"]
        .as_array()
        .map(|c| c.iter().filter_map(|c| c["name"].as_str()).collect())
        .unwrap_or_default();
    linked.sort();
    assert_eq!(
        linked,
        vec!["orch.task-a", "orch.task-b", "orch.task-c"],
        "the old children are still linked, at their names: {}",
        rewound
    );

    let (ok, json, _) = run_koto(tmp.path(), &["status", "orch"]);
    assert!(ok);
    assert!(json.get("superseded_branches").is_none(), "{}", json);

    let (ok, json, _) = run_koto(tmp.path(), &["workflows", "--children", "orch~1"]);
    assert!(ok);
    assert_eq!(json.as_array().map(Vec::len), Some(0), "{}", json);
}

/// `--epoch` names an epoch of a parent's registrations; a session that
/// registers no children has none, and the listing is refused.
#[test]
fn workflows_epoch_is_refused_for_a_parent_with_no_registrations() {
    let tmp = TempDir::new().unwrap();
    let src = write_simple_template(tmp.path());
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &["init", "plain", "--template", src.to_str().unwrap()],
    );
    assert!(ok, "{}", stderr);
    let (ok, json, _) = run_koto(
        tmp.path(),
        &["workflows", "--children", "plain", "--epoch", "0"],
    );
    assert!(!ok, "refused: {}", json);
    let (ok, json, _) = run_koto(tmp.path(), &["workflows", "--children", "plain"]);
    assert!(ok, "{}", json);
    assert_eq!(json.as_array().map(Vec::len), Some(0), "{}", json);
}

fn state_path_exists(dir: &Path, name: &str) -> bool {
    session_state_path(dir, name).exists()
}

// -----------------------------------------------------------------------
// Test 6: a rewind from a state after the batch keeps the epoch
// -----------------------------------------------------------------------

/// A parent that leaves its batching state `plan` for `waiting_record` and
/// ends at the failure terminal `done_waiting`; from `waiting_record` it can
/// go back to `plan`.
const WAITING_PARENT: &str = r#"---
name: waiting-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      park:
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
      - target: waiting_record
        when:
          park: yes
  waiting_record:
    accepts:
      go:
        type: enum
        required: true
        values: [stop, back]
    transitions:
      - target: done_waiting
        when:
          go: stop
      - target: plan
        when:
          go: back
  done_waiting:
    terminal: true
    failure: true
---

## plan

Plan.

## waiting_record

Record.

## done_waiting

Waiting.
"#;

fn step(dir: &Path, args: &[&str]) -> serde_json::Value {
    let (ok, json, stderr) = run_koto(dir, args);
    assert!(ok, "{:?}: {} {}", args, stderr, json);
    json
}

/// Spawn the batch, finish `finished`, let the parent collect them, and take
/// the parent on to `done_waiting`.
fn park_parent(dir: &Path, finished: &[&str]) {
    write_batch_templates(dir);
    let parent = dir.join("waiting.md");
    std::fs::write(&parent, WAITING_PARENT).unwrap();
    step(
        dir,
        &["init", "orch", "--template", parent.to_str().unwrap()],
    );
    step(dir, &["next", "orch", "--with-data", &tasks_payload()]);
    for task in finished {
        step(
            dir,
            &[
                "next",
                &format!("orch.{}", task),
                "--with-data",
                r#"{"marker":"done"}"#,
                "--no-cleanup",
            ],
        );
    }
    step(dir, &["next", "orch", "--no-cleanup"]);
    let park = tasks_payload().replacen('{', r#"{"park":"yes","#, 1);
    step(dir, &["next", "orch", "--with-data", &park, "--no-cleanup"]);
    let stopped = step(
        dir,
        &[
            "next",
            "orch",
            "--with-data",
            r#"{"go":"stop"}"#,
            "--no-cleanup",
        ],
    );
    assert_eq!(stopped["state"], "done_waiting", "{}", stopped);
}

/// Rewind the parked parent, go back to `plan` and submit the same tasks.
/// Asserts the epoch and the listed children are as they were, and returns
/// the resubmission's response.
fn rewind_and_go_back(dir: &Path, listed: &[&str]) -> serde_json::Value {
    let before = session_names(dir);
    let rewound = step(dir, &["rewind", "orch"]);
    assert_eq!(rewound["state"], "waiting_record", "{}", rewound);
    assert_eq!(rewound["epoch"].as_u64(), Some(0), "{}", rewound);
    step(
        dir,
        &[
            "next",
            "orch",
            "--with-data",
            r#"{"go":"back"}"#,
            "--no-cleanup",
        ],
    );
    let resubmitted = step(
        dir,
        &[
            "next",
            "orch",
            "--with-data",
            &tasks_payload(),
            "--no-cleanup",
        ],
    );
    assert_eq!(session_names(dir), before, "nothing was spawned");
    let names = names_of(&step(dir, &["workflows", "--children", "orch"]));
    assert_eq!(names, listed, "the children are still the current epoch's");
    assert!(registrations(dir, "orch").iter().all(|(_, _, e)| *e == 0));
    resubmitted
}

/// Each task's outcome in the response's `scheduler.materialized_children`.
fn outcomes(json: &serde_json::Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = json["scheduler"]["materialized_children"]
        .as_array()
        .unwrap_or_else(|| panic!("no materialized children in {}", json))
        .iter()
        .map(|c| {
            (
                c["task"].as_str().unwrap().to_string(),
                c["outcome"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

const CHILDREN: [&str; 3] = ["orch.task-a", "orch.task-b", "orch.task-c"];

/// Drop the parent's registrations and marker and its records' child ids:
/// the log an older koto left.
fn make_legacy(dir: &Path) {
    let path = session_state_path(dir, "orch");
    let mut out = String::new();
    let mut seq = 0u64;
    for (i, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        if i > 0 {
            if v["type"] == "child_registered" || v["type"] == "child_list_begun" {
                continue;
            }
            if v["type"] == "child_completed" {
                v["payload"].as_object_mut().unwrap().remove("session_id");
            }
            seq += 1;
            v["seq"] = serde_json::json!(seq);
        }
        out.push_str(&format!("{}\n", v));
    }
    std::fs::write(&path, out).unwrap();
}

fn all_success() -> Vec<(String, String)> {
    TASKS
        .iter()
        .map(|t| (t.to_string(), "success".to_string()))
        .collect()
}

#[test]
fn a_rewind_from_a_later_state_keeps_the_children() {
    let tmp = TempDir::new().unwrap();
    park_parent(tmp.path(), &TASKS);
    let json = rewind_and_go_back(tmp.path(), &CHILDREN);
    assert_eq!(outcomes(&json), all_success(), "{}", json);
}

/// The same for a parent whose log an older koto wrote: it registers the
/// children it has once it is back in `plan`, all in epoch 0.
#[test]
fn a_legacy_parent_rewound_from_a_later_state_keeps_its_children() {
    let tmp = TempDir::new().unwrap();
    park_parent(tmp.path(), &TASKS);
    make_legacy(tmp.path());
    assert!(registrations(tmp.path(), "orch").is_empty());
    let json = rewind_and_go_back(tmp.path(), &CHILDREN);
    assert_eq!(outcomes(&json), all_success(), "{}", json);
    assert_eq!(registrations(tmp.path(), "orch").len(), 3);
}

/// A child collected and then cleaned up before the rewind keeps its result.
#[test]
fn a_collected_and_removed_child_still_counts_after_a_later_rewind() {
    let tmp = TempDir::new().unwrap();
    park_parent(tmp.path(), &TASKS);
    step(tmp.path(), &["session", "cleanup", "orch.task-a"]);
    let json = rewind_and_go_back(tmp.path(), &CHILDREN[1..]);
    assert_eq!(outcomes(&json), all_success(), "{}", json);
}

/// A child still unfinished at the rewind is found again at its name.
#[test]
fn an_unfinished_child_is_found_again_after_a_later_rewind() {
    let tmp = TempDir::new().unwrap();
    park_parent(tmp.path(), &["task-a", "task-b"]);
    let json = rewind_and_go_back(tmp.path(), &CHILDREN);
    let c = json["scheduler"]["materialized_children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["task"] == "task-c")
        .unwrap();
    assert_eq!(c["name"], "orch.task-c", "{}", json);
    assert_ne!(c["outcome"], "success", "{}", json);
}
