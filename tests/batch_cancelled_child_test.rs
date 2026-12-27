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
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// `task`'s entry in the gate's output on a tick that stayed in the batch.
fn gate_entry(tick: &Value, task: &str) -> Value {
    let name = format!("p.{task}");
    tick["blocking_conditions"][0]["output"]["children"]
        .as_array()
        .unwrap_or_else(|| panic!("no gate output: {tick:#}"))
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("{task} isn't in the gate's output: {tick:#}"))
        .clone()
}

/// The tasks a tick offers `retry_failed` for.
fn offered(tick: &Value) -> Vec<&str> {
    tick["reserved_actions"]
        .as_array()
        .map(|actions| {
            actions
                .iter()
                .filter(|a| a["action"] == "retry_failed")
                .flat_map(|a| a["applies_to"].as_array().unwrap())
                .map(|t| t.as_str().unwrap())
                .collect()
        })
        .unwrap_or_default()
}

impl Batch {
    /// `task`'s entry in the batch section of `koto status p`.
    fn status_of(&self, task: &str) -> Value {
        let v = self.ok(&["status", "p"]);
        v["batch"]["tasks"]
            .as_array()
            .unwrap_or_else(|| panic!("no batch in the status: {v:#}"))
            .iter()
            .find(|t| t["task_name"] == task)
            .unwrap_or_else(|| panic!("{task} isn't in the status: {v:#}"))
            .clone()
    }

    fn log_of(&self, session: &str) -> PathBuf {
        self.path()
            .join("sessions")
            .join(session)
            .join(format!("koto-{session}.state.jsonl"))
    }

