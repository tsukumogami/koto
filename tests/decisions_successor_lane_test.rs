//! A lane's successor reads what its predecessor held (issue 1006).
//!
//! A lane manager runs under its own anchor, and the workers it dispatches
//! sit under that anchor. When the lane is handed over, the successor run
//! (`koto init S --continues P --supersede`) is opened by a new agent
//! session, so it sits under a new anchor that nothing links to the old
//! one. At the successor's position, and at its anchor, both reads of
//! `koto decisions open` must still list the predecessor run's own
//! questions, the questions of the workers under the old anchor, and the
//! questions addressed to the old run or anchor, each once. A read higher
//! up lists them once too, and says where each stands now: beside the
//! successor.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` pointed into its own temporary directory, and with
//! every variable koto reads an identity or backend from removed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::PathBuf;

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_DISPATCHER_ANCHOR",
    "KOTO_DISPATCHER_PREFIX",
    "KOTO_SESSION_BACKEND",
    "KOTO_TEST_DECISIONS_FAULT",
];

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env { _tmp: tmp, root }
    }

    fn run(&self, env: &[(&str, &str)], args: &[&str]) -> String {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "expected success from {args:?}\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    /// Open the anchor of harness session `harness`, dispatched by
    /// `dispatcher` when one is named, and return its name.
    fn anchor(&self, harness: &str, dispatcher: Option<&str>) -> String {
        let env: Vec<(&str, &str)> = dispatcher
            .map(|d| ("KOTO_DISPATCHER_ANCHOR", d))
            .into_iter()
            .collect();
        let harness = format!("--harness-session={harness}");
        let out = self.run(
            &env,
            &["session", "anchor", "open", &harness, "--source=startup"],
        );
        out.lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor= line: {out}"))
            .to_string()
    }

    /// Start workflow `name` held by `anchor`, with `extra` arguments.
    fn held(&self, name: &str, anchor: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.run(&[("KOTO_ANCHOR", anchor)], &args);
    }

    /// Raise question `question` in `raiser`, waiting on `recipient`, and
    /// return its identity.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text={question}");
        let r = format!("recipient={recipient}");
        let out: Value = serde_json::from_str(
            self.run(
                &[],
                &[
                    "decisions",
                    "record",
                    raiser,
                    "--kind",
                    "escalate",
                    "--outcome",
                    "escalated",
                    "--subject",
                    &q,
                    "--subject",
                    &t,
                    "--subject",
                    &r,
                    "--by",
                    "session",
                ],
            )
            .trim(),
        )
        .unwrap();
        format!(
            "{}/{}",
            out["decision"]["session"]["id"].as_str().unwrap(),
            out["id"].as_str().unwrap()
        )
    }

    /// The items of `koto decisions open --person owner --at <at>`, by
    /// identity. Panics on an identity listed twice.
    fn owner_read(&self, at: &str) -> BTreeMap<String, Value> {
        let out: Value = serde_json::from_str(
            self.run(
                &[],
                &[
                    "decisions",
                    "open",
                    "--person",
                    "owner",
                    "--at",
                    at,
                    "--format",
                    "v1",
                ],
            )
            .trim(),
        )
        .unwrap();
        assert_eq!(out["unread"], serde_json::json!([]), "{out}");
        by_identity(&out["items"], "identity", &out)
    }

    /// The questions of `koto decisions open --at <at>`, by identity.
    fn plain_read(&self, at: &str) -> BTreeMap<String, Value> {
        let out: Value =
            serde_json::from_str(self.run(&[], &["decisions", "open", "--at", at]).trim()).unwrap();
        by_identity(&out["questions"], "identity", &out)
    }
}

fn by_identity(list: &Value, key: &str, whole: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for item in list
        .as_array()
        .unwrap_or_else(|| panic!("no list: {whole}"))
    {
        let id = item[key].as_str().unwrap().to_string();
        assert!(
            out.insert(id.clone(), item.clone()).is_none(),
            "{id} listed twice: {whole}"
        );
    }
    out
}

/// The tree the issue describes: a top anchor; a lane anchor under it
/// holding the lane's run, which raised an owner question; a worker
/// anchor dispatched under the lane anchor, whose run raised one owner
/// question and one question to its manager (the lane anchor); then the
/// lane handed over to a successor run under a new anchor.
struct Lane {
    env: Env,
    top: String,
    old_anchor: String,
    new_anchor: String,
    /// The lane run's owner question.
    manager_q: String,
    /// The worker's owner question.
    worker_owner_q: String,
    /// The worker's question to its manager.
    worker_manager_q: String,
}

