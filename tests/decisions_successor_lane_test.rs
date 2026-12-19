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

#[path = "support/continues_fixture.rs"]
mod continues_fixture;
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

/// The `sha256:<hex>` packet subject for content a person can answer
/// `question` from: context, problem, the question and two reasoned options.
fn packet_of(question: &str) -> String {
    use sha2::{Digest, Sha256};
    let content = serde_json::to_vec(&serde_json::json!({
        "context": "c",
        "problem": "p",
        "question": question,
        "options": [
            {"label": "yes", "description": "d", "reason": "r"},
            {"label": "no", "description": "d", "reason": "r"},
        ],
    }))
    .unwrap();
    format!("sha256:{}", hex::encode(Sha256::digest(&content)))
}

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
        self.anchor_with(harness, dispatcher, &[])
    }

    /// [`Env::anchor`] with `extra` arguments to the open.
    fn anchor_with(&self, harness: &str, dispatcher: Option<&str>, extra: &[&str]) -> String {
        let env: Vec<(&str, &str)> = dispatcher
            .map(|d| ("KOTO_DISPATCHER_ANCHOR", d))
            .into_iter()
            .collect();
        let harness = format!("--harness-session={harness}");
        let mut args = vec!["session", "anchor", "open", &harness, "--source=startup"];
        args.extend_from_slice(extra);
        let out = self.run(&env, &args);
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

    /// Record an undecided attempt in `session`; the `--basis` naming it.
    fn attempt(&self, session: &str, what: &str) -> String {
        let what = format!("what=could not decide {what}");
        let out: Value = serde_json::from_str(
            self.run(
                &[],
                &[
                    "decisions",
                    "record",
                    session,
                    "--kind",
                    "judgment",
                    "--outcome",
                    "settled",
                    "--subject",
                    &what,
                    "--subject",
                    "result=undecided",
                    "--by",
                    "session",
                ],
            )
            .trim(),
        )
        .unwrap();
        format!("{session}:{}", out["id"].as_str().unwrap())
    }

    /// Raise question `question` in `raiser`, waiting on `recipient`, and
    /// return its identity. An ask to a person cites an undecided attempt
    /// recorded first and names a packet shaped as koto requires.
    fn raise(&self, raiser: &str, question: &str, recipient: &str) -> String {
        let q = format!("question={question}");
        let t = format!("text={question}");
        let r = format!("recipient={recipient}");
        let mut args = vec![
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
        ];
        let (packet, basis);
        if recipient.starts_with("person:") {
            packet = format!("packet={}", packet_of(question));
            basis = self.attempt(raiser, question);
            args.extend(["--subject", &packet, "--basis", &basis]);
        }
        let out: Value = serde_json::from_str(self.run(&[], &args).trim()).unwrap();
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
    // Continues the lane, but nothing fenced it (an older koto's
    // `--continues` alone).
    env.held("lanerun2", &new_anchor, &[]);
    let sessions = env.root.join("sessions");
    continues_fixture::link_unfenced(&sessions, "lanerun2", "lanerun");
    assert!(sessions
        .join("lanerun2/ctx/koto/links/continues/lanerun")
        .is_file());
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

/// A lane whose old anchor also holds `siderun`, a run never handed over,
/// which raised an owner question; the lane run is then superseded under
/// a new anchor. The old anchor is opened with an observed key so a test
/// can close it. Returns the env, the top, the old anchor, the side run's
/// question and the worker's question to its manager.
fn lane_with_side_run() -> (Env, String, String, String, String) {
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor_with("lane", Some(&top), &["--observed-key", "k"]);
    env.held("lanerun", &old_anchor, &[]);
    env.held("siderun", &old_anchor, &[]);
    let side_q = env.raise("siderun", "still mine", "person:owner");
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.held("workrun", &worker_anchor, &[]);
    let to_manager = format!("anchor:{old_anchor}");
    let worker_q = env.raise("workrun", "is the schema final?", &to_manager);
    let new_anchor = env.anchor("lane2", Some(&top));
    env.held(
        "lanerun2",
        &new_anchor,
        &["--continues", "lanerun", "--supersede"],
    );
    (env, top, old_anchor, side_q, worker_q)
}

#[test]
fn an_anchor_still_holding_a_live_run_is_not_taken_over() {
    let (env, top, old_anchor, side_q, worker_q) = lane_with_side_run();
    for at in ["lanerun2", "anchor-lane2"] {
        let owner = env.owner_read(at);
        let plain = env.plain_read(at);
        for q in [&side_q, &worker_q] {
            assert!(!owner.contains_key(q), "{q} at {at}: {owner:?}");
            assert!(!plain.contains_key(q), "{q} at {at}: {plain:?}");
        }
    }
    let top_read = env.owner_read(&top);
    assert!(top_read.contains_key(&side_q), "{top_read:?}");
    assert_eq!(
        top_read[&worker_q]["waiting_on_now"],
        format!("anchor:{old_anchor}")
    );
}

#[test]
fn a_cancelled_side_run_no_longer_holds_the_anchor() {
    let (env, _top, _old, side_q, worker_q) = lane_with_side_run();
    env.run(&[], &["cancel", "siderun"]);
    let read = env.owner_read("lanerun2");
    assert!(read.contains_key(&worker_q), "{read:?}");
    assert_eq!(read[&worker_q]["waiting_on_now"], "session:lanerun2");
    // The cancelled run's own question is still the old anchor's, below
    // the successor now, and listed there once.
    assert!(read.contains_key(&side_q), "{read:?}");
}

#[test]
fn a_closed_anchor_is_taken_over_whatever_it_left_behind() {
    let (env, _top, _old, side_q, worker_q) = lane_with_side_run();
    env.run(
        &[],
        &[
            "session",
            "anchor",
            "close",
            "--key=k",
            "--harness-session=lane",
        ],
    );
    let read = env.owner_read("lanerun2");
    assert!(read.contains_key(&worker_q), "{read:?}");
    assert!(read.contains_key(&side_q), "{read:?}");
}

/// A root coordinator: its run is held directly by the top anchor, which
/// has no dispatcher, and another lane is dispatched under the top with a
/// worker question. The coordinator run is then superseded by a run under
/// a fresh anchor with no dispatcher. With `also_live`, the top anchor
/// also holds a second run that isn't handed over.
fn replaced_root(also_live: bool) -> (Env, String) {
    let env = Env::new();
    let top = env.anchor("top", None);
    env.held("coord", &top, &[]);
    if also_live {
        env.held("notes", &top, &[]);
    }
    let lane = env.anchor("lane", Some(&top));
    env.held("lanerun", &lane, &[]);
    let q = env.raise("lanerun", "a lane question", "person:owner");
    let fresh = env.anchor("top2", None);
    env.held("coord2", &fresh, &["--continues", "coord", "--supersede"]);
    (env, q)
}

#[test]
fn a_root_whose_every_live_run_was_handed_over_is_taken_over() {
    // The root was replaced: its successor reads the whole tree.
    let (env, q) = replaced_root(false);
    for at in ["coord2", "anchor-top2"] {
        let read = env.owner_read(at);
        assert!(read.contains_key(&q), "at {at}: {read:?}");
        assert_eq!(read.len(), 1, "{read:?}");
    }
}

#[test]
fn a_root_still_holding_a_live_run_is_not_taken_over() {
    let (env, q) = replaced_root(true);
    for at in ["coord2", "anchor-top2"] {
        assert!(!env.owner_read(at).contains_key(&q), "at {at}");
        assert!(!env.plain_read(at).contains_key(&q), "at {at}");
    }
}

#[test]
fn a_side_run_at_a_terminal_state_no_longer_holds_the_anchor() {
    // A coordinate manager's anchor often also holds an explore or release
    // run that finished and was kept. The old anchor is still open when
    // the successor starts.
    let (env, _top, old_anchor, side_q, worker_q) = lane_with_side_run();
    env.run(
        &[("KOTO_ANCHOR", &old_anchor)],
        &["next", "siderun", "--to", "done", "--no-cleanup"],
    );
    let status: Value = serde_json::from_str(env.run(&[], &["status", "siderun"]).trim()).unwrap();
    assert_eq!(status["current_state"], "done", "{status}");
    for at in ["lanerun2", "anchor-lane2"] {
        let read = env.owner_read(at);
        assert!(read.contains_key(&worker_q), "at {at}: {read:?}");
        assert!(read.contains_key(&side_q), "at {at}: {read:?}");
        assert_eq!(read[&worker_q]["waiting_on_now"], "session:lanerun2");
    }
}

// ---------------------------------------------------------------------------
// Acting on a question waiting on a taken-over anchor (issue 1007).
//
// The successor that took over the old anchor may answer, pass up and carry
// a question waiting on it, as it may one waiting on its predecessor run.
// Nobody else gains that right.

/// What a koto command printed and how it exited.
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("{e}: {}\n{}", self.stdout, self.stderr))
    }
}

