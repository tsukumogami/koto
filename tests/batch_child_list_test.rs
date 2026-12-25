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

/// `call`, with this process on the koto root [`koto_cmd`] gives a command
/// on `backend`'s store, so it finds the templates those commands cached.
fn under_root<T>(backend: &dyn SessionBackend, call: impl FnOnce() -> T) -> T {
    let sessions = backend.session_dir("parent");
    let dir = sessions.ancestors().nth(2).unwrap();
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("KOTO_HOME", dir.join("koto-home"));
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    std::env::remove_var("KOTO_HOME");
    out.unwrap_or_else(|e| std::panic::resume_unwind(e))
}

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
    let (_, output) = under_root(backend, || {
        koto::cli::batch::build_children_complete_output(
            backend, "parent", &events, &template, "plan", None,
        )
    });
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
    // The parent's advance collects alpha, which leaves the record an older
    // koto's child wrote on its own terminal tick.
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "collecting alpha failed: {}", stderr);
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

/// A child whose header can't be read stops the backfill: no registration,
/// no marker and no new child, and the advance after it is repaired
/// registers every child.
#[test]
fn a_child_with_an_unreadable_header_stops_the_backfill() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    strip_child_list(tmp.path());
    let parent = std::fs::read(state_path(tmp.path(), "parent")).unwrap();
    let beta = state_path(tmp.path(), "parent.beta");
    let good = std::fs::read(&beta).unwrap();
    std::fs::write(&beta, "not a header\n").unwrap();

    let (ok, json, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(!ok, "the advance went on: {} {}", json, stderr);
    assert!(json.to_string().contains("parent.beta"), "{}", json);
    assert_eq!(
        std::fs::read(state_path(tmp.path(), "parent")).unwrap(),
        parent,
        "the parent's log changed"
    );
    assert!(!state_path(tmp.path(), "parent.beta-2").exists());

    std::fs::write(&beta, good).unwrap();
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the advance after the repair failed: {}", stderr);
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_registered").len(),
        3
    );
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_list_begun").len(),
        1
    );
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

// --- Step 2: the parent collects its children's results itself ----------

/// The gate's entry for `name`.
fn gate_entry(output: &serde_json::Value, name: &str) -> serde_json::Value {
    output["children"]
        .as_array()
        .expect("gate children")
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no gate entry for {}: {}", name, output))
        .clone()
}

/// Drive one child of the batch to its `done` or `failed` terminal.
fn finish_child(dir: &Path, name: &str, marker: &str) {
    let data = format!(r#"{{"marker": "{}"}}"#, marker);
    let (ok, _, stderr) = run_koto(dir, &["next", name, "--with-data", &data]);
    assert!(ok, "driving {} failed: {}", name, stderr);
}

/// The parent's `child_completed` records, as `(task, session_id)`.
fn completions(dir: &Path) -> Vec<(String, Option<String>)> {
    events_of_type(dir, "parent", "child_completed")
        .iter()
        .map(|e| {
            (
                e["payload"]["task_name"].as_str().unwrap().to_string(),
                e["payload"]["session_id"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// A child's terminal tick writes only its own log: with the parent's state
/// file read-only the child still finishes cleanly, and the parent's file is
/// left byte for byte as it was. Once the parent can be written again, its
/// next advance collects the child and reports its result.
#[test]
fn a_child_finishes_without_writing_its_parent() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    let parent_file = state_path(tmp.path(), "parent");
    let before = std::fs::read(&parent_file).unwrap();
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o444)).unwrap();

    let output = koto_cmd(tmp.path())
        .args([
            "next",
            "parent.alpha",
            "--with-data",
            r#"{"marker": "done"}"#,
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        output.status.success(),
        "the child's tick failed: {}",
        stderr
    );
    assert!(
        !stderr.contains("warning"),
        "the child's tick warned about its parent: {}",
        stderr
    );
    assert_eq!(
        std::fs::read(&parent_file).unwrap(),
        before,
        "the child's tick left the parent's file as it was"
    );

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(
        completions(tmp.path()),
        vec![(
            "alpha".to_string(),
            Some(header_session_id(tmp.path(), "parent.alpha"))
        )],
        "the parent recorded alpha under its registered id"
    );
    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let alpha = gate_entry(&gate_output(&backend), "parent.alpha");
    assert_eq!(alpha["outcome"], "success", "{}", alpha);
    assert_eq!(alpha["result"]["status"], "success", "{}", alpha);
}

/// Of a batch of three, two finish and the parent collects them; one of the
/// two is then removed. The gate still reports both results, from the
/// parent's own records, and the third child running.
#[test]
fn a_collected_child_removed_afterwards_keeps_its_result() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    finish_child(tmp.path(), "parent.alpha", "done");
    finish_child(tmp.path(), "parent.beta", "fail");
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    let (ok, _, stderr) = run_koto(tmp.path(), &["session", "cleanup", "parent.alpha"]);
    assert!(ok, "removing alpha failed: {}", stderr);
    assert!(!state_path(tmp.path(), "parent.alpha").exists());

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the later advance failed: {}", stderr);
    assert!(
        !state_path(tmp.path(), "parent.alpha").exists(),
        "a collected child is not spawned again"
    );

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let alpha = gate_entry(&output, "parent.alpha");
    assert_eq!(alpha["outcome"], "success", "{}", alpha);
    assert_eq!(alpha["result"]["status"], "success", "{}", alpha);
    assert!(alpha.get("child_missing").is_none(), "{}", alpha);
    let beta = gate_entry(&output, "parent.beta");
    assert_eq!(beta["outcome"], "failure", "{}", beta);
    assert_eq!(beta["result"]["status"], "failure", "{}", beta);
    let gamma = gate_entry(&output, "parent.gamma");
    assert_eq!(gamma["state"], "work", "{}", gamma);
    assert_eq!(gamma["outcome"], "pending", "{}", gamma);
    assert_eq!(output["success"], 1);
    assert_eq!(output["failed"], 1);
    assert_eq!(output["pending"], 1);
}

/// A registered child whose name now holds a session with another id, or no
/// session at all, is reported missing: it stays outstanding, the batch
/// needs attention, and the scheduler doesn't create it again.
#[test]
fn a_missing_child_is_reported_and_not_respawned() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());

    // beta's name now holds another session.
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
    std::fs::write(&beta, &text).unwrap();
    // gamma's name holds nothing.
    std::fs::remove_dir_all(sessions_base(tmp.path()).join("parent.gamma")).unwrap();
    let registrations = events_of_type(tmp.path(), "parent", "child_registered").len();

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert!(
        !state_path(tmp.path(), "parent.gamma").exists(),
        "a missing child is not spawned again"
    );
    assert_eq!(std::fs::read_to_string(&beta).unwrap(), text);
    assert_eq!(
        events_of_type(tmp.path(), "parent", "child_registered").len(),
        registrations,
        "nothing was registered again"
    );
    assert!(completions(tmp.path()).is_empty());

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let outstanding: Vec<&str> = output["outstanding"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for name in ["parent.beta", "parent.gamma"] {
        let entry = gate_entry(&output, name);
        assert_eq!(entry["child_missing"], true, "{}", entry);
        assert_eq!(entry["outcome"], "pending", "{}", entry);
        assert!(outstanding.contains(&name), "{} outstanding", name);
    }
    assert!(gate_entry(&output, "parent.alpha")
        .get("child_missing")
        .is_none());
    assert_eq!(output["needs_attention"], true);
    assert_eq!(output["all_complete"], false);
}

/// A child that exists but can't be read is reported pending and
/// unreadable, and the next advance reads it again.
#[test]
fn an_unreadable_child_is_pending_and_read_again() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    let alpha = state_path(tmp.path(), "parent.alpha");
    let good = std::fs::read_to_string(&alpha).unwrap();
    std::fs::write(&alpha, "not a state file\n").unwrap();

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let entry = gate_entry(&output, "parent.alpha");
    assert_eq!(entry["unreadable"], true, "{}", entry);
    assert_eq!(entry["outcome"], "pending", "{}", entry);
    assert!(entry.get("child_missing").is_none(), "{}", entry);
    assert_eq!(output["needs_attention"], true);

    std::fs::write(&alpha, good).unwrap();
    finish_child(tmp.path(), "parent.alpha", "done");
    backend.reset();
    let output = gate_output(&backend);
    assert!(
        backend
            .calls()
            .contains(&Call::ReadEvents("parent.alpha".to_string())),
        "alpha is read again: {:?}",
        backend.calls()
    );
    let entry = gate_entry(&output, "parent.alpha");
    assert!(entry.get("unreadable").is_none(), "{}", entry);
    assert_eq!(entry["outcome"], "success", "{}", entry);
}

/// Once the parent has collected a child, no later advance reads it: not
/// the collection, the scheduler or the gate.
#[test]
fn a_collected_child_is_not_read_again() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    finish_child(tmp.path(), "parent.alpha", "done");
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(completions(tmp.path()).len(), 1);

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let (_, events) = backend.read_events("parent").unwrap();
    let template = parent_template(&events);
    backend.reset();
    let collection = under_root(&backend, || {
        koto::cli::child_list::collect(&backend, "parent", &events, || Some(()))
    });
    assert!(collection.completions.is_empty());
    koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events)
        .expect("scheduler run");
    let output = under_root(&backend, || {
        koto::cli::batch::build_children_complete_output_with(
            &backend,
            "parent",
            &events,
            &template,
            "plan",
            None,
            Some(collection.reads),
        )
    })
    .1;
    let calls = backend.calls();
    assert!(
        !calls.contains(&Call::ReadEvents("parent.alpha".to_string())),
        "a collected child is not read: {:?}",
        calls
    );
    assert!(calls.contains(&Call::ReadEvents("parent.beta".to_string())));
    assert_eq!(backend.list_count(), 0);
    let alpha = gate_entry(&output, "parent.alpha");
    assert_eq!(alpha["outcome"], "success", "{}", alpha);
    assert_eq!(alpha["result"]["status"], "success", "{}", alpha);
}

