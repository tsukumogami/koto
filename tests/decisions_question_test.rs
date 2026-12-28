//! Integration tests for questions under the local backend: the typed
//! recipient on `escalate`, `koto decisions answer`, `koto decisions open
//! --person` and the `questions` array on `koto next`.
//!
//! Every test runs the real binary with `HOME` and `KOTO_SESSIONS_BASE`
//! pointed into its own temporary directory, and with every variable koto
//! reads an identity from removed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::{json, Value};

/// Variables koto reads an identity, a run mode or an authority from.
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

/// The content a person answers `question` from: its context, problem,
/// the question and two options, each with a reason.
fn shaped_content(question: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "context": "c",
        "problem": "p",
        "question": question,
        "options": [
            {"label": "a", "description": "d", "reason": "r"},
            {"label": "b", "description": "d", "reason": "r"},
        ],
    }))
    .unwrap()
}

/// The `sha256:<hex>` a packet subject names for `bytes`.
fn packet_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

struct Env {
    _tmp: TempDir,
    root: PathBuf,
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

/// A recorded escalation: its session, id and the session's id.
#[derive(Clone)]
struct Rec {
    session: String,
    id: String,
    session_id: String,
}

impl Rec {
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
        Env { _tmp: tmp, root }
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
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
        let output = cmd.args(args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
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

    /// Record an undecided attempt in `name`; the `--basis` naming it.
    fn attempt(&self, name: &str) -> String {
        let out = self.ok(&[
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide it",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ]);
        format!("{name}:{}", out.json()["id"].as_str().unwrap())
    }

    /// Raise an untyped `question` in `name` to `recipient`. A question to
    /// a person cites an undecided attempt recorded first and carries the
    /// shaped content a person answers from, written after the raise.
    fn escalate(&self, name: &str, question: &str, recipient: &str) -> Rec {
        let to_person = recipient.starts_with("person:");
        let basis = to_person.then(|| self.attempt(name));
        let content = shaped_content(question);
        let packet = format!("packet={}", packet_of(&content));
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
            "--by",
            "session",
        ];
        if let Some(basis) = &basis {
            args.extend_from_slice(&["--subject", &packet, "--basis", basis]);
        }
        let out = self.ok(&args).json();
        let rec = Rec {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        };
        if to_person {
            let file = self.root.join(format!("content-{name}-{}", rec.id));
            std::fs::write(&file, &content).unwrap();
            self.ok(&[
                "decisions",
                "content",
                "write",
                name,
                &rec.id,
                "--file",
                file.to_str().unwrap(),
            ]);
        }
        rec
    }

    fn answer_run(&self, q: &Rec, in_session: &str, text: &str, by: &str) -> Out {
        self.run(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--text",
            text,
            "--by",
            by,
        ])
    }

    /// Answer `q` from `in_session`; returns the answer's id.
    fn answer(&self, q: &Rec, in_session: &str, text: &str) -> String {
        let out = self.answer_run(q, in_session, text, "session");
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        out.json()["id"].as_str().unwrap().to_string()
    }

    fn open(&self, person: &str) -> Vec<Value> {
        let out = self.ok(&["decisions", "open", "--person", person]).json();
        out["questions"].as_array().unwrap().clone()
    }

    fn open_at(&self, at: &str) -> Vec<Value> {
        let out = self.ok(&["decisions", "open", "--at", at]).json();
        out["questions"].as_array().unwrap().clone()
    }

    /// `koto next <name> --no-cleanup`, so a terminal session stays.
    fn next(&self, name: &str) -> Value {
        self.ok(&["next", name, "--no-cleanup"]).json()
    }

    /// Every file under a session's directory with its bytes, lock files
    /// aside.
    fn snapshot(&self, name: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else if !path.to_string_lossy().ends_with(".lock") {
                    out.insert(
                        path.strip_prefix(base).unwrap().to_path_buf(),
                        std::fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        let dir = self.sessions().join(name);
        walk(&dir, &dir, &mut out);
        out
    }

    fn aimed_files(&self, name: &str, target_id: &str) -> Vec<String> {
        let dir = self
            .sessions()
            .join(name)
            .join("ctx/koto/aimed")
            .join(target_id);
        match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn questions(next: &Value) -> Vec<Value> {
    next.get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn names(qs: &[Value]) -> Vec<&str> {
    qs.iter().map(|q| q["question"].as_str().unwrap()).collect()
}

#[test]
fn a_typed_recipient_reads_back_as_its_kind_and_name() {
    let env = Env::new();
    env.init("a", &[]);
    let person = env.escalate("a", "q1", "person:owner");
    let session = env.escalate("a", "q2", "session:coord");
    let anchor = env.escalate("a", "q3", "anchor:boss");
    let untyped = env.escalate("a", "q4", "coord");

    let show = |r: &Rec| env.ok(&["decisions", "show", "a", &r.id]).json()["recipient"].clone();
    assert_eq!(
        show(&person),
        serde_json::json!({"typed": true, "kind": "person", "handle": "owner"})
    );
    assert_eq!(
        show(&session),
        serde_json::json!({"typed": true, "kind": "session", "name": "coord"})
    );
    assert_eq!(
        show(&anchor),
        serde_json::json!({"typed": true, "kind": "anchor", "name": "boss"})
    );
    assert_eq!(
        show(&untyped),
        serde_json::json!({"typed": false, "value": "coord"})
    );

    // The untyped one lists with the value it was stored with.
    let listing = env.ok(&["decisions", "list", "a", "--format", "v1"]).json();
    let entry = listing["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == untyped.id.as_str())
        .unwrap()
        .clone();
    assert_eq!(entry["decision"]["subject"]["recipient"], "coord");
    assert_eq!(entry["recipient"]["typed"], false);

    // Only the person's question is open for that person.
    assert_eq!(names(&env.open("owner")), vec!["q1"]);
    assert!(env.open("coord").is_empty());

    // A typed prefix with a name koto doesn't accept is refused.
    let out = env.run(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=q5",
        "--subject",
        "text=t",
        "--subject",
        "recipient=session:not a name",
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["field"], "subject.recipient");
}

#[test]
fn a_question_is_open_answered_elsewhere_and_reported_until_cited() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");

    let open = env.open_at("b");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["identity"], q.identity().as_str());
    assert_eq!(open[0]["session"], "a");
    assert_eq!(open[0]["question"], "q1");
    assert_eq!(open[0]["recipient"]["kind"], "session");
    assert_eq!(open[0]["recipient"]["name"], "b");
    assert!(env.open("someone-else").is_empty());

    let before = env.snapshot("a");
    let out = env.answer_run(&q, "b", "SQLite", "session");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let answer = out.json();
    let decision = &answer["decision"];
    assert_eq!(decision["kind"], "answer");
    assert_eq!(decision["outcome"], "answered");
    assert_eq!(decision["target"]["id"], q.session_id.as_str());
    assert_eq!(decision["target"]["decision"], q.id.as_str());
    assert_eq!(decision["subject"]["text"], "SQLite");
    assert_eq!(decision["decider"]["kind"], "session");
    assert!(decision["authority"]["run_mode"].is_object());
    let answer_id = answer["id"].as_str().unwrap().to_string();
    assert_eq!(env.aimed_files("b", &q.session_id), vec![answer_id.clone()]);
    assert_eq!(env.snapshot("a"), before, "the asker's session changed");

    assert!(env.open_at("b").is_empty());

    let listing = env.ok(&["decisions", "list", "b", "--format", "v1"]).json();
    let listed = &listing["decisions"].as_array().unwrap()[0];
    assert_eq!(listed["status"], "in-effect");
    assert_eq!(listed["decision"]["kind"], "answer");

    let reported = questions(&env.next("a"));
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert_eq!(reported[0]["identity"], q.identity().as_str());
    assert_eq!(reported[0]["state"], "answered");
    assert_eq!(reported[0]["answer"]["text"], "SQLite");
    assert_eq!(reported[0]["answer"]["session"], "b");
    assert_eq!(reported[0]["answer"]["decider"]["kind"], "session");
    assert_eq!(questions(&env.next("a")), reported, "a repeat differs");

    // Ended: the terminal response carries the same array, and a tick
    // that only reports writes nothing in either session.
    let ended = env.ok(&["next", "a", "--with-data", r#"{"go":"go"}"#, "--no-cleanup"]);
    assert_eq!(questions(&ended.json()), reported);
    let (a0, b0) = (env.snapshot("a"), env.snapshot("b"));
    assert_eq!(questions(&env.next("a")), reported);
    assert_eq!(env.snapshot("a"), a0);
    assert_eq!(env.snapshot("b"), b0);

    // A decision that doesn't cite the answer leaves the report; one that
    // does ends it.
    env.ok(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=unrelated",
        "--by",
        "session",
    ]);
    assert_eq!(questions(&env.next("a")), reported);
    let basis = format!("b:{answer_id}");
    env.ok(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=use SQLite",
        "--by",
        "session",
        "--basis",
        &basis,
    ]);
    assert!(env.next("a").get("questions").is_none());
}

#[test]
fn an_answer_closes_only_its_own_question() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q1 = env.escalate("a", "q1", "session:b");
    let _q2 = env.escalate("a", "q2", "person:owner");
    let _q3 = env.escalate("a", "q3", "person:someone-else");
    let answer_id = env.answer(&q1, "b", "yes to q1");

    assert_eq!(names(&env.open("owner")), vec!["q2"]);
    assert_eq!(names(&env.open("someone-else")), vec!["q3"]);
    let reported = questions(&env.next("a"));
    assert_eq!(names(&reported), vec!["q1"]);
    assert_eq!(reported[0]["answer"]["text"], "yes to q1");

    let basis = format!("b:{answer_id}");
    env.ok(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=q1 settled",
        "--by",
        "session",
        "--basis",
        &basis,
    ]);
    assert_eq!(names(&env.open("owner")), vec!["q2"]);
    assert!(env.next("a").get("questions").is_none());
}

#[test]
fn an_answer_is_refused_and_writes_nothing_when_its_target_is_wrong() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    env.init("c", &[]);
    let q = env.escalate("a", "q1", "person:owner");
    let judgment = env
        .ok(&[
            "decisions",
            "record",
            "a",
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=x",
            "--by",
            "session",
        ])
        .json();
    // A decision id that exists only in another session: `c` holds four
    // decisions (the person's question cites an attempt recorded before
    // it), `a` three.
    env.escalate("c", "qc1", "session:c");
    env.escalate("c", "qc2", "session:c");
    let elsewhere = env.escalate("c", "qc", "person:owner");
    assert_eq!(elsewhere.id, "000000000004");
    let (a0, b0) = (env.snapshot("a"), env.snapshot("b"));

    let missing = Rec {
        id: "000000000099".to_string(),
        ..q.clone()
    };
    let out = env.answer_run(&missing, "b", "x", "session");
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["code"], "decision_not_found");

    let not_escalate = Rec {
        id: judgment["id"].as_str().unwrap().to_string(),
        ..q.clone()
    };
    let out = env.answer_run(&not_escalate, "b", "x", "session");
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["code"], "invalid_decision");

