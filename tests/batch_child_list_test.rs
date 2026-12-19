//! A batch parent finds its children from its own log
//! (DESIGN-parent-child-list.md, step 1 of PLAN-parent-child-list.md).
//!
//! The scheduler registers each child in the parent's log, with the id it
//! mints for the child, before it creates the child. The scheduler and the
//! `children-complete` gate then read the parent's children from those
//! registrations, by name, and list the store no more. A parent that was
//! running a batch before the list existed backfills its registrations once,
//! from one listing, and is never listed again.
//!
//! The spawn and crossover cases build their sessions through the CLI. The
//! cases that count store calls run the scheduler and the gate in process
//! over a `LocalBackend` that records what it was asked, since the CLI
//! builds its own backend.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/counting_backend.rs"]
mod counting_backend;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use assert_cmd::Command;
use assert_fs::TempDir;
use counting_backend::{Call, CountingBackend};
use koto::engine::types::{Event, EventPayload};
use koto::session::SessionBackend;
use koto::template::types::CompiledTemplate;

/// Serializes the in-process cases that set `KOTO_HOME`, which moves the
/// template compile cache out of the home directory.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn koto_cmd(dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.current_dir(dir);
    cmd.env("KOTO_SESSIONS_BASE", sessions_base(dir));
    cmd.env("KOTO_HOME", dir.join("koto-home"));
    cmd.env("HOME", dir);
    cmd
}