/// The batch parent of [`PARENT_TEMPLATE`], with its `children-complete`
/// gate declared `overridable: false` and guarding the edge to `summarize`,
/// so `koto next --to summarize` evaluates it before taking the edge.
const GUARDED_PARENT_TEMPLATE: &str = r#"---
name: batch-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
    gates:
      done:
        type: children-complete
        overridable: false
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          gates.done.all_complete: true
  summarize:
    terminal: true
---

## plan

Plan the batch.

## summarize

Summarize results.
"#;

/// The `--to` guard check reads the gate before that path takes any lock,
/// and a refused `--to` leaves the log untouched. So with one child
/// finished and two still running, a refused `--to` collects nothing: the
/// parent's file is byte for byte as it was. The next advance collects.
#[test]
fn a_refused_directed_move_collects_nothing() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("child.md"), CHILD_TEMPLATE).unwrap();
    let parent = tmp.path().join("parent.md");
    std::fs::write(&parent, GUARDED_PARENT_TEMPLATE).unwrap();
    let (ok, _, stderr) = run_koto(
        tmp.path(),
        &["init", "parent", "--template", parent.to_str().unwrap()],
    );
    assert!(ok, "parent init failed: {}", stderr);
    let payload = tasks_json().to_string();
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent", "--with-data", &payload]);
    assert!(ok, "batch submission failed: {}", stderr);
    finish_child(tmp.path(), "parent.alpha", "done");

    let parent_file = state_path(tmp.path(), "parent");
    let before = std::fs::read(&parent_file).unwrap();
    let (ok, _, _) = run_koto(tmp.path(), &["next", "parent", "--to", "summarize"]);
    assert!(!ok, "--to past an unfinished batch is refused");
    assert_eq!(
        std::fs::read(&parent_file).unwrap(),
        before,
        "a refused --to left the parent's file as it was"
    );
    assert!(completions(tmp.path()).is_empty());

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(
        completions(tmp.path()),
        vec![(
            "alpha".to_string(),
            Some(header_session_id(tmp.path(), "parent.alpha"))
        )],
        "the advance collected alpha"
    );
}

// --- Step 3: a lookalike name can't take a batch slot -------------------

/// `koto init` a session from `child.md`, with `--parent` when given.
fn init_child(dir: &Path, name: &str, parent: Option<&str>) -> (bool, String) {
    let template = dir.join("child.md");
    let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
    if let Some(p) = parent {
        args.extend(["--parent", p]);
    }
    let (ok, _, stderr) = run_koto(dir, &args);
    (ok, stderr)
}

/// The parent's registrations, as `task -> (name, session_id)`.
fn registrations(dir: &Path) -> HashMap<String, (String, String)> {
    events_of_type(dir, "parent", "child_registered")
        .iter()
        .map(|r| {
            (
                r["payload"]["task_name"].as_str().unwrap().to_string(),
                (
                    r["payload"]["name"].as_str().unwrap().to_string(),
                    r["payload"]["session_id"].as_str().unwrap().to_string(),
                ),
            )
        })
        .collect()
}

/// Submit a batch of `tasks`, none waiting on another.
fn submit_tasks(dir: &Path, tasks: &[&str]) -> serde_json::Value {
    let payload = serde_json::json!({
        "tasks": tasks
            .iter()
            .map(|t| serde_json::json!({"name": t, "waits_on": [], "vars": {}}))
            .collect::<Vec<_>>()
    });
    let (ok, json, stderr) = run_koto(
        dir,
        &["next", "parent", "--with-data", &payload.to_string()],
    );
    assert!(ok, "batch submission failed: {}", stderr);
    json
}

/// With `parent.beta` made as an ordinary session, the batch's `beta` gets
/// `parent.beta-2`, registered under `beta`. The batch finishes with
/// nothing outstanding, and the lookalike is left byte for byte as it was.
#[test]
fn a_lookalike_session_does_not_take_a_batch_slot() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let (ok, stderr) = init_child(tmp.path(), "parent.beta", None);
    assert!(ok, "lookalike init failed: {}", stderr);
    let lookalike = state_path(tmp.path(), "parent.beta");
    let before = std::fs::read(&lookalike).unwrap();

    submit_tasks(tmp.path(), &TASKS);
    let regs = registrations(tmp.path());
    let (beta_name, beta_id) = regs.get("beta").expect("beta registered").clone();
    assert_eq!(beta_name, "parent.beta-2");
    assert_eq!(beta_id, header_session_id(tmp.path(), "parent.beta-2"));
    assert_ne!(beta_id, header_session_id(tmp.path(), "parent.beta"));
    assert_eq!(regs["alpha"].0, "parent.alpha");
    assert_eq!(regs["gamma"].0, "parent.gamma");

    for name in ["parent.alpha", "parent.beta-2", "parent.gamma"] {
        finish_child(tmp.path(), name, "done");
    }
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    assert_eq!(output["outstanding"], serde_json::json!([]), "{}", output);
    assert_eq!(output["all_complete"], true, "{}", output);
    let names: Vec<String> = gate_children(&output).into_iter().map(|(n, _)| n).collect();
    assert!(names.contains(&"parent.beta-2".to_string()), "{:?}", names);
    assert!(!names.contains(&"parent.beta".to_string()), "{:?}", names);
    assert_eq!(
        std::fs::read(&lookalike).unwrap(),
        before,
        "the lookalike session is untouched"
    );
    assert_eq!(backend.list_count(), 0);
}