    // The target pairs the question session's id with the decision id, so
    // a decision id found only in another session isn't found.
    let out = env.answer_run(
        &Rec {
            id: elsewhere.id.clone(),
            ..q.clone()
        },
        "b",
        "x",
        "session",
    );
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["code"], "decision_not_found");

    let out = env.answer_run(&q, "b", "x", "person:owner");
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert!(
        out.json()["error"]
            .as_str()
            .unwrap()
            .contains("a person's answer needs the question-prompt evidence"),
        "{}",
        out.stdout
    );

    let out = env.answer_run(&q, "a", "x", "session");
    assert_eq!(out.code, 2, "{}", out.stdout);

    let q_id = format!("id={}", q.id);
    let out = env.run(&[
        "decisions",
        "record",
        "b",
        "--kind",
        "answer",
        "--outcome",
        "answered",
        "--subject",
        "session=a",
        "--subject",
        &q_id,
        "--subject",
        "text=x",
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 2, "{}", out.stdout);

    assert_eq!(env.snapshot("a"), a0);
    assert_eq!(env.snapshot("b"), b0);
    assert_eq!(names(&env.open("owner")), vec!["q1", "qc"]);
}

#[test]
fn an_answer_is_not_reversed() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    let answer_id = env.answer(&q, "b", "yes");
    let out = env.run(&[
        "decisions",
        "reverse",
        "b",
        &answer_id,
        "--in",
        "b",
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["reason"], "reverses_answer");
    assert!(env.open_at("b").is_empty());
}

#[test]
fn the_answer_follows_the_question_id_not_the_session_name() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "old answer");

    std::fs::remove_dir_all(env.sessions().join("a")).unwrap();
    env.init("a", &[]);
    let fresh = env.escalate("a", "q1", "session:b");
    assert_ne!(fresh.session_id, q.session_id);

    assert_eq!(names(&env.open_at("b")), vec!["q1"]);
    assert_eq!(env.open_at("b")[0]["identity"], fresh.identity().as_str());
    assert!(env.next("a").get("questions").is_none());
}