    /// Append a `workflow_cancelled` to `task`'s log by hand, for one that
    /// `koto cancel` doesn't write.
    fn append_cancel(&self, task: &str, payload: Value) {
        use std::io::Write;
        let path = self.log_of(&format!("p.{task}"));
        let log = std::fs::read_to_string(&path).unwrap();
        let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        let line = json!({
            "seq": last["seq"].as_u64().unwrap() + 1,
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "workflow_cancelled",
            "payload": payload,
        });
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// Every session's log, by session name.
    fn logs(&self) -> BTreeMap<String, String> {
        std::fs::read_dir(self.path().join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| self.log_of(name).is_file())
            .map(|name| {
                let log = std::fs::read_to_string(self.log_of(&name)).unwrap();
                (name, log)
            })
            .collect()
    }
}

/// The gate says the child failed and why. The state it stopped in is no
/// failure state, so there is no `failure_mode`, and the child records no
/// result of its own, so the entry carries one.
#[test]
fn the_gate_gives_a_cancelled_child_its_reason_and_a_result() {
    let batch = Batch::with_b_and_d_running("skip_dependents");
    batch.cancel("B");
    let v = batch.tick();
    assert_eq!(
        gate_entry(&v, "B"),
        json!({
            "name": "p.B",
            "state": "work",
            "complete": true,
            "outcome": "failure",
            "reason": "cancelled",
            "reason_source": "cancelled",
            "result": {
                "status": "failure",
                "summary": "cancelled in state 'work'",
            },
        }),
        "{v:#}"
    );
    let output = &v["blocking_conditions"][0]["output"];
    assert_eq!(output["outstanding"], json!(["p.D"]), "{v:#}");
    assert_eq!(output["failed"], 1, "{v:#}");
    assert_eq!(gate_entry(&v, "C")["outcome"], "skipped", "{v:#}");
}

/// The batch ends on the parent's next tick, with nobody stepping in, and the
/// parent runs on to its own end.
#[test]
fn a_batch_ends_after_its_last_running_child_is_cancelled() {
    let batch = Batch::new(
        "skip_dependents",
        &[("A", &[]), ("B", &["A"]), ("C", &["B"])],
    );
    batch.drive("A", "done");
    batch.tick();
    batch.cancel("B");

    let v = batch.tick();
    assert_eq!(v["state"], "analyze", "{v:#}");
    assert_eq!(v["batch"]["phase"], "final", "{v:#}");
    let b = batch.status_of("B");
    assert_eq!(b["outcome"], "failure", "{b:#}");
    assert_eq!(b["reason"], "cancelled", "{b:#}");
    assert_eq!(b["reason_source"], "cancelled", "{b:#}");
    let c = batch.status_of("C");
    assert_eq!(c["outcome"], "skipped", "{c:#}");
    assert_eq!(c["skip_reason"], "p.B", "{c:#}");

    let give_up = json!({"decision": "give_up"}).to_string();
    let v = batch.ok(&["next", "p", "--no-cleanup", "--with-data", &give_up]);
    assert_eq!(v["action"], "done", "{v:#}");
    assert_eq!(v["state"], "summarize", "{v:#}");
}

/// Under both policies a cancelled child does to the batch what a child that
/// ended in a failure state does. Only what the two entries say of the child
/// itself differs. Under `continue` the task behind it stays blocked either
/// way.
#[test]
fn a_cancelled_child_counts_like_one_that_failed() {
    for (policy, c_outcome) in [("skip_dependents", "skipped"), ("continue", "blocked")] {
        let gate_of = |end: &dyn Fn(&Batch)| {
            let batch = Batch::with_b_and_d_running(policy);
            end(&batch);
            let v = batch.tick();
            assert_eq!(v["state"], "plan", "{policy}: {v:#}");
            assert_eq!(entry(&v, "C")["outcome"], c_outcome, "{policy}: {v:#}");
            let feedback = v["scheduler"]["feedback"].clone();
            let mut output = v["blocking_conditions"][0]["output"].clone();
            for c in output["children"].as_array_mut().unwrap() {
                if c["name"] == "p.B" {
                    let c = c.as_object_mut().unwrap();
                    for own in ["state", "failure_mode", "reason", "reason_source", "result"] {
                        c.remove(own);
                    }
                }
            }
            (output, feedback)
        };
        let cancelled = gate_of(&|b| b.cancel("B"));
        let failed = gate_of(&|b| b.drive("B", "fail"));
        assert_eq!(cancelled, failed, "{policy}");
    }
}

/// A retry that names a cancelled child is refused whole: the failed child
/// named beside it isn't touched, and nothing is written.
#[test]
fn a_retry_naming_a_cancelled_child_is_refused_and_writes_nothing() {
    let batch = Batch::new("skip_dependents", &[("A", &[]), ("B", &[])]);
    batch.drive("A", "fail");
    batch.cancel("B");
    let v = batch.tick();
    assert_eq!(v["state"], "analyze", "{v:#}");

    let before = batch.logs();
    let retry = json!({"retry_failed": {"children": ["A", "B"]}}).to_string();
    let (code, v) = batch.run(&["next", "p", "--no-cleanup", "--with-data", &retry]);
    assert_eq!(code, 2, "{v:#}");
    let reason = &v["batch"]["reason"];
    assert_eq!(reason["reason"], "child_cancelled", "{v:#}");
    assert_eq!(reason["children"], json!(["B"]), "{v:#}");
    let message = reason["message"].as_str().unwrap();
    assert!(message.contains("B was cancelled"), "{message}");
    assert!(message.contains("a parent with a new name"), "{message}");
    assert_eq!(batch.logs(), before);

    // Without the cancelled child the same retry works.
    let retry = json!({"retry_failed": {"children": ["A"]}}).to_string();
    let v = batch.ok(&["next", "p", "--no-cleanup", "--with-data", &retry]);
    assert_eq!(entry(&v, "A")["outcome"], "running", "{v:#}");
    assert_eq!(entry(&v, "B")["outcome"], "failure", "{v:#}");
}

/// A tick offers a retry only for what `retry_failed` can run again: neither
/// the cancelled child nor a task skipped because of it, directly or further
/// down. It holds while the batch runs and once it has ended.
#[test]
fn no_retry_is_offered_for_a_cancelled_child_or_what_it_skipped() {
    // F is listed before E, which it waits on.
    let batch = Batch::new(
        "skip_dependents",
        &[
            ("A", &[]),
            ("B", &[]),
            ("F", &["E"]),
            ("E", &["B"]),
            ("G", &["A"]),
            ("D", &[]),
        ],
    );
    batch.drive("A", "fail");
    batch.cancel("B");
    let v = batch.tick();
    assert_eq!(v["state"], "plan", "{v:#}");
    for skipped in ["E", "F", "G"] {
        assert_eq!(entry(&v, skipped)["outcome"], "skipped", "{v:#}");
    }
    assert_eq!(offered(&v), ["A", "G"], "{v:#}");

    batch.drive("D", "done");
    let v = batch.tick();
    assert_eq!(v["state"], "analyze", "{v:#}");
    for not_offered in ["B", "E", "F"] {
        assert!(!offered(&v).contains(&not_offered), "{v:#}");
    }
    assert!(offered(&v).contains(&"A"), "{v:#}");
}

/// Stays as it was: a cancel that names a successor, which an older koto
/// wrote when a run was replaced, doesn't end the child for the batch.
#[test]
fn a_child_replaced_by_another_run_still_counts_as_running() {
    let batch = Batch::with_b_and_d_running("skip_dependents");
    batch.append_cancel(
        "B",
        json!({"state": "work", "reason": "replaced by p.B2", "replaced_by": "p.B2"}),
    );
    let v = batch.tick();
    assert_eq!(entry(&v, "B")["outcome"], "running", "{v:#}");
    assert_eq!(entry(&v, "C")["outcome"], "blocked", "{v:#}");
    let b = gate_entry(&v, "B");
    assert_eq!(b["outcome"], "pending", "{b:#}");
    assert!(b.get("reason").is_none(), "{b:#}");
}

/// Stays as it was: a child that had finished keeps how it finished, whatever
/// is written behind it.
#[test]
fn a_cancel_after_the_child_finished_changes_nothing() {
    let batch = Batch::with_b_and_d_running("skip_dependents");
    batch.drive("B", "done");
    batch.append_cancel("B", json!({"state": "done", "reason": "too late"}));
    let v = batch.tick();
    assert_eq!(entry(&v, "B")["outcome"], "success", "{v:#}");
    assert_eq!(entry(&v, "C")["outcome"], "running", "{v:#}");
}

/// The cancel is in the child's log, so the child's template isn't needed to
/// see it.
#[test]
fn a_cancelled_child_counts_as_failed_without_its_template() {
    let batch = Batch::with_b_and_d_running("skip_dependents");
    let log = std::fs::read_to_string(batch.log_of("p.B")).unwrap();
    let template = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|e| e["payload"]["template_path"].as_str().map(PathBuf::from))
        .expect("the child's log names its compiled template");
    batch.cancel("B");
    std::fs::remove_file(&template).unwrap();