/// Tasks `beta` and `beta-2`, with `parent.beta` taken by a lookalike, each
/// get a child of their own, and neither is read as the other's.
#[test]
fn tasks_whose_names_collide_after_the_search_each_get_their_own_child() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let (ok, stderr) = init_child(tmp.path(), "parent.beta", None);
    assert!(ok, "lookalike init failed: {}", stderr);

    submit_tasks(tmp.path(), &["beta", "beta-2"]);
    let regs = registrations(tmp.path());
    let (beta_name, beta_id) = regs.get("beta").expect("beta registered").clone();
    let (beta2_name, beta2_id) = regs.get("beta-2").expect("beta-2 registered").clone();
    assert_ne!(beta_name, beta2_name);
    assert_ne!(beta_name, "parent.beta");
    assert_ne!(beta2_name, "parent.beta");
    assert_eq!(beta_id, header_session_id(tmp.path(), &beta_name));
    assert_eq!(beta2_id, header_session_id(tmp.path(), &beta2_name));

    // Only beta's child finishes; beta-2's stays running.
    finish_child(tmp.path(), &beta_name, "done");
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(
        completions(tmp.path()),
        vec![("beta".to_string(), Some(beta_id.clone()))]
    );

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    assert_eq!(gate_entry(&output, &beta_name)["state"], "done");
    assert_eq!(gate_entry(&output, &beta2_name)["state"], "work");
    assert_eq!(
        output["outstanding"],
        serde_json::json!([beta2_name]),
        "{}",
        output
    );
}

/// On a fresh parent, with `parent.task-b` held by a lookalike, the first
/// tick spawns `parent.task-b-2` and reports no orphan: the orphan list is
/// read from the registrations this tick wrote, not from the log as it was
/// before them, which had none and fell back to listing the store.
#[test]
fn a_suffixed_child_is_not_an_orphan_on_the_tick_that_spawns_it() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let (ok, stderr) = init_child(tmp.path(), "parent.task-b", None);
    assert!(ok, "lookalike init failed: {}", stderr);

    let json = submit_tasks(tmp.path(), &["task-a", "task-b"]);
    let regs = registrations(tmp.path());
    assert_eq!(regs["task-b"].0, "parent.task-b-2");
    let orphans = json["scheduler"]["feedback"]["orphan_candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no orphan_candidates: {}", json));
    assert!(
        orphans.is_empty(),
        "a child spawned this tick is reported as an orphan: {}",
        json
    );
}

/// `koto init <child> --parent <p>` leaves one registration in the parent's
/// log, naming the child and the id its header carries.
#[test]
fn init_with_parent_registers_the_child_under_its_header_id() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let (ok, stderr) = init_child(tmp.path(), "parent.extra", Some("parent"));
    assert!(ok, "child init failed: {}", stderr);

    let regs = events_of_type(tmp.path(), "parent", "child_registered");
    assert_eq!(regs.len(), 1, "{:?}", regs);
    assert_eq!(regs[0]["payload"]["name"], "parent.extra");
    assert_eq!(
        regs[0]["payload"]["session_id"].as_str().unwrap(),
        header_session_id(tmp.path(), "parent.extra")
    );
}

/// When the parent's log can't be written, `koto init --parent` fails and
/// creates no child.
#[test]
fn init_with_parent_creates_nothing_when_the_parent_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    let parent_file = state_path(tmp.path(), "parent");
    let before = std::fs::read(&parent_file).unwrap();
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o444)).unwrap();

    let template = tmp.path().join("child.md");
    let (ok, json, _) = run_koto(
        tmp.path(),
        &[
            "init",
            "parent.extra",
            "--template",
            template.to_str().unwrap(),
            "--parent",
            "parent",
        ],
    );
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!ok, "init must fail when the parent can't be written");
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|e| e.contains("was not created")),
        "fails on the registration: {}",
        json
    );
    assert!(
        !sessions_base(tmp.path()).join("parent.extra").exists(),
        "no child session exists"
    );
    assert_eq!(std::fs::read(&parent_file).unwrap(), before);
}

/// A parent whose only children were made with `koto init --parent` reads
/// them from its registrations: the gate lists them without listing the
/// store.
#[test]
fn a_parent_of_init_made_children_reads_them_without_a_listing() {
    let tmp = TempDir::new().unwrap();
    init_parent(tmp.path());
    for name in ["parent.one", "parent.two"] {
        let (ok, stderr) = init_child(tmp.path(), name, Some("parent"));
        assert!(ok, "child init failed: {}", stderr);
    }

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let mut names: Vec<String> = gate_children(&output).into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, vec!["parent.one", "parent.two"], "{}", output);
    assert_eq!(backend.list_count(), 0, "{:?}", backend.calls());
}

/// A task whose child is missing is not ready to drive.
#[test]
fn a_missing_child_is_not_ready_to_drive() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    std::fs::remove_dir_all(sessions_base(tmp.path()).join("parent.gamma")).unwrap();

    let (ok, json, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    let ledger = json["scheduler"]["materialized_children"]
        .as_array()
        .unwrap_or_else(|| panic!("no ledger: {}", json));
    let gamma = ledger
        .iter()
        .find(|e| e["name"] == "parent.gamma")
        .unwrap_or_else(|| panic!("no gamma entry: {}", json));
    assert_eq!(gamma["ready_to_drive"], false, "{}", gamma);
    let alpha = ledger.iter().find(|e| e["name"] == "parent.alpha").unwrap();
    assert_eq!(alpha["ready_to_drive"], true, "{}", alpha);
}

// --- Step 4: session cleanup collects a finished child before removing it

fn cleanup(dir: &Path, name: &str) -> (bool, String) {
    let (ok, _, stderr) = run_koto(dir, &["session", "cleanup", name]);
    (ok, stderr)
}

/// `name`'s gate entry's `outstanding` membership.
fn is_outstanding(output: &serde_json::Value, name: &str) -> bool {
    output["outstanding"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == name)
}

/// A finished child the parent hasn't collected is collected by the cleanup
/// that removes it: the parent's log gains alpha's `child_completed` under
/// its registered id, and the parent's next gate reports alpha's result,
/// beta's once it finishes, and gamma running.
#[test]
fn cleanup_collects_a_finished_child_before_removing_it() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    finish_child(tmp.path(), "parent.alpha", "done");
    let alpha_id = header_session_id(tmp.path(), "parent.alpha");
    assert!(completions(tmp.path()).is_empty());

    let (ok, stderr) = cleanup(tmp.path(), "parent.alpha");
    assert!(ok, "cleanup failed: {}", stderr);
    assert!(!stderr.contains("couldn't record"), "{}", stderr);
    assert!(!state_path(tmp.path(), "parent.alpha").exists());
    assert_eq!(
        completions(tmp.path()),
        vec![("alpha".to_string(), Some(alpha_id))],
        "cleanup recorded alpha under its registered id"
    );
    let completed = events_of_type(tmp.path(), "parent", "child_completed");
    assert_eq!(completed[0]["payload"]["result"]["status"], "success");

    finish_child(tmp.path(), "parent.beta", "done");
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert!(
        !state_path(tmp.path(), "parent.alpha").exists(),
        "alpha is not spawned again"
    );

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let alpha = gate_entry(&output, "parent.alpha");
    assert_eq!(alpha["outcome"], "success", "{}", alpha);
    assert_eq!(alpha["result"]["status"], "success", "{}", alpha);
    assert!(alpha.get("child_missing").is_none(), "{}", alpha);
    let beta = gate_entry(&output, "parent.beta");
    assert_eq!(beta["outcome"], "success", "{}", beta);
    assert_eq!(beta["result"]["status"], "success", "{}", beta);
    let gamma = gate_entry(&output, "parent.gamma");
    assert_eq!(gamma["state"], "work", "{}", gamma);
    assert_eq!(gamma["outcome"], "pending", "{}", gamma);
}

/// Cleanup of a running child, of a child the parent already collected and
/// of a session no parent registered leaves every parent's log as it was.
#[test]
fn cleanup_writes_no_parent_log_when_there_is_nothing_to_collect() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    finish_child(tmp.path(), "parent.beta", "done");
    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(completions(tmp.path()).len(), 1, "beta collected");
    let (ok, stderr) = init_child(tmp.path(), "loner", None);
    assert!(ok, "loner init failed: {}", stderr);

    let parent_file = state_path(tmp.path(), "parent");
    for name in ["parent.alpha", "parent.beta", "loner"] {
        let before = std::fs::read(&parent_file).unwrap();
        let (ok, stderr) = cleanup(tmp.path(), name);
        assert!(ok, "cleanup of {} failed: {}", name, stderr);
        assert!(!stderr.contains("couldn't record"), "{}: {}", name, stderr);
        assert!(!state_path(tmp.path(), name).exists(), "{} removed", name);
        assert_eq!(
            std::fs::read(&parent_file).unwrap(),
            before,
            "cleanup of {} left the parent's log as it was",
            name
        );
    }
    assert!(!sessions_base(tmp.path()).join(".uncollected").exists());
}