#[test]
fn a_successor_gets_the_answer_to_its_predecessors_question() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "SQLite");
    env.init("s", &["--continues", "a", "--supersede"]);

    let reported = questions(&env.next("s"));
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert_eq!(reported[0]["identity"], q.identity().as_str());
    assert_eq!(reported[0]["answer"]["text"], "SQLite");
}

#[test]
fn a_session_with_no_question_carries_no_questions_key() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("b", "q1", "session:a");
    env.answer(&q, "a", "answered from a");
    // `a` holds an answer, not a question: nothing to report.
    assert!(env.next("a").get("questions").is_none());
}

/// `koto next <name> --no-cleanup` with the scan probe set: the response,
/// and whether the questions read scanned the store.
fn next_probed(env: &Env, name: &str) -> (Value, bool) {
    let out = env.run_env(
        &[(SCAN_PROBE.0, SCAN_PROBE.1)],
        &["next", name, "--no-cleanup"],
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    (out.json(), out.stderr.contains("questions: store scanned"))
}

/// The variable that has the questions read say when it scans the store.
const SCAN_PROBE: (&str, &str) = ("KOTO_TEST_QUESTIONS_SCAN_PROBE", "1");

fn cite(env: &Env, name: &str, basis: &str) {
    env.ok(&[
        "decisions",
        "record",
        name,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=cited",
        "--by",
        "session",
        "--basis",
        basis,
    ]);
}

#[test]
fn a_recreated_answering_session_reusing_an_answer_id_isnt_taken_as_cited() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q1 = env.escalate("a", "q1", "session:b");
    let q2 = env.escalate("a", "q2", "session:b");
    let first = env.answer(&q1, "b", "yes to q1");
    cite(&env, "a", &format!("b:{first}"));
    assert!(env.next("a").get("questions").is_none());

    // `b` goes, a new `b` answers q2, and its answer gets the same id.
    std::fs::remove_dir_all(env.sessions().join("b")).unwrap();
    env.init("b", &[]);
    let second = env.answer(&q2, "b", "yes to q2");
    assert_eq!(second, first, "the ids must collide for this test");

    let reported = questions(&env.next("a"));
    assert_eq!(names(&reported), vec!["q2"], "{reported:?}");
    assert_eq!(reported[0]["identity"], q2.identity().as_str());
    assert_eq!(reported[0]["answer"]["text"], "yes to q2");
    // q2 is answered, so it isn't open; the new answer closes nothing but
    // the question it targets.
    assert!(!names(&env.open_at("b")).contains(&"q2"));

    // Citing it now ends the report.
    cite(&env, "a", &format!("b:{second}"));
    assert!(env.next("a").get("questions").is_none());
}