impl Env {
    /// Run koto with `args`, whatever it exits with.
    fn try_run(&self, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        let out = cmd.args(args).output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// A session's answer to `question` (`<session id>/<decision id>`,
    /// raised in `raiser`), given in `in_session`.
    fn answer(&self, raiser: &str, question: &str, in_session: &str) -> Out {
        let id = decision_id(question);
        self.try_run(&[
            "decisions",
            "answer",
            raiser,
            id,
            "--in",
            in_session,
            "--by",
            "session",
            "--text",
            "yes, it is final",
        ])
    }

    /// A pass-up of `question` recorded in `in_session`, to `to`.
    fn pass_up(&self, raiser: &str, question: &str, in_session: &str, to: &str) -> Out {
        let id = decision_id(question);
        self.try_run(&[
            "decisions",
            "readdress",
            raiser,
            id,
            "--in",
            in_session,
            "--to",
            to,
            "--by",
            "session",
        ])
    }

    /// A carry of `question` recorded in `in_session`, to `to`.
    fn carry(&self, raiser: &str, question: &str, in_session: &str, to: &str) -> Out {
        let id = decision_id(question);
        self.try_run(&[
            "decisions",
            "carry",
            "--in",
            in_session,
            "--by",
            "session",
            "--to",
            to,
            "--reason",
            "the lane was handed over",
            "--",
            raiser,
            id,
        ])
    }

    /// The question `question` as `koto decisions open --at <at>` lists
    /// it, if it does.
    fn listed_at(&self, at: &str, question: &str) -> Option<Value> {
        self.plain_read(at).remove(question)
    }
}

/// The decision id of an identity `<session id>/<decision id>`.
fn decision_id(identity: &str) -> &str {
    identity.rsplit_once('/').unwrap().1
}

/// Written, and counted toward its question.
fn counted(out: &Out) {
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["counts"], true, "{}", out.stdout);
}