/// With the parent's state file read-only, cleanup still removes a finished,
/// uncollected child, exits 0 and warns naming the parent. The parent's gate
/// then reports the task missing with its result lost: outstanding, needing
/// attention, and not spawned again.
#[test]
fn a_child_cleaned_up_while_its_parent_cannot_be_written_is_reported_lost() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    finish_child(tmp.path(), "parent.alpha", "done");

    let parent_file = state_path(tmp.path(), "parent");
    let before = std::fs::read(&parent_file).unwrap();
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o444)).unwrap();
    let (ok, stderr) = cleanup(tmp.path(), "parent.alpha");
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(ok, "cleanup must still succeed: {}", stderr);
    assert!(
        stderr.contains("its parent parent couldn't record its result"),
        "warns naming the parent: {}",
        stderr
    );
    assert!(!state_path(tmp.path(), "parent.alpha").exists());
    assert_eq!(std::fs::read(&parent_file).unwrap(), before);

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert!(
        !state_path(tmp.path(), "parent.alpha").exists(),
        "a lost child is not spawned again"
    );
    assert!(completions(tmp.path()).is_empty());

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    let alpha = gate_entry(&output, "parent.alpha");
    assert_eq!(alpha["child_missing"], true, "{}", alpha);
    assert_eq!(alpha["result_lost"], true, "{}", alpha);
    assert!(is_outstanding(&output, "parent.alpha"), "{}", output);
    assert_eq!(output["needs_attention"], true, "{}", output);
    // A child missing for another reason is not reported lost.
    std::fs::remove_dir_all(sessions_base(tmp.path()).join("parent.gamma")).unwrap();
    let output = gate_output(&backend);
    let gamma = gate_entry(&output, "parent.gamma");
    assert_eq!(gamma["child_missing"], true, "{}", gamma);
    assert!(gamma.get("result_lost").is_none(), "{}", gamma);
}

/// A finished child made with `koto init --parent` is collected under its
/// own registration when it is cleaned up, and never shows as a batch task.
#[test]
fn cleanup_collects_an_init_made_child_under_its_registration() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    let (ok, stderr) = init_child(tmp.path(), "parent.extra", Some("parent"));
    assert!(ok, "child init failed: {}", stderr);
    finish_child(tmp.path(), "parent.extra", "done");
    let extra_id = header_session_id(tmp.path(), "parent.extra");

    let (ok, stderr) = cleanup(tmp.path(), "parent.extra");
    assert!(ok, "cleanup failed: {}", stderr);
    assert_eq!(
        completions(tmp.path()),
        vec![(".parent.extra".to_string(), Some(extra_id))],
        "collected under its registration's pseudo-task"
    );

    let (ok, json, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    let ledger = json["scheduler"]["materialized_children"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        ledger.iter().all(|e| e["task"] != "extra"
            && e["task"] != ".parent.extra"
            && e["name"] != "parent.extra"),
        "not a batch task: {}",
        json
    );
    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let output = gate_output(&backend);
    for name in ["parent.alpha", "parent.beta", "parent.gamma"] {
        assert_eq!(gate_entry(&output, name)["outcome"], "pending");
    }
}

// --- Step 5: rewind opens a new epoch and renames nothing ---------------

/// The parent with a state in front of the batch, so a rewind out of `plan`
/// has somewhere to go back to.
const REWINDABLE_PARENT_TEMPLATE: &str = r#"---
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

/// Init the rewindable parent, advance it into `plan` and submit the
/// three-task batch.
fn spawn_rewindable_batch(dir: &Path) {
    std::fs::write(dir.join("child.md"), CHILD_TEMPLATE).unwrap();
    let parent = dir.join("parent.md");
    std::fs::write(&parent, REWINDABLE_PARENT_TEMPLATE).unwrap();
    let (ok, _, stderr) = run_koto(
        dir,
        &["init", "parent", "--template", parent.to_str().unwrap()],
    );
    assert!(ok, "parent init failed: {}", stderr);
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "advance to plan failed: {}", stderr);
    let payload = tasks_json().to_string();
    let (ok, _, stderr) = run_koto(dir, &["next", "parent", "--with-data", &payload]);
    assert!(ok, "batch submission failed: {}", stderr);
}

/// Rewind the parent out of `plan` and advance it back in, without
/// submitting a batch. Returns the rewind's response.
fn rewind_to_plan(dir: &Path) -> serde_json::Value {
    let (ok, json, stderr) = run_koto(dir, &["rewind", "parent"]);
    assert!(ok, "rewind failed: {} {}", stderr, json);
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "advance to plan failed: {}", stderr);
    json
}

/// Append one event to `name`'s log by hand, with the next seq.
fn append_event(dir: &Path, name: &str, event_type: &str, payload: serde_json::Value) {
    use std::io::Write;
    let seq = log_lines(dir, name)
        .last()
        .and_then(|l| l["seq"].as_u64())
        .unwrap_or(0)
        + 1;
    let line = serde_json::json!({
        "seq": seq,
        "timestamp": "2026-01-01T00:00:00Z",
        "type": event_type,
        "payload": payload,
    });
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(state_path(dir, name))
        .unwrap();
    writeln!(f, "{}", line).unwrap();
}

/// A `child_completed` for an epoch-0 child, appended after the rewind (as
/// an older koto's child would write it on its terminal tick), doesn't count
/// toward epoch 1: the resubmitted batch spawns that task's new child, and
/// the gate reports it pending.
#[test]
fn an_earlier_epochs_completion_does_not_count_after_a_rewind() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_rewindable_batch(dir);
    let gamma_id = header_session_id(dir, "parent.gamma");
    let rewound = rewind_to_plan(dir);
    assert_eq!(rewound["epoch"], 1, "{}", rewound);

    finish_child(dir, "parent.gamma", "done");
    append_event(
        dir,
        "parent",
        "child_completed",
        serde_json::json!({
            "child_name": "parent.gamma",
            "task_name": "gamma",
            "outcome": "success",
            "final_state": "done",
            "session_id": gamma_id,
        }),
    );

    let json = submit_tasks(dir, &TASKS);
    let gamma = json["scheduler"]["materialized_children"]
        .as_array()
        .and_then(|a| a.iter().find(|c| c["task"] == "gamma"))
        .cloned()
        .unwrap_or_else(|| panic!("no gamma in the ledger: {}", json));
    assert_eq!(gamma["name"], "parent.gamma-2", "{}", gamma);
    assert!(state_path(dir, "parent.gamma-2").exists());

    let backend = CountingBackend::new(&sessions_base(dir));
    let output = gate_output(&backend);
    let mut names: Vec<String> = gate_children(&output).into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(
        names,
        vec!["parent.alpha-2", "parent.beta-2", "parent.gamma-2"],
        "{}",
        output
    );
    let entry = gate_entry(&output, "parent.gamma-2");
    assert_eq!(entry["outcome"], "pending", "{}", entry);
    assert_eq!(output["success"], 0, "{}", output);
}

/// A child cleaned up while its parent couldn't be written leaves an
/// uncollected record naming its epoch-0 id. After a rewind the task's new
/// child takes the freed name, and the record, which carries the old id,
/// doesn't mark the new child lost.
#[test]
fn an_earlier_epochs_uncollected_record_does_not_mark_the_new_child_lost() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_rewindable_batch(dir);
    finish_child(dir, "parent.alpha", "done");
    let old_id = header_session_id(dir, "parent.alpha");

    let parent_file = state_path(dir, "parent");
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o444)).unwrap();
    let (ok, stderr) = cleanup(dir, "parent.alpha");
    std::fs::set_permissions(&parent_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(ok, "cleanup failed: {}", stderr);
    assert!(sessions_base(dir).join(".uncollected").exists());

    rewind_to_plan(dir);
    submit_tasks(dir, &TASKS);
    let new_id = header_session_id(dir, "parent.alpha");
    assert_ne!(new_id, old_id, "the freed name holds the new epoch's child");

    let backend = CountingBackend::new(&sessions_base(dir));
    let output = gate_output(&backend);
    let alpha = gate_entry(&output, "parent.alpha");
    assert_eq!(alpha["outcome"], "pending", "{}", alpha);
    assert!(alpha.get("child_missing").is_none(), "{}", alpha);
    assert!(alpha.get("result_lost").is_none(), "{}", alpha);
}