    let b = batch.status_of("B");
    assert_eq!(b["outcome"], "failure", "{b:#}");
    assert_eq!(b["reason"], "cancelled", "{b:#}");
}

/// A child that runs a batch of its own and is cancelled counts as failed in
/// the outer batch, and a retry of it is refused for the cancel alone.
#[test]
fn a_cancelled_child_with_a_batch_of_its_own_counts_as_failed() {
    let batch = Batch::new("skip_dependents", &[("D", &[])]);
    let nested = PARENT.replace("POLICY", "skip_dependents");
    std::fs::write(batch.path().join("nested.md"), nested).unwrap();
    std::fs::write(
        batch.path().join("outer.md"),
        PARENT.replace("POLICY", "skip_dependents"),
    )
    .unwrap();
    batch.ok(&["init", "o", "--template", "outer.md"]);
    let tasks = json!({"tasks": [
        {"name": "N", "waits_on": [], "vars": {}, "template": "nested.md"},
        {"name": "D", "waits_on": [], "vars": {}},
    ]});
    batch.ok(&[
        "next",
        "o",
        "--no-cleanup",
        "--with-data",
        &tasks.to_string(),
    ]);
    let inner = json!({"tasks": [{"name": "X", "waits_on": [], "vars": {}}]});
    batch.ok(&[
        "next",
        "o.N",
        "--no-cleanup",
        "--with-data",
        &inner.to_string(),
    ]);
    batch.ok(&["cancel", "o.N"]);

    let v = batch.ok(&["next", "o", "--no-cleanup"]);
    let n = entry(&v, "N");
    assert_eq!(n["outcome"], "failure", "{v:#}");
    assert_eq!(n["ready_to_drive"], false, "{v:#}");

    let retry = json!({"retry_failed": {"children": ["N"]}}).to_string();
    let (code, v) = batch.run(&["next", "o", "--no-cleanup", "--with-data", &retry]);
    assert_eq!(code, 2, "{v:#}");
    assert_eq!(v["batch"]["reason"]["reason"], "child_cancelled", "{v:#}");
}