/// Refused by the writer: nothing written.
fn refused(out: &Out) {
    assert_ne!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
}

/// Written, but not counted, because its writer may not carry the question.
fn not_allowed(out: &Out) {
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["counts"], false, "{v}");
    assert_eq!(v["anomaly"]["reason"], "writer_not_allowed", "{v}");
}

#[test]
fn the_successor_answers_a_question_waiting_on_the_anchor_it_took_over() {
    let l = handed_over_lane();
    let out = l.env.answer("workrun", &l.worker_manager_q, "lanerun2");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    for at in ["lanerun2", l.new_anchor.as_str(), l.top.as_str()] {
        assert!(
            l.env.listed_at(at, &l.worker_manager_q).is_none(),
            "still open at {at}"
        );
    }
    assert!(!l.env.owner_read(&l.top).contains_key(&l.worker_manager_q));
}

#[test]
fn the_successor_passes_up_a_question_waiting_on_the_anchor_it_took_over() {
    let l = handed_over_lane();
    let to_top = format!("anchor:{}", l.top);
    let out = l
        .env
        .pass_up("workrun", &l.worker_manager_q, "lanerun2", &to_top);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["addressee"]["kind"], "anchor", "{v}");
    assert_eq!(v["addressee"]["name"], l.top.as_str(), "{v}");
    let top = l.env.owner_read(&l.top);
    assert_eq!(top[&l.worker_manager_q]["waiting_on"], to_top, "{top:?}");
}