fn sessions_base(dir: &Path) -> PathBuf {
    let base = dir.join("sessions");
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn run_koto(dir: &Path, args: &[&str]) -> (bool, serde_json::Value, String) {
    let output = koto_cmd(dir).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let last = stdout.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
    let json: serde_json::Value = serde_json::from_str(last).unwrap_or(serde_json::Value::Null);
    (output.status.success(), json, stderr)
}

/// A parent that materializes children on `plan` and carries a
/// `children-complete` gate there. It leaves `plan` only on `finalize`, so
/// it stays put while the tests look at its children.
const PARENT_TEMPLATE: &str = r#"---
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

Plan the batch.

## summarize

Summarize results.
"#;

/// A child with a success and a failure terminal.
const CHILD_TEMPLATE: &str = r#"---
name: batch-child
version: "1.0"
initial_state: work
states:
  work:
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

Do the work.

## done

Done.

## failed

Failed.
"#;

const TASKS: [&str; 3] = ["alpha", "beta", "gamma"];

fn tasks_json() -> serde_json::Value {
    serde_json::json!({
        "tasks": TASKS
            .iter()
            .map(|t| serde_json::json!({"name": t, "waits_on": [], "vars": {}}))
            .collect::<Vec<_>>()
    })
}

/// Write the templates and `koto init` the parent.
fn init_parent(dir: &Path) {
    std::fs::write(dir.join("child.md"), CHILD_TEMPLATE).unwrap();
    let parent = dir.join("parent.md");
    std::fs::write(&parent, PARENT_TEMPLATE).unwrap();
    let (ok, _, stderr) = run_koto(
        dir,
        &["init", "parent", "--template", parent.to_str().unwrap()],
    );
    assert!(ok, "parent init failed: {}", stderr);
}

/// Init the parent and submit the three-task batch, which spawns all three.
fn spawn_batch(dir: &Path) {
    init_parent(dir);
    let payload = tasks_json().to_string();
    let (ok, _, stderr) = run_koto(dir, &["next", "parent", "--with-data", &payload]);
    assert!(ok, "batch submission failed: {}", stderr);
}

fn state_path(dir: &Path, name: &str) -> PathBuf {
    sessions_base(dir)
        .join(name)
        .join(format!("koto-{}.state.jsonl", name))
}

/// The parent's log lines, header first.
fn log_lines(dir: &Path, name: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(state_path(dir, name))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn events_of_type(dir: &Path, name: &str, event_type: &str) -> Vec<serde_json::Value> {
    log_lines(dir, name)
        .into_iter()
        .filter(|l| l["type"] == event_type)
        .collect()
}

fn header_session_id(dir: &Path, name: &str) -> String {
    log_lines(dir, name)[0]["session_id"]
        .as_str()
        .expect("header session_id")
        .to_string()
}

/// The parent's compiled template, from the path its log records.
fn parent_template(events: &[Event]) -> CompiledTemplate {
    let path = events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::WorkflowInitialized { template_path, .. } => Some(template_path.clone()),
            _ => None,
        })
        .expect("parent workflow_initialized");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The gate's output for the parent, read through `backend`.
fn gate_output(backend: &dyn SessionBackend) -> serde_json::Value {
    let (_, events) = backend.read_events("parent").unwrap();
    let template = parent_template(&events);
    let (_, output) = koto::cli::batch::build_children_complete_output(
        backend, "parent", &events, &template, "plan", None,
    );
    output
}

/// Each child's `(name, state)` in the gate's output.
fn gate_children(output: &serde_json::Value) -> Vec<(String, String)> {
    output["children"]
        .as_array()
        .expect("gate children")
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_string(),
                c["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A three-task batch spawn leaves three registrations in the parent's log,
/// each naming its child's id (the id the child's header carries), name,
/// task and epoch 0.
#[test]
fn a_batch_spawn_registers_each_child_with_its_header_id() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    let registrations = events_of_type(tmp.path(), "parent", "child_registered");
    assert_eq!(
        registrations.len(),
        3,
        "one registration per child: {:?}",
        registrations
    );
    for task in TASKS {
        let name = format!("parent.{}", task);
        let reg = registrations
            .iter()
            .find(|r| r["payload"]["task_name"] == task)
            .unwrap_or_else(|| panic!("no registration for {}", task));
        assert_eq!(reg["payload"]["name"], name.as_str());
        assert_eq!(reg["payload"]["epoch"], 0);
        assert_eq!(
            reg["payload"]["session_id"].as_str().unwrap(),
            header_session_id(tmp.path(), &name),
            "the registered id is the child header's session_id"
        );
    }
    assert!(
        events_of_type(tmp.path(), "parent", "child_list_begun").is_empty(),
        "a batch spawned under the child list needs no backfill marker"
    );
}

/// The scheduler appends each child's registration to the parent's log
/// before it creates the child, and lists the store no more once the
/// children are registered: neither a second scheduler run nor the gate
/// makes a listing call, and the gate lists all three children with their
/// states.
#[test]
fn registration_precedes_creation_and_a_registered_batch_is_never_listed() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let base = sessions_base(tmp.path());
    let backend = CountingBackend::new(&base);

    // The submission the CLI would have recorded, appended directly so the
    // in-process scheduler is the one that spawns.
    let mut fields = HashMap::new();
    fields.insert("tasks".to_string(), tasks_json()["tasks"].clone());
    backend
        .append_event(
            "parent",
            &EventPayload::EvidenceSubmitted {
                state: "plan".to_string(),
                fields,
                submitter_cwd: Some(tmp.path().to_path_buf()),
                source: None,
                exported_fields: None,
            },
            "2026-01-01T00:00:01Z",
        )
        .unwrap();

    let (_, events) = backend.read_events("parent").unwrap();
    let template = parent_template(&events);
    backend.reset();
    {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("KOTO_HOME", tmp.path().join("koto-home"));
        let outcome =
            koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events);
        std::env::remove_var("KOTO_HOME");
        outcome.expect("scheduler run");
    }

    let calls = backend.calls();
    for task in TASKS {
        let name = format!("parent.{}", task);
        let created = calls
            .iter()
            .position(|c| *c == Call::Init(name.clone()))
            .unwrap_or_else(|| panic!("{} was not created: {:?}", name, calls));
        let registered_before = calls[..created]
            .iter()
            .filter(|c| **c == Call::Append("parent".into(), "child_registered".into()))
            .count();
        let created_before = calls[..created]
            .iter()
            .filter(|c| matches!(c, Call::Init(_)))
            .count();
        assert_eq!(
            registered_before,
            created_before + 1,
            "{}'s registration comes before it is created: {:?}",
            name,
            calls
        );
    }
    let (_, events) = backend.read_events("parent").unwrap();
    let registered = koto::cli::child_list::registered_children(&events);
    assert_eq!(registered.len(), 3);
    for child in &registered {
        assert_eq!(
            backend.read_header(&child.name).unwrap().session_id,
            child.session_id
        );
    }

    // A second advance of the registered batch: the scheduler and the gate.
    backend.reset();
    koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events)
        .expect("second scheduler run");
    let output = gate_output(&backend);
    assert_eq!(
        backend.list_count(),
        0,
        "a registered batch is read by name, never listed: {:?}",
        backend.calls()
    );
    let mut children = gate_children(&output);
    children.sort();
    assert_eq!(
        children,
        TASKS
            .iter()
            .map(|t| (format!("parent.{}", t), "work".to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(output["total"], 3);
}

/// Rewrite the parent's log without its registrations and marker, the log
/// a parent that ran its batch before the child list carries, renumbering
/// the events so their seqs stay contiguous.
fn strip_child_list(dir: &Path) {
    let path = state_path(dir, "parent");
    let mut out = String::new();
    let mut seq = 0u64;
    for (i, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        if i > 0 {
            if v["type"] == "child_registered" || v["type"] == "child_list_begun" {
                continue;
            }
            seq += 1;
            v["seq"] = serde_json::json!(seq);
        }
        out.push_str(&serde_json::to_string(&v).unwrap());
        out.push('\n');
    }
    std::fs::write(&path, out).unwrap();
}

/// A parent that spawned its batch before the child list, with one child
/// finished and removed so only its legacy `child_completed` record is
/// left, backfills on its first advance: it registers each child its
/// header names, appends one `child_list_begun`, and the gate reports what
/// it reported before. Its next advance makes no listing call.
#[test]
fn a_legacy_batch_backfills_once_and_reads_the_same() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    // alpha finishes and is removed; its record on the parent is all that's
    // left of it.
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &[
            "next",
            "parent.alpha",
            "--with-data",
            r#"{"marker": "done"}"#,
        ],
    );
    assert!(ok, "driving alpha failed: {}", stderr);
    let (ok, _, stderr) = run_koto(tmp.path(), &["session", "cleanup", "parent.alpha"]);
    assert!(ok, "removing alpha failed: {}", stderr);

    strip_child_list(tmp.path());
    // The record a build before the child list wrote names no child id.
    let path = state_path(tmp.path(), "parent");
    let legacy: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|l| {
            let mut v: serde_json::Value = serde_json::from_str(l).unwrap();
            if v["type"] == "child_completed" {
                v["payload"].as_object_mut().unwrap().remove("session_id");
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        })
        .collect();
    std::fs::write(&path, legacy).unwrap();
    assert!(events_of_type(tmp.path(), "parent", "child_registered").is_empty());
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_completed").len(),
        1
    );

    // What the gate reports from the header scan, before the backfill.
    let base = sessions_base(tmp.path());
    let backend = CountingBackend::new(&base);
    let before = gate_output(&backend);
    assert!(backend.list_count() > 0, "the legacy log is scanned");

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the first advance failed: {}", stderr);

    let markers = events_of_type(tmp.path(), "parent", "child_list_begun");
    assert_eq!(markers.len(), 1, "one marker: {:?}", markers);
    assert_eq!(markers[0]["payload"]["epoch"], 0);
    assert_eq!(markers[0]["payload"]["source"], "backfill");
    let registrations = events_of_type(tmp.path(), "parent", "child_registered");
    let mut registered: Vec<(String, String)> = registrations
        .iter()
        .map(|r| {
            (
                r["payload"]["name"].as_str().unwrap().to_string(),
                r["payload"]["session_id"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    registered.sort();
    assert_eq!(
        registered,
        ["parent.beta", "parent.gamma"]
            .iter()
            .map(|n| (n.to_string(), header_session_id(tmp.path(), n)))
            .collect::<Vec<_>>(),
        "the children still in the store are registered with their header ids"
    );

    backend.reset();
    let after = gate_output(&backend);
    assert_eq!(
        backend.list_count(),
        0,
        "the backfilled parent is read by name: {:?}",
        backend.calls()
    );
    for key in ["total", "completed", "pending", "success", "failed"] {
        assert_eq!(after[key], before[key], "{} differs", key);
    }
    let mut before_children = gate_children(&before);
    let mut after_children = gate_children(&after);
    before_children.sort();
    after_children.sort();
    assert_eq!(after_children, before_children);

    // The next advance doesn't backfill again.
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the second advance failed: {}", stderr);
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_list_begun").len(),
        1
    );
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_registered").len(),
        2
    );
}

/// The backfill registers only the store's sessions that are this parent's
/// children: a session whose header names another parent, or whose
/// `parent_session_id` isn't this parent's id, is left out.
#[test]
fn the_backfill_registers_only_this_parents_children() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    strip_child_list(tmp.path());

    // gamma's header claims an earlier parent of the same name.
    let gamma = state_path(tmp.path(), "parent.gamma");
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(&gamma)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines[0]["parent_session_id"] = serde_json::json!("some-other-parent-id");
    let text: String = lines
        .iter()
        .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
        .collect();
    std::fs::write(&gamma, text).unwrap();

    let base = sessions_base(tmp.path());
    let backend = CountingBackend::new(&base);
    let outcome = koto::cli::child_list::backfill_if_needed(&backend, "parent").unwrap();
    let koto::cli::child_list::Backfill::Registered(children) = outcome else {
        panic!("the legacy parent backfills");
    };
    let mut names: Vec<String> = children.into_iter().map(|c| c.name).collect();
    names.sort();
    assert_eq!(names, vec!["parent.alpha", "parent.beta"]);
    assert_eq!(backend.list_count(), 1);

    // A second call does nothing: the marker is there.
    backend.reset();
    assert_eq!(
        koto::cli::child_list::backfill_if_needed(&backend, "parent").unwrap(),
        koto::cli::child_list::Backfill::NotNeeded
    );
    assert_eq!(backend.list_count(), 0);
}