fn handed_over_lane() -> Lane {
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.held("lanerun", &old_anchor, &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.held("workrun", &worker_anchor, &[]);
    let manager_q = env.raise("lanerun", "which release train?", "person:owner");
    let worker_owner_q = env.raise("workrun", "may I drop the old flag?", "person:owner");
    let to_manager = format!("anchor:{old_anchor}");
    let worker_manager_q = env.raise("workrun", "is the schema final?", &to_manager);
    let new_anchor = env.anchor("lane2", Some(&top));
    env.held(
        "lanerun2",
        &new_anchor,
        &["--continues", "lanerun", "--supersede"],
    );
    Lane {
        env,
        top,
        old_anchor,
        new_anchor,
        manager_q,
        worker_owner_q,
        worker_manager_q,
    }
}

fn ids(read: &BTreeMap<String, Value>) -> Vec<&str> {
    read.keys().map(String::as_str).collect()
}

fn sorted(mut v: Vec<&str>) -> Vec<&str> {
    v.sort();
    v
}

#[test]
fn the_successors_owner_read_lists_the_lanes_three_questions_once() {
    let l = handed_over_lane();
    let want = sorted(vec![
        l.manager_q.as_str(),
        l.worker_owner_q.as_str(),
        l.worker_manager_q.as_str(),
    ]);
    for at in ["lanerun2", l.new_anchor.as_str()] {
        let read = l.env.owner_read(at);
        assert_eq!(ids(&read), want, "owner read at {at}: {read:?}");
        let m = &read[&l.manager_q];
        assert_eq!(m["raised_by"], "lanerun", "{m}");
        assert_eq!(m["raised_by_now"], "lanerun2", "{m}");
        assert_eq!(m["waiting_on"], "person:owner", "{m}");
        let w = &read[&l.worker_manager_q];
        assert_eq!(w["raised_by"], "workrun", "{w}");
        assert_eq!(w["waiting_on"], format!("anchor:{}", l.old_anchor), "{w}");
        assert_eq!(w["waiting_on_now"], "session:lanerun2", "{w}");
        let o = &read[&l.worker_owner_q];
        assert_eq!(o["raised_by_now"], "workrun", "{o}");
        assert_eq!(o["waiting_on_now"], "person:owner", "{o}");
    }
}

#[test]
fn the_successors_plain_read_lists_the_lane_with_its_relation_to_it() {
    let l = handed_over_lane();
    for at in ["lanerun2", l.new_anchor.as_str()] {
        let read = l.env.plain_read(at);
        assert_eq!(
            ids(&read),
            sorted(vec![
                l.manager_q.as_str(),
                l.worker_owner_q.as_str(),
                l.worker_manager_q.as_str(),
            ]),
            "plain read at {at}: {read:?}"
        );
        assert_eq!(read[&l.manager_q]["relation"], "raised");
        assert_eq!(read[&l.worker_owner_q]["relation"], "below");
        assert_eq!(read[&l.worker_manager_q]["relation"], "addressee");
    }
}

#[test]
fn the_tops_read_lists_each_once_beside_the_successor() {
    let l = handed_over_lane();
    let read = l.env.owner_read(&l.top);
    assert_eq!(
        ids(&read),
        sorted(vec![
            l.manager_q.as_str(),
            l.worker_owner_q.as_str(),
            l.worker_manager_q.as_str(),
        ]),
        "{read:?}"
    );
    assert_eq!(read[&l.manager_q]["raised_by_now"], "lanerun2");
    assert_eq!(
        read[&l.worker_manager_q]["waiting_on_now"],
        "session:lanerun2"
    );
    let plain = l.env.plain_read(&l.top);
    assert_eq!(plain.len(), 3, "{plain:?}");
    assert!(
        plain.values().all(|q| q["relation"] == "below"),
        "{plain:?}"
    );
}

#[test]
fn nothing_from_a_sibling_lane_reaches_the_successor() {
    let l = handed_over_lane();
    // A second lane under the same top, with a worker of its own.
    let other = l.env.anchor("other", Some(&l.top));
    l.env.held("otherrun", &other, &[]);
    let other_worker = l.env.anchor("otherworker", Some(&other));
    l.env.held("otherwork", &other_worker, &[]);
    let theirs = l.env.raise("otherwork", "not this lane's", "person:owner");
    let to_other = format!("anchor:{other}");
    let theirs_up = l.env.raise("otherwork", "nor this", &to_other);
    for at in ["lanerun2", l.new_anchor.as_str()] {
        let owner = l.env.owner_read(at);
        let plain = l.env.plain_read(at);
        for q in [&theirs, &theirs_up] {
            assert!(!owner.contains_key(q), "{q} at {at}: {owner:?}");
            assert!(!plain.contains_key(q), "{q} at {at}: {plain:?}");
        }
        assert_eq!(owner.len(), 3, "{owner:?}");
    }
    let top = l.env.owner_read(&l.top);
    assert_eq!(top.len(), 5, "{top:?}");
    assert_eq!(top[&theirs_up]["waiting_on_now"], format!("anchor:{other}"));
}

#[test]
fn a_plain_continues_takes_over_no_anchor() {
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.held("lanerun", &old_anchor, &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.held("workrun", &worker_anchor, &[]);
    let to_manager = format!("anchor:{old_anchor}");
    let q = env.raise("workrun", "is the schema final?", &to_manager);
    let new_anchor = env.anchor("lane2", Some(&top));
    env.held("lanerun2", &new_anchor, &["--continues", "lanerun"]);
    for at in ["lanerun2", new_anchor.as_str()] {
        assert!(env.owner_read(at).is_empty(), "owner read at {at}");
        assert!(env.plain_read(at).is_empty(), "plain read at {at}");
    }
    let top_read = env.owner_read(&top);
    assert_eq!(top_read[&q]["waiting_on_now"], to_manager);
}

#[test]
fn an_anchor_split_between_two_successors_is_taken_over_by_neither() {
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.held("lanerun", &old_anchor, &[]);
    env.held("siderun", &old_anchor, &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.held("workrun", &worker_anchor, &[]);
    let q = env.raise("workrun", "whose worker am I?", "person:owner");
    let a2 = env.anchor("lane2", Some(&top));
    env.held("lanerun2", &a2, &["--continues", "lanerun", "--supersede"]);
    let b2 = env.anchor("side2", Some(&top));
    env.held("siderun2", &b2, &["--continues", "siderun", "--supersede"]);
    for at in ["lanerun2", "siderun2"] {
        assert!(!env.owner_read(at).contains_key(&q), "listed at {at}");
    }
    let top_read = env.owner_read(&top);
    assert_eq!(top_read.len(), 1, "{top_read:?}");
    assert!(top_read.contains_key(&q));
}