/// A parent that ran its batch before the child list is registered at its
/// rewind: its children are registered in epoch 0 and the marker appended
/// before the `rewound`, so the header scan never reads them in epoch 1.
/// The resubmitted batch spawns `-2` children, the old ones stay in place,
/// and `--epoch 0` lists them.
#[test]
fn a_legacy_parent_is_registered_before_its_rewind() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_rewindable_batch(dir);
    strip_child_list(dir);
    assert!(events_of_type(dir, "parent", "child_registered").is_empty());
    let old_bytes: Vec<Vec<u8>> = TASKS
        .iter()
        .map(|t| std::fs::read(state_path(dir, &format!("parent.{}", t))).unwrap())
        .collect();

    let rewound = rewind_to_plan(dir);
    assert_eq!(rewound["epoch"], 1, "{}", rewound);
    let lines = log_lines(dir, "parent");
    let pos = |t: &str| lines.iter().position(|l| l["type"] == t);
    let rewind_at = pos("rewound").expect("a rewound event");
    assert!(pos("child_list_begun").expect("a marker") < rewind_at);
    let registrations = events_of_type(dir, "parent", "child_registered");
    assert_eq!(registrations.len(), 3);
    assert!(registrations.iter().all(|r| r["payload"]["epoch"] == 0));

    submit_tasks(dir, &TASKS);
    for (task, bytes) in TASKS.iter().zip(&old_bytes) {
        assert_eq!(
            &std::fs::read(state_path(dir, &format!("parent.{}", task))).unwrap(),
            bytes,
            "parent.{} is untouched",
            task
        );
        assert!(state_path(dir, &format!("parent.{}-2", task)).exists());
    }
    let (ok, json, stderr) = run_koto(dir, &["workflows", "--children", "parent", "--epoch", "0"]);
    assert!(ok, "{}", stderr);
    let mut names: Vec<String> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["parent.alpha", "parent.beta", "parent.gamma"]);
}

/// After a rewind and a resubmit, the tick that spawns the new epoch's
/// children reports none of them as orphans, nor the earlier epoch's
/// children still at `parent.<task>`.
#[test]
fn the_spawning_tick_after_a_rewind_reports_no_orphans() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_rewindable_batch(dir);
    let rewound = rewind_to_plan(dir);
    assert_eq!(rewound["epoch"], 1, "{}", rewound);

    let json = submit_tasks(dir, &TASKS);
    let spawned: Vec<String> = json["scheduler"]["spawned_this_tick"]
        .as_array()
        .unwrap_or_else(|| panic!("no spawned_this_tick: {}", json))
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert_eq!(spawned.len(), 3, "{}", json);
    assert!(spawned.iter().all(|n| n.ends_with("-2")), "{}", json);
    let orphans = json["scheduler"]["feedback"]["orphan_candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no orphan_candidates: {}", json));
    assert!(orphans.is_empty(), "{}", json);
    for task in TASKS {
        assert!(state_path(dir, &format!("parent.{}", task)).exists());
    }
}

/// A parent an older koto rewound left its earlier epoch's child at
/// `parent~1.<task>`. The move rewrites the child's header to name the
/// branch, but a copy whose header still names the parent (a move whose
/// header rewrite didn't land, or a session restored from before it) is
/// left out too: the backfill leaves `parent~<N>.<task>` sessions out (the
/// design's condition 2), so that leftover isn't registered in the current
/// epoch and the gate doesn't count it.
#[test]
fn the_backfill_leaves_an_older_rewinds_branch_out() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    strip_child_list(dir);

    // An older koto's rewind moved alpha to its epoch branch; its header is
    // put back to name the parent.
    let base = sessions_base(dir);
    let local = koto::session::local::LocalBackend::with_base_dir(base.clone());
    local.relocate("parent.alpha", "parent~1.alpha").unwrap();
    let moved = state_path(dir, "parent~1.alpha");
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(&moved)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines[0]["parent_workflow"] = serde_json::json!("parent");
    let text: String = lines
        .iter()
        .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
        .collect();
    std::fs::write(&moved, text).unwrap();
    let header = local.read_header("parent~1.alpha").unwrap();
    assert_eq!(header.parent_workflow.as_deref(), Some("parent"));

    let backend = CountingBackend::new(&base);
    let outcome = koto::cli::child_list::backfill_if_needed(&backend, "parent").unwrap();
    let koto::cli::child_list::Backfill::Registered(children) = outcome else {
        panic!("the legacy parent backfills");
    };
    let mut names: Vec<String> = children.into_iter().map(|c| c.name).collect();
    names.sort();
    assert_eq!(names, vec!["parent.beta", "parent.gamma"]);
    assert!(!registrations(dir)
        .values()
        .any(|(n, _)| n == "parent~1.alpha"));

    // The gate doesn't count the leftover: alpha's task has no child in
    // this epoch, which leaves it pending with no state.
    let output = gate_output(&backend);
    let gated = gate_children(&output);
    assert!(
        !gated.iter().any(|(n, _)| n.starts_with("parent~")),
        "{}",
        output
    );
    assert!(
        gated.contains(&("parent.alpha".to_string(), String::new())),
        "{}",
        output
    );
    assert_eq!(output["completed"], 0, "{}", output);
}

/// The children a `koto workflows --children parent` lists, by name.
fn listed_children(dir: &Path) -> Vec<String> {
    let (ok, json, stderr) = run_koto(dir, &["workflows", "--children", "parent"]);
    assert!(ok, "{}", stderr);
    let mut names: Vec<String> = json
        .as_array()
        .unwrap_or_else(|| panic!("children list: {}", json))
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

/// A parent that had children made with `koto init --parent` before the
/// child list, one of them named outside `parent.<task>`, keeps that child
/// when a new `--parent` child puts it on the list: the backfill registers
/// `side-job` under its unbatched pseudo-task. A `parent~1.task-a` session
/// an older koto's rewind left behind is still not registered.
#[test]
fn a_legacy_parents_init_made_child_keeps_its_parent() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_parent(dir);
    for name in ["side-job", "parent.task-a"] {
        let (ok, stderr) = init_child(dir, name, Some("parent"));
        assert!(ok, "{} init failed: {}", name, stderr);
    }
    strip_child_list(dir);
    assert!(registrations(dir).is_empty());

    // An older koto's rewind moved task-a to its epoch branch, with the
    // header still naming the parent. `koto init` refuses a `~`, so the
    // session is moved into place.
    let base = sessions_base(dir);
    let local = koto::session::local::LocalBackend::with_base_dir(base.clone());
    local.relocate("parent.task-a", "parent~1.task-a").unwrap();
    let moved = state_path(dir, "parent~1.task-a");
    let mut lines: Vec<serde_json::Value> = std::fs::read_to_string(&moved)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines[0]["parent_workflow"] = serde_json::json!("parent");
    let text: String = lines
        .iter()
        .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
        .collect();
    std::fs::write(&moved, text).unwrap();
    assert_eq!(
        local
            .read_header("parent~1.task-a")
            .unwrap()
            .parent_workflow
            .as_deref(),
        Some("parent")
    );

    let (ok, stderr) = init_child(dir, "parent.extra", Some("parent"));
    assert!(ok, "parent.extra init failed: {}", stderr);

    let regs = registrations(dir);
    assert_eq!(
        regs.get(".side-job"),
        Some(&("side-job".to_string(), header_session_id(dir, "side-job"))),
        "{:?}",
        regs
    );
    assert_eq!(
        regs.get(".parent.extra"),
        Some(&(
            "parent.extra".to_string(),
            header_session_id(dir, "parent.extra")
        )),
        "{:?}",
        regs
    );
    assert!(
        !regs.values().any(|(n, _)| n == "parent~1.task-a"),
        "{:?}",
        regs
    );
    assert_eq!(regs.len(), 2, "{:?}", regs);
    assert_eq!(listed_children(dir), vec!["parent.extra", "side-job"]);
}

