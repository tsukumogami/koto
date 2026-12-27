//! A batch child cancelled with `koto cancel` counts as failed (Issue #1380):
//! the parent doesn't wait for it, the tasks behind it follow the parent's
//! failure policy, and the batch ends.
//!
//! What a cancelled child keeps of its questions and answers is in
//! `decisions_retention_test.rs`.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use assert_fs::TempDir;
use serde_json::{json, Value};
use std::path::Path;

const PARENT: &str = r#"---
name: batch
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
    materialize_children:
      from_field: tasks
      default_template: child.md
      failure_policy: POLICY
    transitions:
      - target: analyze
        when:
          gates.done.all_complete: true
          gates.done.needs_attention: true
      - target: summarize
        when:
          gates.done.all_complete: true
          gates.done.needs_attention: false
  analyze:
    accepts:
      decision:
        type: enum
        values: [give_up]
        required: false
    transitions:
      - target: plan
        when:
          evidence.retry_failed: present
      - target: summarize
  summarize:
    terminal: true
---

## plan

Plan.

## analyze

Some tasks need a look.

## summarize

Summarize.
"#;

const CHILD: &str = r#"---
name: child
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
  skipped:
    terminal: true
    skipped_marker: true
---

## work

Work.

## done

Done.

## failed

Failed.

## skipped

Skipped.
"#;

/// A batch parent `p` in a home of its own.
struct Batch {
    dir: TempDir,
}

impl Batch {
    /// Start `p` with `tasks`, each a name and what it waits on, under
    /// `policy`.
    fn new(policy: &str, tasks: &[(&str, &[&str])]) -> Batch {
        let batch = Batch {
            dir: TempDir::new().unwrap(),
        };
        let parent = PARENT.replace("POLICY", policy);
        std::fs::write(batch.path().join("batch.md"), parent).unwrap();
        std::fs::write(batch.path().join("child.md"), CHILD).unwrap();
        batch.ok(&["init", "p", "--template", "batch.md"]);
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|(name, waits_on)| json!({"name": name, "waits_on": waits_on, "vars": {}}))
            .collect();
        let data = json!({ "tasks": tasks }).to_string();
        batch.ok(&["next", "p", "--no-cleanup", "--with-data", &data]);
        batch
    }

    /// The batch of the report: A has finished, B runs, C waits on B. D runs
    /// beside them, so the batch is still open when B is cancelled: the tick
    /// that ends a batch doesn't list its children.
    fn with_b_and_d_running(policy: &str) -> Batch {
        let batch = Batch::new(
            policy,
            &[("A", &[]), ("B", &["A"]), ("C", &["B"]), ("D", &[])],
        );
        batch.drive("A", "done");
        let v = batch.tick();
        assert_eq!(entry(&v, "B")["outcome"], "running", "{v:#}");
        batch
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Run koto and return its exit code and the last line it printed.
    fn run(&self, args: &[&str]) -> (i32, Value) {
        let base = self.path().join("sessions");
        std::fs::create_dir_all(&base).unwrap();
        let out = koto_command::koto()
            .current_dir(self.path())
            .env("KOTO_SESSIONS_BASE", base)
            .env("HOME", self.path())
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let last = stdout.lines().last().unwrap_or("");
        let json = serde_json::from_str(last).unwrap_or(Value::Null);
        (out.status.code().unwrap(), json)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (code, json) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {json:#}");
        json
    }

    fn tick(&self) -> Value {
        self.ok(&["next", "p", "--no-cleanup"])
    }

    /// End task `task`'s child with `marker`, keeping its session.
    fn drive(&self, task: &str, marker: &str) {
        let data = json!({ "marker": marker }).to_string();
        let child = format!("p.{task}");
        self.ok(&["next", &child, "--no-cleanup", "--with-data", &data]);
    }

    fn cancel(&self, task: &str) {
        self.ok(&["cancel", &format!("p.{task}")]);
    }
}

/// `task`'s entry in a parent tick's `materialized_children`.
fn entry<'v>(tick: &'v Value, task: &str) -> &'v Value {
    tick["scheduler"]["materialized_children"]
        .as_array()
        .unwrap_or_else(|| panic!("no children listed: {tick:#}"))
        .iter()
        .find(|c| c["task"] == task)
        .unwrap_or_else(|| panic!("{task} isn't listed: {tick:#}"))
}

#[test]
fn a_cancelled_child_isnt_listed_as_running() {
    let batch = Batch::with_b_and_d_running("skip_dependents");
    batch.cancel("B");
    let (code, v) = batch.run(&["next", "p.B"]);
    assert_eq!(code, 2, "{v:#}");

    let v = batch.tick();
    let b = entry(&v, "B");
    assert_ne!(
        b["outcome"],
        "running",
        "after `koto cancel p.B`, B is listed as `running` and C as `{}`: {v:#}",
        entry(&v, "C")["outcome"].as_str().unwrap()
    );
    assert_eq!(b["ready_to_drive"], false, "{b:#}");
}