#[test]
fn a_question_not_in_effect_isnt_answered() {
    let env = Env::new();
    env.init("coord", &[]);
    env.init("w", &["--dispatched-by", "coord"]);
    env.init("b", &[]);
    let q = env.escalate("w", "q1", "person:owner");
    let out = env.run(&[
        "decisions",
        "reverse",
        "w",
        &q.id,
        "--in",
        "coord",
        "--by",
        "session",
    ]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let (w0, b0) = (env.snapshot("w"), env.snapshot("b"));

    let out = env.answer_run(&q, "b", "too late", "session");
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["code"], "invalid_decision");
    assert!(
        out.json()["error"].as_str().unwrap().contains("reversed"),
        "{}",
        out.stdout
    );
    assert_eq!(env.snapshot("w"), w0);
    assert_eq!(env.snapshot("b"), b0);
    assert!(env.open("owner").is_empty());
}

#[test]
fn the_store_is_scanned_only_while_a_question_is_uncited() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);

    // No decision, then only an untyped escalation: no scan, no key.
    let (resp, scanned) = next_probed(&env, "a");
    assert!(!scanned && resp.get("questions").is_none());
    let legacy = env.escalate("a", "q0", "coord");
    let (resp, scanned) = next_probed(&env, "a");
    assert!(!scanned && resp.get("questions").is_none());
    // An untyped escalation isn't a question this version answers.
    let out = env.answer_run(&legacy, "b", "x", "session");
    assert_eq!(out.code, 2, "{}", out.stdout);
    assert_eq!(out.json()["code"], "invalid_decision");

    // An open question, then an answered one: the store is scanned.
    let q = env.escalate("a", "q1", "session:b");
    let (resp, scanned) = next_probed(&env, "a");
    assert!(scanned && resp.get("questions").is_none());
    let answer_id = env.answer(&q, "b", "yes");
    let (resp, scanned) = next_probed(&env, "a");
    assert!(scanned);
    assert_eq!(names(&questions(&resp)), vec!["q1"]);

    // Once every question is cited, the store is still scanned, since a
    // later person's answer would replace the one in effect, and the
    // response carries no key.
    cite(&env, "a", &format!("b:{answer_id}"));
    let (resp, scanned) = next_probed(&env, "a");
    assert!(scanned && resp.get("questions").is_none());
}