/// A session made with `koto init parent.beta --parent parent` before the
/// batch is a registered child of the parent, not task `beta`'s child: the
/// batch gives `beta` `parent.beta-2`, the gate counts `parent.beta-2` for
/// the task, and `parent.beta` is left byte for byte as it was.
#[test]
fn a_child_made_with_init_parent_at_a_task_name_stays_out_of_the_batch() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_parent(dir);
    let (ok, stderr) = init_child(dir, "parent.beta", Some("parent"));
    assert!(ok, "parent.beta init failed: {}", stderr);
    let made = state_path(dir, "parent.beta");
    let before = std::fs::read(&made).unwrap();

    submit_tasks(dir, &TASKS);
    let regs = registrations(dir);
    assert_eq!(
        regs[".parent.beta"],
        (
            "parent.beta".to_string(),
            header_session_id(dir, "parent.beta")
        )
    );
    let (beta_name, beta_id) = regs["beta"].clone();
    assert_eq!(beta_name, "parent.beta-2");
    assert_eq!(beta_id, header_session_id(dir, "parent.beta-2"));

    for name in ["parent.alpha", "parent.beta-2", "parent.gamma"] {
        finish_child(dir, name, "done");
    }
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);

    let backend = CountingBackend::new(&sessions_base(dir));
    let output = gate_output(&backend);
    let beta = gate_entry(&output, "parent.beta-2");
    assert_eq!(beta["outcome"], "success", "{}", beta);
    // `parent.beta` is still running, and it holds up nothing: the batch
    // is complete with its three tasks' children.
    let mut names: Vec<String> = gate_children(&output).into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, vec!["parent.alpha", "parent.beta-2", "parent.gamma"]);
    assert_eq!(output["outstanding"], serde_json::json!([]), "{}", output);
    assert_eq!(output["all_complete"], true, "{}", output);
    assert_eq!(std::fs::read(&made).unwrap(), before);
    assert_eq!(backend.list_count(), 0);
}

/// The child reads one advance of the parent makes, in the order
/// `handle_next` makes them: the collection, the gate fed the collection's
/// reads, a fresh read of the parent, and the scheduler fed them too.
fn counted_advance(
    backend: &CountingBackend,
    template: &CompiledTemplate,
    dir: &Path,
) -> (
    koto::cli::child_list::Collection,
    serde_json::Value,
    Vec<String>,
) {
    let (_, events) = backend.read_events("parent").unwrap();
    backend.reset();
    let collection = under_root(backend, || {
        koto::cli::child_list::collect(backend, "parent", &events, || Some(()))
    });
    let reads = collection.reads.clone();
    let (_, events) = backend.read_events("parent").unwrap();
    let output = under_root(backend, || {
        koto::cli::batch::build_children_complete_output_with(
            backend,
            "parent",
            &events,
            template,
            "plan",
            None,
            Some(reads.clone()),
        )
    })
    .1;
    let (_, post_events) = backend.read_events("parent").unwrap();
    {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("KOTO_HOME", dir.join("koto-home"));
        let outcome = koto::cli::batch::run_batch_scheduler_with(
            backend,
            template,
            "plan",
            "parent",
            &post_events,
            Some(reads),
        );
        std::env::remove_var("KOTO_HOME");
        outcome.expect("scheduler run");
    }
    let child_reads = backend
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::ReadEvents(id) if id != "parent" => Some(id),
            _ => None,
        })
        .collect();
    (collection, output, child_reads)
}

