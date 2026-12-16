//! Integration tests for a person's `answer` given as a reply they typed in
//! the session (`--typed`), checked against the harness's record of the
//! turn.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory, writes a harness
//! record holding the typed turn under the account home's
//! `.claude/projects/` (as `support/prompt_fixture.rs` does for prompt
//! records), and runs the answer with `CLAUDE_CODE_SESSION_ID` naming that
//! harness session. Each refusal asserts the exit code, that the answering
//! session holds no new entry, and the check or field named.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::path::{Path, PathBuf};

use assert_fs::TempDir;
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

const RAISER: &str = "raiser";
const ANSWERER: &str = "answerer";

const QUESTION: &str = "Defer part 3 of the plan?";
const LABELS: [&str; 2] = ["Defer it", "Keep it"];

struct Env {
    _records: fx::Records,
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

    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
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
        let env = Env {
            _records: fx::Records::new(),
            _tmp: tmp,
            root,
        };
        env.init(RAISER);
        env.init(ANSWERER);
        env
    }

    fn run_h(&self, harness: Option<&str>, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        if let Some(h) = harness {
            cmd.env("CLAUDE_CODE_SESSION_ID", h);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        cmd.args(args);
        let output = cmd.output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run_h(None, args);
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    fn init(&self, name: &str) {
        let template = self.root.join("work.md");
        self.ok(&["init", name, "--template", template.to_str().unwrap()]);
    }

    /// Raise a question to `person:owner` with stored content.
    fn raise(&self) -> String {
        self.raise_to("person:owner")
    }

    /// Raise a question to `recipient` with stored content.
    fn raise_to(&self, recipient: &str) -> String {
        let recipient = format!("recipient={recipient}");
        let labels: Vec<String> = LABELS.iter().map(|l| l.to_string()).collect();
        let content = fx::content(QUESTION, &labels);
        let packet = format!("packet={}", fx::packet(&content));
        let id = self
            .ok(&[
                "decisions",
                "record",
                RAISER,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=part-3",
                "--subject",
                "text=defer part 3?",
                "--subject",
                &recipient,
                "--subject",
                &packet,
                "--by",
                "session",
            ])
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let file = self.root.join(format!("content-{id}"));
        std::fs::write(&file, &content).unwrap();
        self.ok(&[
            "decisions",
            "content",
            "write",
            RAISER,
            &id,
            "--file",
            file.to_str().unwrap(),
        ]);
        id
    }

    /// Answer question `id` from turn `turn` with `extra` flags.
    fn answer(&self, id: &str, by: &str, turn: &str, digest: &str, extra: &[&str]) -> Out {
        let typed = format!("{}/{turn}", fx::harness());
        let mut args = vec![
            "decisions",
            "answer",
            RAISER,
            id,
            "--in",
            ANSWERER,
            "--by",
            by,
            "--typed",
            &typed,
            "--digest",
            digest,
        ];
        args.extend_from_slice(extra);
        self.run_h(Some(fx::harness().as_str()), &args)
    }

    fn entries(&self) -> usize {
        fn count(p: &Path) -> usize {
            match std::fs::read_dir(p) {
                Ok(rd) => rd
                    .flatten()
                    .map(|e| {
                        if e.path().is_dir() {
                            count(&e.path())
                        } else {
                            1
                        }
                    })
                    .sum(),
                Err(_) => 0,
            }
        }
        let ctx = self.root.join("sessions").join(ANSWERER).join("ctx/koto");
        count(&ctx.join("aimed")) + count(&ctx.join("decisions"))
    }

    fn open_to_owner(&self) -> usize {
        self.ok(&["decisions", "open", "--person", "owner"]).json()["questions"]
            .as_array()
            .unwrap()
            .len()
    }
}

fn digest(text: &str) -> String {
    fx::packet(text.as_bytes())
}

/// A user entry of turn `pid` at turn index `index`, labelled `labels`.
fn turn(pid: &str, index: u64, text: &str, labels: Value) -> Value {
    let mut e = json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "promptId": pid,
        "turnPromptId": pid,
        "turnPosition": {"promptIndex": index, "turnIndex": index},
        "timestamp": fx::now(),
        "message": {"role": "user", "content": text},
    });
    for (k, v) in labels.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn typed_labels() -> Value {
    json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed"})
}

/// Write the record: the session's opening turn, then `later`.
fn install(later: &[Value]) {
    let mut text = format!("{}\n", turn("P1", 1, "the brief", typed_labels()));
    for l in later {
        text.push_str(&format!("{l}\n"));
    }
    fx::install(&fx::harness(), &text);
}

fn refused(env: &Env, out: &Out, before: usize, needle: &str) {
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), before, "a refusal wrote an entry");
    let message = out.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains(needle), "expected {needle}: {message}");
}

const REPLY: &str = "yes, defer it; keep the issue open naming part 3";