#[test]
fn the_successor_carries_a_question_waiting_on_the_anchor_it_took_over() {
    let l = handed_over_lane();
    let out = l.env.carry(
        "workrun",
        &l.worker_manager_q,
        "lanerun2",
        "session:lanerun2",
    );
    counted(&out);
    let top = l.env.owner_read(&l.top);
    assert_eq!(
        top[&l.worker_manager_q]["waiting_on"], "session:lanerun2",
        "{top:?}"
    );
    let at = l.env.listed_at("lanerun2", &l.worker_manager_q).unwrap();
    assert_eq!(at["relation"], "addressee", "{at}");
}

#[test]
fn a_sibling_lane_may_not_act_on_a_question_waiting_on_the_old_anchor() {
    let l = handed_over_lane();
    let other = l.env.anchor("other", Some(&l.top));
    l.env.held("otherrun", &other, &[]);
    let q = &l.worker_manager_q;
    refused(&l.env.answer("workrun", q, "otherrun"));
    refused(
        &l.env
            .pass_up("workrun", q, "otherrun", &format!("anchor:{}", l.top)),
    );
    not_allowed(&l.env.carry("workrun", q, "otherrun", "session:otherrun"));
    let top = l.env.owner_read(&l.top);
    assert_eq!(
        top[q]["waiting_on"],
        format!("anchor:{}", l.old_anchor),
        "{top:?}"
    );
}

#[test]
fn a_plain_continues_may_not_act_on_a_question_waiting_on_the_old_anchor() {
    let env = Env::new();
    let top = env.anchor("top", None);
    let old_anchor = env.anchor("lane", Some(&top));
    env.held("lanerun", &old_anchor, &[]);
    let worker_anchor = env.anchor("worker", Some(&old_anchor));
    env.held("workrun", &worker_anchor, &[]);
    let to_manager = format!("anchor:{old_anchor}");
    let q = env.raise("workrun", "is the schema final?", &to_manager);
    let new_anchor = env.anchor("lane2", Some(&top));
    // Continues the lane, but nothing fenced it (an older koto's
    // `--continues` alone).
    env.held("lanerun2", &new_anchor, &[]);
    let sessions = env.root.join("sessions");
    continues_fixture::link_unfenced(&sessions, "lanerun2", "lanerun");
    assert!(sessions
        .join("lanerun2/ctx/koto/links/continues/lanerun")
        .is_file());
    refused(&env.answer("workrun", &q, "lanerun2"));
    refused(&env.pass_up("workrun", &q, "lanerun2", &format!("anchor:{top}")));
    not_allowed(&env.carry("workrun", &q, "lanerun2", "session:lanerun2"));
    assert_eq!(env.owner_read(&top)[&q]["waiting_on"], to_manager);
}

#[test]
fn an_anchor_still_holding_a_live_run_keeps_its_questions_from_the_successor() {
    let (env, top, old_anchor, _side_q, worker_q) = lane_with_side_run();
    refused(&env.answer("workrun", &worker_q, "lanerun2"));
    not_allowed(&env.carry("workrun", &worker_q, "lanerun2", "session:lanerun2"));
    assert_eq!(
        env.owner_read(&top)[&worker_q]["waiting_on"],
        format!("anchor:{old_anchor}")
    );
    // The old anchor wasn't taken over, so it still answers for itself.
    let out = env.answer("workrun", &worker_q, &old_anchor);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
}