/// One advance of a 200-child batch with 150 children collected lists
/// nothing and reads each of the 50 open children exactly once
/// (DESIGN-parent-child-list.md, Test Plan item 6). Once the 50 finish, the
/// next advance records 50 `child_completed` events with each child's
/// registered id, and the advance after that reads no child.
#[test]
fn an_advance_of_a_large_batch_reads_only_its_open_children() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    init_parent(dir);
    let backend = CountingBackend::new(&sessions_base(dir));
    let tasks: Vec<String> = (0..200).map(|i| format!("t{:03}", i)).collect();
    let mut fields = HashMap::new();
    fields.insert(
        "tasks".to_string(),
        serde_json::json!(tasks
            .iter()
            .map(|t| serde_json::json!({"name": t, "waits_on": [], "vars": {}}))
            .collect::<Vec<_>>()),
    );
    backend
        .append_event(
            "parent",
            &EventPayload::EvidenceSubmitted {
                state: "plan".to_string(),
                fields,
                submitter_cwd: Some(dir.to_path_buf()),
                source: None,
                exported_fields: None,
            },
            "2026-01-01T00:00:01Z",
        )
        .unwrap();
    let (_, events) = backend.read_events("parent").unwrap();
    let template = parent_template(&events);
    {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("KOTO_HOME", dir.join("koto-home"));
        let outcome =
            koto::cli::batch::run_batch_scheduler(&backend, &template, "plan", "parent", &events);
        std::env::remove_var("KOTO_HOME");
        outcome.expect("spawning scheduler run");
    }
    let (_, events) = backend.read_events("parent").unwrap();
    let ids = koto::cli::child_list::registered_ids(&events);
    assert_eq!(ids.len(), 200);

    // The first 150 are collected: t000 finishes and is collected as an
    // advance would, and its record stands in for the other 149.
    finish_child(dir, "parent.t000", "done");
    let first = under_root(&backend, || {
        koto::cli::child_list::collect(&backend, "parent", &events, || Some(()))
    });
    assert!(first.appended);
    let model = first
        .completions
        .iter()
        .find(
            |c| matches!(c, EventPayload::ChildCompleted { task_name, .. } if task_name == "t000"),
        )
        .expect("t000 collected")
        .clone();
    for task in &tasks[1..150] {
        let EventPayload::ChildCompleted {
            outcome,
            final_state,
            result,
            failure_reason,
            ..
        } = model.clone()
        else {
            unreachable!()
        };
        backend
            .append_event(
                "parent",
                &EventPayload::ChildCompleted {
                    child_name: format!("parent.{}", task),
                    task_name: task.clone(),
                    outcome,
                    final_state,
                    result,
                    failure_reason,
                    session_id: Some(ids[task].clone()),
                },
                "2026-01-01T00:00:02Z",
            )
            .unwrap();
    }
    let (_, events) = backend.read_events("parent").unwrap();
    assert_eq!(koto::cli::child_list::collected_tasks(&events).len(), 150);

    let open: Vec<String> = tasks[150..]
        .iter()
        .map(|t| format!("parent.{}", t))
        .collect();
    let assert_reads_each_open_child_once = |reads: &[String]| {
        let mut sorted = reads.to_vec();
        sorted.sort();
        assert_eq!(sorted, open, "each open child is read once, and no other");
    };

    // Advance 1: the 50 are running.
    let (collection, output, reads) = counted_advance(&backend, &template, dir);
    assert_eq!(backend.list_count(), 0, "{:?}", backend.calls());
    assert!(collection.completions.is_empty());
    assert_reads_each_open_child_once(&reads);
    assert_eq!(output["total"], 200, "{}", output["total"]);
    assert_eq!(output["completed"], 150);

    // Advance 2: the 50 have finished and are collected, once each.
    for name in &open {
        finish_child(dir, name, "done");
    }
    let (collection, output, reads) = counted_advance(&backend, &template, dir);
    assert_eq!(backend.list_count(), 0, "{:?}", backend.calls());
    assert_reads_each_open_child_once(&reads);
    assert!(collection.appended);
    assert_eq!(collection.completions.len(), 50);
    let (_, events) = backend.read_events("parent").unwrap();
    let recorded: Vec<(String, Option<String>)> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ChildCompleted {
                task_name,
                session_id,
                ..
            } => Some((task_name.clone(), session_id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(recorded.len(), 200);
    for task in &tasks[150..] {
        assert!(
            recorded.contains(&(task.clone(), Some(ids[task].clone()))),
            "{} is recorded with its registered id",
            task
        );
    }
    assert_eq!(output["all_complete"], true, "{}", output["all_complete"]);

    // Advance 3: every child is collected, and none is read.
    let (collection, output, reads) = counted_advance(&backend, &template, dir);
    assert!(reads.is_empty(), "no child is read: {:?}", reads);
    assert_eq!(backend.list_count(), 0);
    assert!(collection.completions.is_empty());
    assert_eq!(output["total"], 200);
    assert_eq!(output["all_complete"], true);
}

// ---------------------------------------------------------------------------
// A parent whose log isn't on the child list yet reads only its own children:
// not those of an earlier session that held its name, and still those of a
// session whose run it carries on.
// ---------------------------------------------------------------------------

/// Spawn the batch, finish every child and have the parent collect them.
fn finish_and_collect_batch(dir: &Path) {
    spawn_batch(dir);
    for t in TASKS {
        finish_child(dir, &format!("parent.{}", t), "done");
    }
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
}

/// The three children's state files, byte for byte.
fn child_logs(dir: &Path) -> Vec<Vec<u8>> {
    TASKS
        .iter()
        .map(|t| std::fs::read(state_path(dir, &format!("parent.{}", t))).unwrap())
        .collect()
}

/// The parent, new under a name whose earlier holder's finished children are
/// still in the store, sees none of them, spawns its own under the next free
/// names, and waits for those.
fn assert_runs_its_own_children(dir: &Path) {
    let earlier = child_logs(dir);
    let backend = CountingBackend::new(&sessions_base(dir));
    let before = gate_output(&backend);
    assert_eq!(before["total"], 0, "{}", before);

    // The earlier run's tasks didn't wait on each other. Taking its children
    // for this parent's would refuse this submission as a changed task.
    let payload = serde_json::json!({"tasks": [
        {"name": "alpha", "waits_on": [], "vars": {}},
        {"name": "beta", "waits_on": [], "vars": {}},
        {"name": "gamma", "waits_on": ["alpha"], "vars": {}},
    ]});
    let (ok, json, stderr) = run_koto(
        dir,
        &["next", "parent", "--with-data", &payload.to_string()],
    );
    assert!(ok, "batch submission failed: {} {}", json, stderr);

    let regs = registrations(dir);
    for task in ["alpha", "beta"] {
        let name = format!("parent.{}-2", task);
        assert_eq!(regs[task], (name.clone(), header_session_id(dir, &name)));
    }
    assert!(!regs.contains_key("gamma"), "gamma waits on alpha");
    assert!(events_of_type(dir, "parent", "child_completed").is_empty());
    let output = gate_output(&backend);
    assert_eq!(output["all_complete"], false, "{}", output);
    assert_eq!(output["completed"], 0, "{}", output);

    finish_child(dir, "parent.alpha-2", "done");
    finish_child(dir, "parent.beta-2", "done");
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    assert_eq!(registrations(dir)["gamma"].0, "parent.gamma-2");
    finish_child(dir, "parent.gamma-2", "done");
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    let output = gate_output(&backend);
    assert_eq!(output["all_complete"], true, "{}", output);
    assert_eq!(output["total"], 3, "{}", output);
    assert_eq!(
        child_logs(dir),
        earlier,
        "the earlier children are untouched"
    );
}

/// A parent removed and started again under its name runs its own batch.
#[test]
fn a_parent_started_again_under_its_name_runs_its_own_children() {
    let tmp = TempDir::new().unwrap();
    finish_and_collect_batch(tmp.path());
    let (ok, stderr) = cleanup(tmp.path(), "parent");
    assert!(ok, "removing the parent failed: {}", stderr);
    init_parent(tmp.path());
    assert_runs_its_own_children(tmp.path());
}

/// `koto session replace --restart` starts the work again, so its successor
/// doesn't take the replaced session's children.
#[test]
fn a_restarted_parent_runs_its_own_children() {
    let tmp = TempDir::new().unwrap();
    finish_and_collect_batch(tmp.path());
    let (ok, out, stderr) = run_koto(tmp.path(), &["session", "replace", "parent", "--restart"]);
    assert!(ok, "the replace failed: {} {}", out, stderr);
    assert_runs_its_own_children(tmp.path());
}

/// The same when the replaced parent was itself a plain replace's successor:
/// the header names both earlier sessions, and neither one's children are
/// the restarted parent's.
#[test]
fn a_restart_after_a_plain_replace_runs_its_own_children() {
    let tmp = TempDir::new().unwrap();
    finish_and_collect_batch(tmp.path());
    strip_child_list(tmp.path());
    for args in [
        vec!["session", "replace", "parent"],
        vec!["session", "replace", "parent", "--restart"],
    ] {
        let (ok, out, stderr) = run_koto(tmp.path(), &args);
        assert!(ok, "{:?} failed: {} {}", args, out, stderr);
    }
    assert_runs_its_own_children(tmp.path());
}

/// A parent that ran its batch before the child list, replaced before any
/// tick of this koto registered its children, keeps them: the gate reads
/// them, and the first advance registers them under their own ids.
#[test]
fn a_replaced_legacy_parent_keeps_its_children() {
    let tmp = TempDir::new().unwrap();
    spawn_batch(tmp.path());
    for t in TASKS {
        finish_child(tmp.path(), &format!("parent.{}", t), "done");
    }
    strip_child_list(tmp.path());
    let old_id = header_session_id(tmp.path(), "parent");
    // Twice, so the children name a session two replaces back.
    for _ in 0..2 {
        let (ok, out, stderr) = run_koto(tmp.path(), &["session", "replace", "parent"]);
        assert!(ok, "the replace failed: {} {}", out, stderr);
    }
    assert_ne!(header_session_id(tmp.path(), "parent"), old_id);
    assert!(registrations(tmp.path()).is_empty());

    let backend = CountingBackend::new(&sessions_base(tmp.path()));
    let before = gate_output(&backend);
    assert_eq!(before["total"], 3, "{}", before);
    assert_eq!(before["success"], 3, "{}", before);

    let (ok, _, stderr) = run_koto(tmp.path(), &["next", "parent"]);
    assert!(ok, "the parent's advance failed: {}", stderr);
    let regs = registrations(tmp.path());
    assert_eq!(regs.len(), 3, "{:?}", regs);
    for t in TASKS {
        let name = format!("parent.{}", t);
        assert_eq!(
            regs[t],
            (name.clone(), header_session_id(tmp.path(), &name))
        );
    }
    let after = gate_output(&backend);
    assert_eq!(after["success"], 3, "{}", after);
    assert_eq!(after["all_complete"], true, "{}", after);
}

/// A child left with a header and no events is cleared so its task can spawn
/// again, but only when it is this parent's. One an earlier holder of the
/// parent's name left is kept, and the task takes the next free name.
#[test]
fn a_half_made_child_of_an_earlier_parent_is_not_removed() {
    let tmp = TempDir::new().unwrap();
    finish_and_collect_batch(tmp.path());
    let (ok, stderr) = cleanup(tmp.path(), "parent");
    assert!(ok, "removing the parent failed: {}", stderr);
    let alpha = state_path(tmp.path(), "parent.alpha");
    let header = std::fs::read_to_string(&alpha)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string()
        + "\n";
    std::fs::write(&alpha, &header).unwrap();

    init_parent(tmp.path());
    submit_tasks(tmp.path(), &["alpha"]);
    assert_eq!(registrations(tmp.path())["alpha"].0, "parent.alpha-2");
    assert_eq!(std::fs::read_to_string(&alpha).unwrap(), header);
}

// --- A parent moved aside by a same-name replace ------------------------

/// Finish the parent's batch, with `alpha` ending as `marker`, and take the
/// parent to its terminal.
fn finish_batch(dir: &Path, alpha: &str) {
    finish_child(dir, "parent.alpha", alpha);
    finish_child(dir, "parent.beta", "done");
    finish_child(dir, "parent.gamma", "done");
    finalize(dir);
}

/// Take the parent from `plan` to its terminal.
fn finalize(dir: &Path) {
    let mut payload = tasks_json();
    payload["finalize"] = "yes".into();
    let (ok, json, stderr) = run_koto(
        dir,
        &[
            "next",
            "parent",
            "--no-cleanup",
            "--with-data",
            &payload.to_string(),
        ],
    );
    assert!(ok, "finalize failed: {} {}", stderr, json);
    assert_eq!(json["state"], "summarize", "{}", json);
}

/// Pin the finished parent, so a same-name `init` moves it and its children
/// aside, and start the new parent. Returns the name the old one took.
fn replace_parent(dir: &Path) -> String {
    let (ok, json, stderr) = run_koto(dir, &["session", "pin", "parent", "--reason", "keep"]);
    assert!(ok, "pin failed: {} {}", stderr, json);
    let parent = dir.join("parent.md");
    let (ok, json, stderr) = run_koto(
        dir,
        &[
            "init",
            "parent",
            "--template",
            parent.to_str().unwrap(),
            "--attach-live",
            "--replace-terminal",
        ],
    );
    assert!(ok, "replace failed: {} {}", stderr, json);
    let moved = json["moved_to"]
        .as_str()
        .unwrap_or_else(|| panic!("the old parent moved aside: {}", json))
        .to_string();
    assert_ne!(
        header_session_id(dir, &moved),
        header_session_id(dir, "parent")
    );
    moved
}

/// The children `koto workflows --children <parent> <extra>` lists, each as
/// its name and header id, by name.
fn listed_with_ids(dir: &Path, parent: &str, extra: &[&str]) -> Vec<(String, String)> {
    let mut args = vec!["workflows", "--children", parent];
    args.extend(extra);
    let (ok, json, stderr) = run_koto(dir, &args);
    assert!(ok, "{} {}", stderr, json);
    let mut rows: Vec<(String, String)> = json
        .as_array()
        .unwrap_or_else(|| panic!("children list: {}", json))
        .iter()
        .map(|c| {
            let name = c["name"].as_str().unwrap().to_string();
            let id = header_session_id(dir, &name);
            (name, id)
        })
        .collect();
    rows.sort();
    rows
}

/// The three children as they are held under `parent`, each as its name and
/// header id.
fn held_under(dir: &Path, parent: &str) -> Vec<(String, String)> {
    TASKS
        .iter()
        .map(|t| {
            let name = format!("{}.{}", parent, t);
            let id = header_session_id(dir, &name);
            (name, id)
        })
        .collect()
}

/// A finished batch a replace moved aside lists its children under their
/// present names, with and without `--epoch`. Its log still registers them
/// under the names they had, and is left as it was.
#[test]
fn a_moved_aside_parent_lists_its_children() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    finish_batch(dir, "done");
    let before: Vec<String> = held_under(dir, "parent")
        .into_iter()
        .map(|(_, id)| id)
        .collect();

    let moved = replace_parent(dir);
    let log = std::fs::read(state_path(dir, &moved)).unwrap();
    let held = held_under(dir, &moved);
    let after: Vec<String> = held.iter().map(|(_, id)| id.clone()).collect();
    assert_eq!(after, before, "the same sessions, renamed");

    assert_eq!(listed_with_ids(dir, &moved, &[]), held);
    assert_eq!(listed_with_ids(dir, &moved, &["--epoch", "0"]), held);
    assert!(listed_with_ids(dir, &moved, &["--epoch", "1"]).is_empty());
    assert_eq!(std::fs::read(state_path(dir, &moved)).unwrap(), log);
    assert!(listed_with_ids(dir, "parent", &[]).is_empty());
}

