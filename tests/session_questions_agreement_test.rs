//! The crate read of one session's questions
//! (`koto_session_reader::session_questions::read`) against koto's own
//! answers: every question it returns agrees with `koto decisions history`,
//! `koto decisions open --person/--at` and `koto decisions show` on the
//! recipient, the addressee history, the current addressee, open, and the
//! entry in effect. The read is bounded (it opens no file of an unrelated
//! session), follows no symlink, doesn't block on a FIFO, returns missing
//! where a session directory can't be stat'ed, and writes nothing.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory. A person's answer
//! is recorded from the accepted fixture under `tests/fixtures/prompt/`,
//! the way `tests/decisions_precedence_test.rs` does.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_fs::TempDir;
use koto_session_reader::session_questions::{
    self as sq, DeciderKind, Outcome, QuestionsRead, Reading, Reason, Recipient, Relation, Status,
};
use prompt_fixture as fx;
use serde_json::{json, Value};

const CLEARED_ENV: [&str; 6] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
];

const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

const POSITIONS: [&str; 5] = [
    "worker",
    "manager",
    "director",
    "other-lead",
    "other-worker",
];

struct Env {
    _records: fx::Records,
    _tmp: TempDir,
    root: PathBuf,
    calls: std::cell::Cell<u32>,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// A raised question: its session, id, the session's id and the prompt
/// header its content was given.
#[derive(Clone)]
struct Q {
    session: String,
    id: String,
    session_id: String,
    header: String,
}

impl Q {
    fn identity(&self) -> String {
        format!("{}/{}", self.session_id, self.id)
    }
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env {
            _records: fx::Records::new(),
            _tmp: tmp,
            root,
            calls: std::cell::Cell::new(0),
        }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn run_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.args(args);
        let output = cmd.output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(
            out.code, 0,
            "expected success from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    fn init(&self, name: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    fn escalate(&self, name: &str, question: &str, recipient: &str, extra: &[&str]) -> Out {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let mut args = vec![
            "decisions",
            "record",
            name,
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
        ];
        for e in extra {
            args.extend_from_slice(&["--subject", e]);
        }
        args.extend_from_slice(&["--by", "session"]);
        let out = self.run(&args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        out
    }

    /// Raise `question` in `name` to `recipient` with the content the
    /// accepted fixture shows stored for it, so a person can answer it.
    fn raise(&self, name: &str, question: &str, recipient: &str) -> Q {
        let lines = fx::lines("accepted");
        let (shown, labels) = fx::shown(&lines, 1);
        let content = fx::content(&shown, &labels);
        let packet = format!("packet={}", fx::packet(&content));
        let label = format!("label=label of {question}");
        let out = self
            .escalate(name, question, recipient, &[&packet, &label])
            .json();
        let id = out["id"].as_str().unwrap().to_string();
        let file = self.root.join(format!("content-{name}-{id}"));
        std::fs::write(&file, &content).unwrap();
        let written = self
            .ok(&[
                "decisions",
                "content",
                "write",
                name,
                &id,
                "--file",
                file.to_str().unwrap(),
            ])
            .json();
        Q {
            session: name.to_string(),
            id,
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
            header: written["prompt_header"].as_str().unwrap().to_string(),
        }
    }

    /// An escalation with an untyped legacy recipient.
    fn raise_legacy(&self, name: &str, question: &str, recipient: &str) -> Q {
        let out = self.escalate(name, question, recipient, &[]).json();
        Q {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
            header: String::new(),
        }
    }