#[test]
fn an_option_picked_in_a_typed_reply_is_the_owners_answer() {
    let env = Env::new();
    let id = env.raise();
    assert_eq!(env.open_to_owner(), 1);
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let d = &out.json()["decision"];
    assert_eq!(d["subject"]["text"], "Defer it");
    assert_eq!(d["prompt"]["call"], "P2");
    assert_eq!(d["prompt"]["mark"]["value"], "verified");
    assert_eq!(d["prompt"]["typed"]["text"], REPLY);
    assert_eq!(d["prompt"]["typed"]["digest"], digest(REPLY));
    assert_eq!(d["decider"]["handle"]["value"], "owner");

    let answer = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &answer]).json();
    assert_eq!(shown["reading"], "verified");
    assert_eq!(env.open_to_owner(), 0, "the owner's answer closes it");
}

#[test]
fn the_owners_own_words_are_recorded_as_typed() {
    let env = Env::new();
    let id = env.raise();
    let typed = "  defer part 3,\n  but keep the issue open  ";
    install(&[turn("P2", 2, typed, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(typed),
        &["--words", "defer part 3, but keep the issue open"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let d = &out.json()["decision"];
    assert_eq!(d["subject"]["text"], typed.trim());
    assert_eq!(d["prompt"]["typed"]["text"], typed);
    assert_eq!(env.open_to_owner(), 0);
}

#[test]
fn part_of_the_typed_words_is_refused() {
    // "defer part 3" sits inside "don't defer part 3" and means the
    // opposite: only the whole typed text is the owner's words.
    let env = Env::new();
    let id = env.raise();
    let typed = "don't defer part 3";
    install(&[turn("P2", 2, typed, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(typed),
        &["--words", "defer part 3"],
    );
    refused(&env, &out, 0, "'words' check");
    assert_eq!(env.open_to_owner(), 1);
}

#[test]
fn words_the_turn_does_not_hash_to_are_refused() {
    let env = Env::new();
    let id = env.raise();
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest("keep part 3"),
        &["--words", "keep part 3"],
    );
    refused(&env, &out, 0, "'digest' check");
}

#[test]
fn an_option_the_question_lacks_is_refused() {
    let env = Env::new();
    let id = env.raise();
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Something else"],
    );
    refused(&env, &out, 0, "'option' check");
}

#[test]
fn a_turn_no_person_typed_is_refused() {
    for labels in [
        json!({"turnOrigin": "task_notification", "origin": {"kind": "task-notification"}, "promptSource": "system"}),
        json!({"turnOrigin": "scheduled", "origin": {"kind": "scheduled"}}),
        json!({"turnOrigin": "peer", "origin": {"kind": "peer"}}),
    ] {
        let env = Env::new();
        let id = env.raise();
        install(&[turn("P2", 2, REPLY, labels.clone())]);
        let out = env.answer(
            &id,
            "person:owner",
            "P2",
            &digest(REPLY),
            &["--option", "Defer it"],
        );
        refused(&env, &out, 0, "'typed' check");
    }
}

#[test]
fn the_opening_turn_is_refused() {
    let env = Env::new();
    let id = env.raise();
    fx::install(
        &fx::harness(),
        &format!("{}\n", turn("P1", 1, REPLY, typed_labels())),
    );
    let out = env.answer(
        &id,
        "person:owner",
        "P1",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "'opening' check");
}

#[test]
fn a_session_answer_never_carries_a_typed_turn() {
    let env = Env::new();
    let id = env.raise();
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "session",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "--typed is a person's typed-turn evidence");
}

#[test]
fn a_closed_question_is_refused() {
    let env = Env::new();
    let id = env.raise();
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let first = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(first.code, 0, "{}", first.all());
    let again = "actually, keep it";
    install(&[turn("P3", 3, again, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P3",
        &digest(again),
        &["--option", "Keep it"],
    );
    refused(&env, &out, 1, "is already closed");
}

#[test]
fn a_withdrawn_question_is_refused() {
    let env = Env::new();
    let id = env.raise();
    env.ok(&[
        "decisions",
        "answer",
        RAISER,
        &id,
        "--in",
        RAISER,
        "--outcome",
        "withdrawn",
        "--by",
        "session",
        "--reason",
        "no longer needed",
    ]);
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "is already closed");
}

#[test]
fn a_question_passed_to_someone_else_is_refused() {
    let env = Env::new();
    let id = env.raise_to("session:answerer");
    install(&[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "doesn't wait on person:owner");
    {
        let to = "person:dana";
        let env = Env::new();
        let id = env.raise();
        env.ok(&[
            "decisions",
            "readdress",
            RAISER,
            &id,
            "--in",
            RAISER,
            "--to",
            to,
            "--by",
            "session",
        ]);
        install(&[turn("P2", 2, REPLY, typed_labels())]);
        let out = env.answer(
            &id,
            "person:owner",
            "P2",
            &digest(REPLY),
            &["--option", "Defer it"],
        );
        refused(&env, &out, 0, "doesn't wait on person:owner");
    }
}