/// Once the new batch has started tasks of the same names, its children
/// hold the names the moved parent registered. Each parent lists its own.
#[test]
fn a_moved_aside_parent_never_lists_the_new_batchs_children() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    finish_batch(dir, "done");
    let moved = replace_parent(dir);
    submit_tasks(dir, &TASKS);

    let old = held_under(dir, &moved);
    let new = held_under(dir, "parent");
    for ((_, old_id), (_, new_id)) in old.iter().zip(&new) {
        assert_ne!(old_id, new_id);
    }
    for extra in [&[][..], &["--epoch", "0"][..]] {
        assert_eq!(listed_with_ids(dir, &moved, extra), old);
        assert_eq!(listed_with_ids(dir, "parent", extra), new);
    }
}

/// Two batches of the same name moved aside in turn each list only their
/// own children.
#[test]
fn two_moved_aside_batches_each_list_their_own_children() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    finish_batch(dir, "done");
    let first = replace_parent(dir);
    submit_tasks(dir, &TASKS);
    finish_batch(dir, "done");
    let second = replace_parent(dir);
    assert_ne!(first, second);
    submit_tasks(dir, &TASKS);

    for parent in [first.as_str(), second.as_str(), "parent"] {
        let held = held_under(dir, parent);
        assert_eq!(listed_with_ids(dir, parent, &[]), held);
        assert_eq!(listed_with_ids(dir, parent, &["--epoch", "0"]), held);
    }
}

/// A child that finished after its parent did is uncollected when the two
/// move aside. Removing it under its new name still records its result in
/// the moved parent's log, and nothing in the new parent's.
#[test]
fn cleanup_collects_a_moved_aside_child_before_removing_it() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_batch(dir);
    finalize(dir);
    for task in TASKS {
        finish_child(dir, &format!("parent.{}", task), "done");
    }
    let moved = replace_parent(dir);
    submit_tasks(dir, &TASKS);
    let child = format!("{}.alpha", moved);
    let id = header_session_id(dir, &child);
    assert!(events_of_type(dir, &moved, "child_completed").is_empty());

    let (ok, stderr) = cleanup(dir, &child);
    assert!(ok, "{}", stderr);
    assert!(!state_path(dir, &child).exists());
    let recorded = events_of_type(dir, &moved, "child_completed");
    assert_eq!(recorded.len(), 1, "{:?}", recorded);
    assert_eq!(recorded[0]["payload"]["task_name"], "alpha");
    assert_eq!(recorded[0]["payload"]["session_id"], id.as_str());
    assert!(events_of_type(dir, "parent", "child_completed").is_empty());
    assert!(state_path(dir, "parent.alpha").exists());
}

/// A retry on a moved-aside parent restarts that parent's own failed child,
/// not the new run's session holding the name the child was registered
/// under. With its own child gone, the retry is refused.
#[test]
fn a_retry_on_a_moved_aside_parent_leaves_the_new_run_alone() {
    let retry = |dir: &Path, parent: &str| {
        run_koto(
            dir,
            &[
                "next",
                parent,
                "--no-cleanup",
                "--with-data",
                r#"{"retry_failed":{"children":["alpha"]}}"#,
            ],
        )
    };
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    spawn_rewindable_batch(dir);
    finish_batch(dir, "fail");
    let moved = replace_parent(dir);
    let (ok, _, stderr) = run_koto(dir, &["next", "parent"]);
    assert!(ok, "{}", stderr);
    submit_tasks(dir, &TASKS);
    finish_child(dir, "parent.alpha", "fail");
    let new_log = std::fs::read(state_path(dir, "parent.alpha")).unwrap();

    let (ok, _, stderr) = run_koto(dir, &["rewind", &moved]);
    assert!(ok, "{}", stderr);
    let child = format!("{}.alpha", moved);
    let (ok, json, stderr) = retry(dir, &moved);
    assert!(ok, "{} {}", stderr, json);
    assert_eq!(
        events_of_type(dir, &child, "rewound").len(),
        1,
        "the moved parent's own child is restarted: {}",
        json
    );
    assert_eq!(
        std::fs::read(state_path(dir, "parent.alpha")).unwrap(),
        new_log,
        "the new run's child is untouched"
    );

    finish_child(dir, &child, "fail");
    let (ok, stderr) = cleanup(dir, &child);
    assert!(ok, "{}", stderr);
    let (_, json, stderr) = retry(dir, &moved);
    assert!(
        json.to_string().contains("unknown_children"),
        "{} {}",
        json,
        stderr
    );
    assert_eq!(
        std::fs::read(state_path(dir, "parent.alpha")).unwrap(),
        new_log
    );
}