    fn answer(&self, q: &Q, in_session: &str, extra: &[&str]) -> String {
        let mut args = vec!["decisions", "answer", &q.session, &q.id, "--in", in_session];
        args.extend_from_slice(extra);
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    fn say(&self, q: &Q, in_session: &str, text: &str) -> String {
        self.answer(q, in_session, &["--text", text, "--by", "session"])
    }

    fn withdraw(&self, q: &Q, in_session: &str, reason: &str) -> String {
        self.answer(
            q,
            in_session,
            &[
                "--outcome",
                "withdrawn",
                "--reason",
                reason,
                "--by",
                "session",
            ],
        )
    }

    fn settle(&self, q: &Q, in_session: &str, extra: &[&str]) -> String {
        let mut args = vec![
            "--outcome",
            "settled",
            "--text",
            "settled",
            "--by",
            "session",
        ];
        args.extend_from_slice(extra);
        self.answer(q, in_session, &args)
    }

    /// `person:owner`'s answer to `q`, recorded in `in_session` from a
    /// fresh copy of the accepted fixture.
    fn person(&self, q: &Q, in_session: &str) -> String {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        let call = format!("toolu_ZQXMARKERcall{n:012}");
        let lines = fx::with_call(&fx::lines("accepted"), &call);
        let harness = fx::harness();
        fx::install(&harness, &fx::render(&lines, &harness, &[&q.header]));
        let pointer = format!("{harness}/{call}/1");
        let out = self.run_env(
            &[("CLAUDE_CODE_SESSION_ID", harness.as_str())],
            &[
                "decisions",
                "answer",
                &q.session,
                &q.id,
                "--in",
                in_session,
                "--by",
                "person:owner",
                "--prompt",
                &pointer,
            ],
        );
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        out.json()["id"].as_str().unwrap().to_string()
    }

    fn readdress(&self, q: &Q, in_session: &str, to: &str) -> String {
        self.ok(&[
            "decisions",
            "readdress",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--to",
            to,
            "--by",
            "session",
        ])
        .json()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn reverse(&self, q: &Q, in_session: &str) {
        self.ok(&[
            "decisions",
            "reverse",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--by",
            "session",
        ]);
    }

    fn identities(&self, args: &[&str]) -> Vec<String> {
        let out = self.ok(args).json();
        out["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| q["identity"].as_str().unwrap().to_string())
            .collect()
    }

    fn open_person(&self, handle: &str) -> Vec<String> {
        self.identities(&["decisions", "open", "--person", handle])
    }

    fn open_at(&self, position: &str) -> Vec<String> {
        self.identities(&["decisions", "open", "--at", position])
    }

    fn show(&self, holder: &str, id: &str) -> Value {
        self.ok(&["decisions", "show", holder, id]).json()
    }

    fn aimed(&self, holder: &str, q: &Q, id: &str) -> PathBuf {
        self.sessions()
            .join(holder)
            .join("ctx/koto/aimed")
            .join(&q.session_id)
            .join(id)
    }

    /// Every file under the sessions directory with its bytes, lock files
    /// aside, and every FIFO and symlink by name.
    fn snapshot_all(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                if meta.is_dir() {
                    walk(&path, base, out);
                } else if path.to_string_lossy().ends_with(".lock") {
                } else if meta.is_file() {
                    out.insert(rel, std::fs::read(&path).unwrap());
                } else {
                    out.insert(rel, b"(not a regular file)".to_vec());
                }
            }
        }
        let mut out = BTreeMap::new();
        let dir = self.sessions();
        walk(&dir, &dir, &mut out);
        out
    }

    /// The crate read of `session`, which must not be missing.
    fn read(&self, session: &str) -> (Vec<String>, Vec<sq::Question>, Vec<PathBuf>) {
        match sq::read(&self.sessions(), session) {
            QuestionsRead::Read {
                run,
                questions,
                files_read,
            } => (run, questions, files_read),
            QuestionsRead::Missing { reason } => panic!("missing: {}", reason.as_str()),
        }
    }
}

fn chain(env: &Env) {
    env.init("director", &[]);
    env.init("manager", &["--dispatched-by", "director"]);
    env.init("worker", &["--dispatched-by", "manager"]);
    env.init("other-lead", &[]);
    env.init("other-worker", &["--dispatched-by", "other-lead"]);
}

/// A recipient as koto prints it.
fn recipient_json(r: &Recipient) -> Value {
    match r {
        Recipient::Session(n) => json!({"typed": true, "kind": "session", "name": n}),
        Recipient::Anchor(n) => json!({"typed": true, "kind": "anchor", "name": n}),
        Recipient::Person(h) => json!({"typed": true, "kind": "person", "handle": h}),
        Recipient::Untyped(v) => json!({"typed": false, "value": v}),
    }
}

fn in_no_open_read(env: &Env, identity: &str) {
    assert!(
        !env.open_person("owner").iter().any(|i| i == identity),
        "--person owner lists {identity}"
    );
    for p in POSITIONS {
        assert!(
            !env.open_at(p).iter().any(|i| i == identity),
            "--at {p} lists {identity}"
        );
    }
}

/// `q`, as the crate read it, agrees with every koto read of it.
fn agree(env: &Env, q: &sq::Question) {
    assert_eq!(q.identity, format!("{}/{}", q.raiser.id, q.id));
    let out = env.run(&["decisions", "history", &q.identity]);
    if q.recipient.is_legacy() {
        // An untyped escalation isn't a question koto answers.
        assert_ne!(out.code, 0, "{}", out.stdout);
        assert_eq!(q.status, Status::NotOpen);
        assert!(q.history.is_empty());
        assert_eq!(q.addressee, q.recipient);
        in_no_open_read(env, &q.identity);
        return;
    }
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let h = out.json();
    assert_eq!(h["identity"], q.identity.as_str());
    assert_eq!(h["raiser"]["name"], q.raiser.name.as_str());
    assert_eq!(h["raiser"]["id"], q.raiser.id.as_str());
    assert_eq!(h["question"]["id"], q.id.as_str());
    assert_eq!(h["question"]["need"], q.need.as_str());
    assert_eq!(h["question"]["label"], json!(q.label));
    assert_eq!(h["question"]["state"], json!(q.state));
    assert_eq!(h["question"]["time"], q.time.as_str());
    assert_eq!(h["question"]["recipient"], recipient_json(&q.recipient));

    let mut addressees = vec![recipient_json(&q.recipient)];
    addressees.extend(q.history.iter().map(|p| recipient_json(&p.to)));
    assert_eq!(h["addressees"], Value::Array(addressees), "{}", q.identity);
    assert_eq!(h["addressee"], recipient_json(&q.addressee));
    let passups: Vec<(String, String)> = h["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["entry"] == "pass-up" && e["counted"] == true)
        .map(|e| {
            (
                e["session"].as_str().unwrap().to_string(),
                e["time"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let ours: Vec<(String, String)> = q
        .history
        .iter()
        .map(|p| (p.recorded_in.name.clone(), p.time.clone()))
        .collect();
    assert_eq!(ours, passups, "{}", q.identity);

    match &q.status {
        Status::Open => {
            assert_eq!(h["open"], true, "{h}");
            assert!(h["answer"].is_null(), "{h}");
            let listed = match &q.addressee {
                Recipient::Person(handle) => env.open_person(handle),
                Recipient::Session(name) => env.open_at(name),
                other => panic!("open question waits on {other:?}"),
            };
            assert!(listed.contains(&q.identity), "{} not listed", q.identity);
        }
        Status::Closed(e) => {
            assert_eq!(h["open"], false, "{h}");
            let a = &h["answer"];
            assert_eq!(a["session"], e.session.name.as_str());
            assert_eq!(a["id"], e.id.as_str());
            assert_eq!(a["time"], e.time.as_str());
            let outcome = match e.outcome {
                Outcome::Answered => "answered",
                Outcome::Settled => "settled",
                Outcome::Withdrawn => "withdrawn",
            };
            assert_eq!(a["outcome"], outcome);
            let kind = match e.decider {
                DeciderKind::Session => "session",
                DeciderKind::Person => "person",
            };
            assert_eq!(a["decider"]["kind"], kind);
            let reading = e.reading.map(|r| match r {
                Reading::Verified => "verified",
                Reading::Remote => "a remote session's answer",
            });
            assert_eq!(a["reading"], json!(reading));
            assert_eq!(env.show(&e.session.name, &e.id)["governs"], true);
            in_no_open_read(env, &q.identity);
        }
        Status::NotOpen => {
            assert_eq!(h["open"], false, "{h}");
            assert!(h["answer"].is_null(), "{h}");
            in_no_open_read(env, &q.identity);
        }
    }
}

const WORDS: [&str; 7] = [
    "symlink",
    "not_regular",
    "too_large",
    "unreadable",
    "malformed",
    "inconsistent",
    "unlistable",
];

/// What the read reported as unreadable or missing is a fixed word with no
/// path and none of the bytes of the file it couldn't use.
fn fixed_word(env: &Env, reason: Reason, reported: &str, content: &[u8]) {
    assert!(WORDS.contains(&reason.as_str()), "{}", reason.as_str());
    let root = env.root.to_string_lossy();
    assert!(!reported.contains(root.as_ref()), "a path: {reported}");
    assert!(!reported.contains('/'), "a path: {reported}");
    let content = String::from_utf8_lossy(content);
    assert!(
        content.is_empty() || !reported.contains(content.as_ref()),
        "file content: {reported}"
    );
}

fn find<'a>(qs: &'a [sq::Question], q: &Q) -> &'a sq::Question {
    qs.iter()
        .find(|x| x.identity == q.identity())
        .unwrap_or_else(|| panic!("the read has no {}", q.identity()))
}

/// The worker's questions: one of each kind the read must agree on.
struct Store {
    raised: Q,
    up_once: Q,
    up_twice: Q,
    answered: Q,
    settled: Q,
    withdrawn: Q,
    person: Q,
    legacy: Q,
    reversed: Q,
}

fn store(env: &Env) -> Store {
    chain(env);
    let raised = env.raise("worker", "raised", "session:manager");
    let up_once = env.raise("worker", "up-once", "session:manager");
    env.readdress(&up_once, "manager", "session:director");
    let up_twice = env.raise("worker", "up-twice", "session:manager");
    env.readdress(&up_twice, "manager", "session:director");
    env.readdress(&up_twice, "director", "person:owner");
    let answered = env.raise("worker", "answered", "session:manager");
    env.say(&answered, "manager", "yes");
    let settled = env.raise("worker", "settled", "session:manager");
    env.settle(&settled, "worker", &["--evidence", "event:worker:1"]);
    let withdrawn = env.raise("worker", "withdrawn", "session:manager");
    env.withdraw(&withdrawn, "worker", "no longer needed");
    let person = env.raise("worker", "person", "person:owner");
    env.person(&person, "other-lead");
    let legacy = env.raise_legacy("worker", "legacy", "manager");
    let reversed = env.raise("worker", "reversed", "session:manager");
    env.reverse(&reversed, "manager");
    Store {
        raised,
        up_once,
        up_twice,
        answered,
        settled,
        withdrawn,
        person,
        legacy,
        reversed,
    }
}

#[test]
fn every_question_a_session_raised_agrees_with_koto() {
    let env = Env::new();
    let s = store(&env);
    let (run, qs, _) = env.read("worker");
    assert_eq!(run, vec!["worker".to_string()]);

    let mut want: Vec<String> = [
        &s.raised,
        &s.up_once,
        &s.up_twice,
        &s.answered,
        &s.settled,
        &s.withdrawn,
        &s.person,
        &s.legacy,
        &s.reversed,
    ]
    .iter()
    .map(|q| q.identity())
    .collect();
    want.sort();
    let mut got: Vec<String> = qs.iter().map(|q| q.identity.clone()).collect();
    got.sort();
    assert_eq!(got, want);
    for q in &qs {
        assert_eq!(q.relation, Relation::Raised);
        assert!(q.unreadable.is_empty(), "{:?}", q.unreadable);
        agree(&env, q);
    }

    // The cases are what they say they are.
    assert_eq!(find(&qs, &s.raised).status, Status::Open);
    assert_eq!(find(&qs, &s.up_once).history.len(), 1);
    assert_eq!(
        find(&qs, &s.up_once).addressee,
        Recipient::Session("director".into())
    );
    assert_eq!(find(&qs, &s.up_twice).history.len(), 2);
    assert_eq!(
        find(&qs, &s.up_twice).addressee,
        Recipient::Person("owner".into())
    );
    assert_eq!(
        find(&qs, &s.up_twice).history[1].recorded_in.name,
        "director"
    );
    let outcome = |q: &Q| match &find(&qs, q).status {
        Status::Closed(e) => (e.outcome, e.decider, e.session.name.clone()),
        other => panic!("{} is {other:?}", q.identity()),
    };
    assert_eq!(
        outcome(&s.answered),
        (Outcome::Answered, DeciderKind::Session, "manager".into())
    );
    assert_eq!(
        outcome(&s.settled),
        (Outcome::Settled, DeciderKind::Session, "worker".into())
    );
    assert_eq!(
        outcome(&s.withdrawn),
        (Outcome::Withdrawn, DeciderKind::Session, "worker".into())
    );
    assert_eq!(
        outcome(&s.person),
        (Outcome::Answered, DeciderKind::Person, "other-lead".into())
    );
    assert!(find(&qs, &s.legacy).recipient.is_legacy());
    assert_eq!(find(&qs, &s.reversed).status, Status::NotOpen);
}

#[test]
fn a_session_that_passed_questions_up_reads_them() {
    let env = Env::new();
    let s = store(&env);

    let (_, qs, _) = env.read("director");
    let ids: Vec<&str> = qs.iter().map(|q| q.identity.as_str()).collect();
    assert_eq!(ids, vec![s.up_twice.identity().as_str()]);
    assert_eq!(qs[0].relation, Relation::PassedUp);
    agree(&env, &qs[0]);

    let (_, qs, _) = env.read("manager");
    let mut ids: Vec<String> = qs.iter().map(|q| q.identity.clone()).collect();
    ids.sort();
    let mut want = vec![s.up_once.identity(), s.up_twice.identity()];
    want.sort();
    assert_eq!(ids, want);
    for q in &qs {
        assert_eq!(q.relation, Relation::PassedUp);
        agree(&env, q);
    }
}

#[test]
fn the_read_opens_no_file_of_an_unrelated_session() {
    let env = Env::new();
    let s = store(&env);
    let (_, before, files_before) = env.read("worker");

    // Forty unrelated sessions, each with a question and an answer of its
    // own, none aimed at the worker's.
    for n in 0..40 {
        let lead = format!("lead-{n:02}");
        let sub = format!("sub-{n:02}");
        env.init(&lead, &[]);
        env.init(&sub, &["--dispatched-by", &lead]);
        let q = env.raise(&sub, "unrelated", &format!("session:{lead}"));
        env.say(&q, &lead, "fine");
    }

    let (_, after, files_after) = env.read("worker");
    assert_eq!(before, after);
    assert_eq!(files_before, files_after);
    let holders = ["worker", "manager", "director", "other-lead"];
    for f in &files_after {
        let rel = f.strip_prefix(env.sessions()).unwrap_or(f);
        let first = rel.components().next().unwrap().as_os_str();
        assert!(
            holders.iter().any(|h| first == *h),
            "read a file outside the question's sessions: {}",
            rel.display()
        );
    }
    // The aimed records at the worker's questions were read.
    let manager_area = env
        .sessions()
        .join("manager/ctx/koto/aimed")
        .join(&s.answered.session_id);
    assert!(files_after.iter().any(|f| f.starts_with(&manager_area)));
}

#[test]
fn the_read_writes_nothing() {
    let env = Env::new();
    store(&env);
    let all0 = env.snapshot_all();
    for p in POSITIONS {
        env.read(p);
    }
    assert_eq!(env.snapshot_all(), all0);
}

#[test]
fn a_symlinked_aimed_entry_is_unreadable_and_counts_for_nothing() {
    let env = Env::new();
    chain(&env);
    let q = env.raise("worker", "q1", "session:manager");
    let answer = env.say(&q, "manager", "yes");
    let path = env.aimed("manager", &q, &answer);
    let elsewhere = env.root.join("moved-answer");
    std::fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

    let (_, qs, files) = env.read("worker");
    assert_eq!(qs.len(), 1);
    let got = &qs[0];
    assert_eq!(
        got.unreadable,
        vec![sq::Unreadable {
            session: "manager".into(),
            id: Some(answer.clone()),
            reason: Reason::Symlink,
        }]
    );
    assert!(!files.contains(&elsewhere));
    fixed_word(
        &env,
        got.unreadable[0].reason,
        &format!("{:?}", got.unreadable),
        &std::fs::read(&elsewhere).unwrap(),
    );
    agree(&env, got);
}

#[test]
fn a_fifo_aimed_entry_does_not_block_the_read() {
    let env = Env::new();
    chain(&env);
    let q = env.raise("worker", "q1", "session:manager");
    let answer = env.say(&q, "manager", "yes");
    let path = env.aimed("manager", &q, &answer);
    std::fs::remove_file(&path).unwrap();
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: mkfifo on a NUL-terminated path we own.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);

    let sessions = env.sessions();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(sq::read(&sessions, "worker"));
    });
    let read = match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(read) => read,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("the read blocked on a FIFO"),
        Err(e) => panic!("the read panicked: {e}"),
    };
    let QuestionsRead::Read { questions, .. } = read else {
        panic!("missing: {read:?}")
    };
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].unreadable.len(), 1);
    assert_eq!(questions[0].unreadable[0].reason, Reason::NotRegular);
    fixed_word(
        &env,
        questions[0].unreadable[0].reason,
        &format!("{:?}", questions[0].unreadable),
        b"",
    );
    agree(&env, &questions[0]);
}