#[test]
fn a_stray_file_beside_the_question_doesnt_stop_its_answer() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    let dir = env.sessions().join("a/ctx/koto/decisions");
    std::fs::write(dir.join(".DS_Store"), b"junk").unwrap();
    let out = env.answer_run(&q, "b", "yes", "session");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(env.open_at("b").is_empty());
}

// ---------------------------------------------------------------------
// Need fields on every read form, the scoped read's tree and `limits`
// ---------------------------------------------------------------------

/// The need file of a typed need of `kind`, with two options whose
/// meanings the kind allows, each with a reason, and the context and
/// problem a person reads.
fn need_of_kind(kind: &str) -> Value {
    let options = match kind {
        "ask" => json!([
            {"label": "yes", "meaning": "confirmed", "description": "ship it", "reason": "r"},
            {"label": "no", "meaning": "declined", "reason": "r"},
        ]),
        "action" => json!([
            {"label": "done", "meaning": "done", "reason": "r"},
            {"label": "skip", "meaning": "declined", "reason": "r"},
        ]),
        "check" => json!([
            {"label": "right", "meaning": "confirmed", "reason": "r"},
            {"label": "wrong", "meaning": "overturned", "reason": "r"},
        ]),
        "review" => json!([
            {"label": "approve", "meaning": "confirmed", "reason": "r"},
            {"label": "reject", "meaning": "declined", "reason": "r"},
        ]),
        other => panic!("no need kind {other}"),
    };
    json!({"need_kind": kind, "context": "c", "problem": "p", "options": options})
}