/// A parent whose log shows no spawned children has nothing to backfill and
/// is not listed.
#[test]
fn a_parent_with_no_children_is_not_backfilled() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    assert_eq!(
        koto::cli::child_list::backfill_if_needed(&backend, "parent").unwrap(),
        koto::cli::child_list::Backfill::NotNeeded
    );
    assert_eq!(backend.list_count(), 0);
}

/// A scheduler run on a legacy batch that no caller backfilled (a tick that
/// only reached the batch state during its advance holds no batch lock)
/// takes the lock itself, backfills, and spawns nothing the parent already
/// has. With the lock held elsewhere it registers nothing and says why.
#[test]
fn the_scheduler_backfills_under_the_batch_lock_it_takes() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    strip_child_list(tmp.path());
    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let (_, events) = backend.read_events("parent").unwrap();
    let template = parent_template(&events);

    // Another tick holds the parent's batch lock.
    {
        let _held = backend.lock_state_file("parent").unwrap();
        let outcome =
            koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events)
                .unwrap();
        match outcome {
            koto::cli::batch::SchedulerOutcome::Error { reason } => {
                assert!(reason.contains("batch lock"), "{}", reason)
            }
            other => panic!("expected an error while the lock is held: {:?}", other),
        }
        assert!(events_of_type(tmp.path(), "parent", "child_list_begun").is_empty());
        assert!(events_of_type(tmp.path(), "parent", "child_registered").is_empty());
    }

    backend.reset();
    koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events)
        .expect("scheduler run");
    assert_eq!(backend.list_count(), 1, "one listing, for the backfill");
    assert!(
        !backend.calls().iter().any(|c| matches!(c, Call::Init(_))),
        "no child is created again: {:?}",
        backend.calls()
    );
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_list_begun").len(),
        1
    );
    let mut registered: Vec<(String, String)> =
        events_of_type(tmp.path(), "parent", "child_registered")
            .iter()
            .map(|r| {
                (
                    r["payload"]["name"].as_str().unwrap().to_string(),
                    r["payload"]["session_id"].as_str().unwrap().to_string(),
                )
            })
            .collect();
    registered.sort();
    assert_eq!(
        registered,
        TASKS
            .iter()
            .map(|t| {
                let n = format!("parent.{}", t);
                let id = header_session_id(tmp.path(), &n);
                (n, id)
            })
            .collect::<Vec<_>>()
    );
}