/// Hand the successor's lane on again: `lanerun3`, under a third anchor,
/// supersedes `lanerun2`.
fn hand_over_again(l: &Lane) {
    let third = l.env.anchor("lane3", Some(&l.top));
    l.env.held(
        "lanerun3",
        &third,
        &["--continues", "lanerun2", "--supersede"],
    );
}

#[test]
fn an_answer_from_the_successor_keeps_counting_after_another_hand_over() {
    let l = handed_over_lane();
    let out = l.env.answer("workrun", &l.worker_manager_q, "lanerun2");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    hand_over_again(&l);
    for at in [l.top.as_str(), "lanerun3"] {
        assert!(
            l.env.listed_at(at, &l.worker_manager_q).is_none(),
            "open again at {at}"
        );
        assert!(!l.env.owner_read(at).contains_key(&l.worker_manager_q));
    }
}

#[test]
fn a_carry_from_the_successor_keeps_counting_after_another_hand_over() {
    let l = handed_over_lane();
    counted(&l.env.carry(
        "workrun",
        &l.worker_manager_q,
        "lanerun2",
        "session:lanerun2",
    ));
    hand_over_again(&l);
    let top = l.env.owner_read(&l.top);
    assert_eq!(
        top[&l.worker_manager_q]["waiting_on"], "session:lanerun2",
        "{top:?}"
    );
    assert_eq!(
        top[&l.worker_manager_q]["waiting_on_now"], "session:lanerun3",
        "{top:?}"
    );
}

#[test]
fn a_live_run_opened_under_the_old_anchor_later_takes_back_nothing_that_counted() {
    // An answer, a carry and a pass-up the successor recorded while the
    // anchor was taken over count for good: a run opened under the old
    // anchor afterwards stops later writes, never earlier ones.
    let l = handed_over_lane();
    let to_manager = format!("anchor:{}", l.old_anchor);
    let carried = l.env.raise("workrun", "carry me", &to_manager);
    let passed = l.env.raise("workrun", "pass me up", &to_manager);
    let out = l.env.answer("workrun", &l.worker_manager_q, "lanerun2");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    counted(
        &l.env
            .carry("workrun", &carried, "lanerun2", "session:lanerun2"),
    );
    let to_top = format!("anchor:{}", l.top);
    let out = l.env.pass_up("workrun", &passed, "lanerun2", &to_top);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);

    l.env.held("laterun", &l.old_anchor, &[]);
    let later = l.env.raise("workrun", "after the late run", &to_manager);

    let top = l.env.owner_read(&l.top);
    assert!(!top.contains_key(&l.worker_manager_q), "{top:?}");
    assert_eq!(top[&carried]["waiting_on"], "session:lanerun2", "{top:?}");
    assert_eq!(top[&passed]["waiting_on"], to_top, "{top:?}");
    // The anchor isn't taken over any more, so a new write is refused.
    refused(&l.env.answer("workrun", &later, "lanerun2"));
    not_allowed(
        &l.env
            .carry("workrun", &later, "lanerun2", "session:lanerun2"),
    );
}

#[test]
fn the_old_anchor_still_answers_for_itself_once_taken_over() {
    let l = handed_over_lane();
    let out = l.env.answer("workrun", &l.worker_manager_q, &l.old_anchor);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!l.env.owner_read(&l.top).contains_key(&l.worker_manager_q));
}

impl Env {
    /// How many times koto listed every session in the store while running
    /// `args` (the store-scan probe's lines on stderr), and the output.
    fn listings(&self, args: &[&str]) -> (usize, Out) {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        cmd.env("KOTO_TEST_STORE_SCAN_PROBE", "1");
        let out = cmd.args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let n = stderr
            .lines()
            .filter(|l| *l == "koto: store: every session enumerated")
            .count();
        (
            n,
            Out {
                code: out.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr,
            },
        )
    }
}