/// The words a caller prints are a contract: each reason has exactly this
/// word, with no path or content. The reasons the read returns are pinned
/// by the symlink, FIFO and missing cases above.
#[test]
fn reasons_are_fixed_words() {
    let words: Vec<&str> = [
        Reason::Symlink,
        Reason::NotRegular,
        Reason::TooLarge,
        Reason::Unreadable,
        Reason::Malformed,
        Reason::Inconsistent,
        Reason::Unlistable,
    ]
    .iter()
    .map(|r| r.as_str())
    .collect();
    assert_eq!(words, WORDS);
}

#[test]
fn a_session_dir_that_cannot_be_stated_makes_the_read_missing() {
    use std::os::unix::fs::PermissionsExt;
    // Root stats through any mode, so the case can't be set up as root.
    // SAFETY: geteuid takes no arguments and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let env = Env::new();
    chain(&env);
    env.raise("worker", "q1", "session:manager");
    let other = env.sessions().join("other-lead");
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o000)).unwrap();
    let read = sq::read(&env.sessions(), "worker");
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
    if let QuestionsRead::Missing { reason } = &read {
        fixed_word(&env, *reason, &format!("{read:?}"), b"");
    }
    assert_eq!(
        read,
        QuestionsRead::Missing {
            reason: Reason::Unlistable
        }
    );
}