/// A child that a session at its name doesn't carry the registered id of is
/// not this parent's child: the gate doesn't read it as one.
#[test]
fn a_session_with_another_id_at_a_registered_name_is_not_the_child() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    let beta = state_path(tmp.path(), "parent.beta");
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(&beta)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines[0]["session_id"] = serde_json::json!("a-different-session");
    let text: String = lines
        .iter()
        .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
        .collect();
    std::fs::write(&beta, text).unwrap();

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let beta_entry = output["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "parent.beta")
        .expect("beta is still a submitted task");
    assert_eq!(
        beta_entry["state"], "",
        "the session at beta's name is not read as beta: {}",
        beta_entry
    );
    assert_eq!(backend.list_count(), 0);
}

/// The new events read back through the reader crate, and a log holding
/// them reads without error.
#[test]
fn a_log_holding_the_new_events_reads_in_the_reader_crate() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    strip_child_list(tmp.path());
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "advance failed: {}", stderr);

    let backend = koto::session::local::LocalBackend::with_base_dir(sessions_base(tmp.path()));
    let (_, events) = backend.read_events("parent").unwrap();
    let registered = events
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ChildRegistered(_)))
        .count();
    let begun = events
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ChildListBegun(_)))
        .count();
    assert_eq!(registered, 3);
    assert_eq!(begun, 1);
    let (ok, status, stderr) = run_koto(tmp.path(), &["status", "parent"]);
    assert!(ok, "status failed: {}", stderr);
    assert_eq!(status["current_state"], "plan");
}