/// The options of a need of `kind` as the reads list them: without the
/// reason the need file gives the person.
fn listed_options(kind: &str) -> Value {
    let mut options = need_of_kind(kind)["options"].clone();
    for o in options.as_array_mut().unwrap() {
        o.as_object_mut().unwrap().remove("reason");
    }
    options
}

const NEED_KINDS: [&str; 4] = ["ask", "action", "check", "review"];

impl Env {
    /// Raise a typed need of `kind` in `name` to `recipient` through
    /// `--need-file`.
    fn raise_kind(&self, name: &str, question: &str, kind: &str, recipient: &str) -> Rec {
        let file = self.root.join(format!("need-{name}-{question}.json"));
        std::fs::write(&file, serde_json::to_vec(&need_of_kind(kind)).unwrap()).unwrap();
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let basis =
            (recipient.starts_with("person:") && kind != "action").then(|| self.attempt(name));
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
            "--need-file",
            file.to_str().unwrap(),
            "--by",
            "session",
        ];
        if let Some(basis) = &basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        let out = self.ok(&args).json();
        std::fs::remove_file(&file).unwrap();
        Rec {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        }
    }

    /// `koto decisions open --person <person> --at <at>`, the whole read.
    fn scoped(&self, person: &str, at: &str) -> Value {
        self.ok(&["decisions", "open", "--person", person, "--at", at])
            .json()
    }

    /// Rewrite the stored subject field `field` of `q` to `value`: a record
    /// the write path would refuse.
    fn plant_subject(&self, q: &Rec, field: &str, value: &str) {
        let path = self
            .sessions()
            .join(&q.session)
            .join("ctx/koto/decisions")
            .join(&q.id);
        let mut body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        body["subject"][field] = json!(value);
        std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    }
}

/// The element of `list` for `q`, by its identity.
fn by_identity<'a>(list: &'a [Value], q: &Rec) -> &'a Value {
    list.iter()
        .find(|e| e["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{} not listed in {list:?}", q.identity()))
}