#[test]
fn acting_for_a_taken_over_anchor_lists_the_store_no_more_than_the_read_does() {
    let l = handed_over_lane();
    let to_manager = format!("anchor:{}", l.old_anchor);
    let carried = l.env.raise("workrun", "carry me", &to_manager);
    let passed = l.env.raise("workrun", "pass me up", &to_manager);
    let id = |q: &str| decision_id(q).to_string();
    let (answer_id, pass_id) = (id(&l.worker_manager_q), id(&passed));

    // The successor's answer and pass-up list the store at most once.
    let (n, out) = l.env.listings(&[
        "decisions",
        "answer",
        "workrun",
        &answer_id,
        "--in",
        "lanerun2",
        "--by",
        "session",
        "--text",
        "yes",
    ]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(n <= 1, "the answer listed the store {n} times");
    let to_top = format!("anchor:{}", l.top);
    let (n, out) = l.env.listings(&[
        "decisions",
        "readdress",
        "workrun",
        &pass_id,
        "--in",
        "lanerun2",
        "--to",
        &to_top,
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(n <= 1, "the pass-up listed the store {n} times");
    let carried_id = id(&carried);
    let (n, out) = l.env.listings(&[
        "decisions",
        "carry",
        "--in",
        "lanerun2",
        "--by",
        "session",
        "--to",
        "session:lanerun2",
        "--reason",
        "handed over",
        "--",
        "workrun",
        &carried_id,
    ]);
    counted(&out);
    assert!(n <= 1, "the carry listed the store {n} times");

    // Reads that judge the stamped entries list it once, as without them.
    for args in [
        vec![
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            l.top.as_str(),
            "--format",
            "v1",
        ],
        vec!["decisions", "open", "--at", l.top.as_str()],
        vec!["decisions", "open", "--at", "lanerun2"],
    ] {
        let (n, out) = l.env.listings(&args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        assert_eq!(n, 1, "{args:?} listed the store {n} times");
    }
}

/// The new anchor's copies of its children's records read the takeover as
/// the open read does: a worker dispatched under the new anchor asks the
/// old one, the new anchor answers, and the copy the new anchor holds
/// closes too, so it doesn't keep the anchor once the worker is gone.
#[test]
fn an_answer_for_a_taken_over_anchor_closes_the_question_in_the_new_anchors_copies() {
    let l = handed_over_lane();
    let late_anchor = l.env.anchor("late", Some(&l.new_anchor));
    l.env.held("laterun", &late_anchor, &[]);
    let to_old = format!("anchor:{}", l.old_anchor);
    let q = l.env.raise("laterun", "which port?", &to_old);
    let open_copies = || {
        let na = l.new_anchor.as_str();
        let (n, out) = l
            .env
            .listings(&["decisions", "copies", "--in", na, "--open", "--json"]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        assert!(n <= 1, "the copies read listed the store {n} times");
        let doc = out.json();
        let mut ids = Vec::new();
        for copy in doc["items"].as_array().unwrap() {
            ids.push(copy["identity"].as_str().unwrap().to_string());
        }
        ids
    };
    assert_eq!(open_copies(), [q.as_str()]);
    let out = l.env.answer("laterun", &q, &l.new_anchor);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(l.env.listed_at(&l.new_anchor, &q).is_none());
    assert!(open_copies().is_empty(), "the copy still reads open");

    l.env
        .run(&[], &["session", "cleanup", "laterun", "--force"]);
    l.env
        .run(&[], &["session", "cleanup", &late_anchor, "--force"]);
    assert!(
        open_copies().is_empty(),
        "the copy reads open with the worker gone"
    );
    let out = l.env.try_run(&["session", "cleanup", &l.new_anchor]);
    assert!(
        !out.stderr.contains("holds_question") && !out.stdout.contains("holds_question"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
}