const PLAIN_PARENT: &str = r#"---
name: plain
version: "1.0"
initial_state: wait
states:
  wait:
    gates:
      children:
        type: children-complete
    transitions:
      - target: some_failed
        when:
          gates.children.all_complete: true
          gates.children.any_failed: true
      - target: all_done
        when:
          gates.children.all_complete: true
          gates.children.any_failed: false
  some_failed:
    terminal: true
  all_done:
    terminal: true
---

## wait

Wait.

## some_failed

Some failed.

## all_done

All done.
"#;

/// A parent that waits for a child it has without a batch sees a cancelled
/// one as failed too.
#[test]
fn a_cancelled_child_counts_as_failed_without_a_batch() {
    let batch = Batch::new("skip_dependents", &[("D", &[])]);
    std::fs::write(batch.path().join("plain.md"), PLAIN_PARENT).unwrap();
    batch.ok(&["init", "q", "--template", "plain.md"]);
    batch.ok(&["init", "k", "--template", "child.md", "--parent", "q"]);
    let v = batch.ok(&["next", "q", "--no-cleanup"]);
    assert_eq!(v["state"], "wait", "{v:#}");

    batch.ok(&["cancel", "k"]);
    let v = batch.ok(&["next", "q", "--no-cleanup"]);
    assert_eq!(v["state"], "some_failed", "{v:#}");
}

/// An outer batch counts a cancelled child of an inner one as failed, in the
/// inner parent's `subbatch_status`.
#[test]
fn an_inner_batchs_cancelled_child_counts_as_failed_in_the_outer_one() {
    let batch = Batch::new("skip_dependents", &[("D", &[])]);
    let nested = PARENT.replace("POLICY", "skip_dependents");
    std::fs::write(batch.path().join("nested.md"), nested).unwrap();
    batch.ok(&["init", "o", "--template", "batch.md"]);
    let outer =
        json!({"tasks": [{"name": "N", "waits_on": [], "vars": {}, "template": "nested.md"}]});
    let inner = json!({"tasks": [
        {"name": "X", "waits_on": [], "vars": {}},
        {"name": "Y", "waits_on": [], "vars": {}},
    ]});
    for (parent, tasks) in [("o", outer), ("o.N", inner)] {
        let tasks = tasks.to_string();
        batch.ok(&["next", parent, "--no-cleanup", "--with-data", &tasks]);
    }
    batch.ok(&["cancel", "o.N.X"]);

    let v = batch.ok(&["next", "o", "--no-cleanup"]);
    assert_eq!(
        entry(&v, "N")["subbatch_status"],
        json!({"success": 0, "failed": 1, "skipped": 0, "pending": 1}),
        "{v:#}"
    );
}