/// The identities a list of items or elements carries, sorted.
fn identities(list: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = list
        .iter()
        .map(|e| e["identity"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn sorted(recs: &[&Rec]) -> Vec<String> {
    let mut out: Vec<String> = recs.iter().map(|r| r.identity()).collect();
    out.sort();
    out
}

#[test]
fn every_read_form_lists_the_need_its_recipient_kind_and_options() {
    let env = Env::new();
    env.init("lead", &[]);
    let typed: Vec<(&str, Rec)> = NEED_KINDS
        .iter()
        .map(|k| {
            (
                *k,
                env.raise_kind("lead", &format!("{k}-need"), k, "person:owner"),
            )
        })
        .collect();
    let untyped = env.escalate("lead", "old", "person:owner");
    let owner = json!({"typed": true, "kind": "person", "handle": "owner"});

    let read = env.scoped("owner", "lead");
    let items = read["items"].as_array().unwrap().clone();
    let person = env.open("owner");
    let at = env.open_at("lead");
    assert_eq!(items.len(), 5, "{read}");
    assert_eq!(person.len(), 5);
    assert_eq!(at.len(), 5);

    for (kind, q) in &typed {
        let item = by_identity(&items, q);
        assert_eq!(item["need"], "decision", "{item}");
        assert_eq!(item["recipient"], owner, "{item}");
        assert_eq!(item["need_kind"], *kind, "{item}");
        assert_eq!(item["options"], listed_options(kind), "{item}");
        // The other two forms carry the same need fields for the need, and
        // the fleet item's `need` and `recipient` match the `--at` form's.
        for other in [by_identity(&person, q), by_identity(&at, q)] {
            assert_eq!(other["need_kind"], item["need_kind"], "{other}");
            assert_eq!(other["options"], item["options"], "{other}");
        }
        let at_element = by_identity(&at, q);
        assert_eq!(at_element["need"], item["need"]);
        assert_eq!(at_element["recipient"], item["recipient"]);
    }
    // The option description survives every form.
    let ask = by_identity(&items, &typed[0].1);
    assert_eq!(ask["options"][0]["description"], "ship it");

    // An untyped question reads as an ask with no options, everywhere.
    for list in [&items, &person, &at] {
        let e = by_identity(list, &untyped);
        assert_eq!(e["need_kind"], "ask", "{e}");
        assert!(e.get("options").is_none(), "{e}");
    }
    let item = by_identity(&items, &untyped);
    assert_eq!(item["need"], "decision");
    assert_eq!(item["recipient"], owner);

    // The read keeps its shape beside `limits`, empty at five needs, and
    // still takes only v1.
    let keys: Vec<&str> = read
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut keys = keys;
    keys.sort();
    assert_eq!(
        keys,
        vec!["covered", "items", "limits", "unread", "v"],
        "{read}"
    );
    assert_eq!(read["limits"], json!([]));
    let out = env.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        "lead",
        "--format",
        "text",
    ]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
}

#[test]
fn an_untyped_questions_item_keeps_every_field_it_carried_before() {
    let env = Env::new();
    env.init("lead", &[]);
    env.escalate("lead", "old", "person:owner");
    let mut item = env.scoped("owner", "lead")["items"][0].clone();
    let mut element = env.open_at("lead")[0].clone();
    // `raised_in` differs per machine and per home, so its shape is checked
    // here and the value taken out: the machine's name and a home id.
    let machine = item["machine"].clone();
    assert!(machine.is_string(), "{item}");
    for read in [&mut item, &mut element] {
        let raised_in = read.as_object_mut().unwrap().remove("raised_in").unwrap();
        let home_id = raised_in["home_id"].as_str().unwrap().to_string();
        assert!(
            home_id.len() == 32 && home_id.bytes().all(|b| b.is_ascii_hexdigit()),
            "{raised_in}"
        );
        assert_eq!(raised_in, json!({"home_id": home_id, "machine": machine}));
    }
    for volatile in ["identity", "age_seconds", "machine"] {
        item.as_object_mut().unwrap().remove(volatile);
    }
    for volatile in ["identity", "id", "time", "session"] {
        element.as_object_mut().unwrap().remove(volatile);
    }
    let owner = json!({"typed": true, "kind": "person", "handle": "owner"});
    // Recorded from the read before typed needs, volatile fields aside. The
    // only additions are the item's `need` and `recipient`, and where the
    // question was raised, on both: `raised_in`, checked above, and
    // `raised_in_this_home`.
    let mut recorded_item = json!({
        "anomalies": [], "key": null, "kind": "open", "links": [],
        "need_kind": "ask", "question": "what about old?", "raised_by": "lead",
        "raiser_ended": false, "unverified_answers": [], "waiting_on": "person:owner",
        "raised_by_now": "lead", "waiting_on_now": "person:owner",
    });
    recorded_item["need"] = json!("decision");
    recorded_item["recipient"] = owner.clone();
    recorded_item["raised_in_this_home"] = json!(true);
    assert_eq!(item, recorded_item);
    let recorded_element = json!({
        "addressee": owner, "addressees": [owner], "need": "decision",
        "need_kind": "ask", "question": "old", "recipient": owner,
        "relation": "raised", "text": "what about old?",
        "raised_in_this_home": true,
    });
    assert_eq!(element, recorded_element);
}

#[test]
fn the_scoped_read_lists_only_the_positions_tree_and_the_persons_needs() {
    let env = Env::new();
    env.init("a-top", &[]);
    env.init("a-child", &["--dispatched-by", "a-top"]);
    env.init("b-top", &[]);
    env.init("b-child", &["--dispatched-by", "b-top"]);
    let a_top = env.raise_kind("a-top", "a1", "ask", "person:owner");
    let a_child = env.raise_kind("a-child", "a2", "action", "person:owner");
    env.raise_kind("b-top", "b1", "ask", "person:owner");
    env.raise_kind("b-child", "b2", "check", "person:owner");
    // A need in the first tree waiting on someone else.
    env.raise_kind("a-child", "a3", "ask", "person:other");

    let from_top = env.scoped("owner", "a-top");
    assert_eq!(
        identities(from_top["items"].as_array().unwrap()),
        sorted(&[&a_top, &a_child]),
        "{from_top}"
    );
    let from_child = env.scoped("owner", "a-child");
    assert_eq!(
        identities(from_child["items"].as_array().unwrap()),
        sorted(&[&a_child]),
        "{from_child}"
    );
}

#[test]
fn a_run_past_twenty_open_needs_gets_one_limits_entry() {
    let env = Env::new();
    env.init("lead", &[]);
    env.init("busy", &["--dispatched-by", "lead"]);
    env.init("calm", &["--dispatched-by", "lead"]);
    env.init("peer", &[]);
    for i in 0..20 {
        let kind = NEED_KINDS[i % NEED_KINDS.len()];
        env.raise_kind("busy", &format!("n{i}"), kind, "person:owner");
    }
    env.raise_kind("calm", "c0", "ask", "person:owner");

    // At twenty no run is past the limit.
    let read = env.scoped("owner", "lead");
    assert_eq!(read["items"].as_array().unwrap().len(), 21);
    assert_eq!(read["limits"], json!([]), "{read}");

    // A twenty-first, planted since the write path refuses it: raised to a
    // session, then rewritten to wait on a person.
    let planted = env.escalate("busy", "n20", "session:peer");
    env.plant_subject(&planted, "recipient", "person:owner");
    let read = env.scoped("owner", "lead");
    assert_eq!(
        read["limits"],
        json!([{"session": "busy", "open": 21, "limit": 20}]),
        "{read}"
    );
    // The read still lists every item and refuses nothing.
    assert_eq!(read["items"].as_array().unwrap().len(), 22);
    assert!(read["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["identity"] == planted.identity().as_str()));
}

#[test]
fn a_local_store_lists_every_session_under_this_machine() {
    let env = Env::new();
    let open = |harness: &str, dispatcher: Option<&str>| {
        let mut envs = vec![("KOTO_MACHINE_NAME", "machine-b")];
        envs.extend(dispatcher.map(|d| ("KOTO_DISPATCHER_ANCHOR", d)));
        let harness = format!("--harness-session={harness}");
        let args = ["session", "anchor", "open", &harness, "--source=startup"];
        let out = env.run_env(&envs, &args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        let name = out.stdout.lines().find_map(|l| l.strip_prefix("anchor="));
        name.unwrap().to_string()
    };
    let top = open("top", None);
    let below = open("below", Some(&top));
    let log = env.sessions().join(&below);
    let log = std::fs::read_to_string(log.join(format!("koto-{below}.state.jsonl"))).unwrap();
    assert!(log.contains("machine-b"), "the log names no machine: {log}");
    let asked = env.escalate(&below, "whose", "person:owner");

    let args = ["decisions", "open", "--person", "owner", "--at", &top];
    let out = env.run_env(&[("KOTO_MACHINE_NAME", "machine-a")], &args);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let read = out.json();
    let items = read["items"].as_array().unwrap();
    assert_eq!(by_identity(items, &asked)["machine"], "machine-a", "{read}");
}
