//! `koto decisions inherit` and `koto decisions dismiss` (issue 1048): a
//! parent takes over or closes a child's open question once the child is
//! no longer deciding, and a verified person's answer to the original
//! still counts after either.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME`,
//! `KOTO_SESSIONS_BASE` and `KOTO_TEST_ACCOUNT_HOME` pointed into its own
//! temporary directory, and every variable koto reads an identity from
//! removed.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use serde_json::Value;

const CLEARED_ENV: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_TEST_DECISIONS_FAULT",
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_ID",
    "KOTO_SESSION_NAME",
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

const HARNESS_A: &str = "3f1e2a9c-0b7d-4e55-a1b2-c3d4e5f60711";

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

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "ws", "sessions", "account"] {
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
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.env("KOTO_TEST_ACCOUNT_HOME", self.root.join("account"));
        for (k, v) in envs {
            cmd.env(k, v);
        }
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

    fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_ne!(
            out.code, 0,
            "expected a refusal from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        format!("{}{}", out.stdout, out.stderr)
    }

    fn init(&self, name: &str) {
        self.init_env(&[], name);
    }

    fn init_env(&self, envs: &[(&str, &str)], name: &str) {
        let template = self.root.join("work.md");
        let args = ["init", name, "--template", template.to_str().unwrap()];
        let out = self.run_env(envs, &args);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }

    /// A child of `parent`: an anchor dispatched by it, holding `session`.
    fn child(&self, parent: &str, session: &str) {
        let by = format!("--dispatched-by={parent}");
        let opened = self.ok(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            HARNESS_A,
            "--source",
            "startup",
            &by,
        ]);
        let anchor = opened
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor: {}", opened.stdout))
            .to_string();
        self.init_env(&[("KOTO_ANCHOR", anchor.as_str())], session);
    }

    /// Raise a question in `raiser` to `recipient`, with `extra` subject
    /// pairs; its decision id.
    fn raise(&self, raiser: &str, question: &str, recipient: &str, extra: &[&str]) -> String {
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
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
        ];
        for pair in extra {
            args.push("--subject");
            args.push(pair);
        }
        args.extend_from_slice(&["--by", "session"]);
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    /// Advance `session` to its terminal state.
    fn finish(&self, session: &str) {
        self.ok(&["next", session, "--with-data", r#"{"go":"go"}"#]);
    }

    fn session_id(&self, session: &str) -> String {
        let doc = self
            .ok(&["decisions", "copies", "--in", "cp", "--json"])
            .json();
        doc["accepted"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["decider"]["name"] == session)
            .and_then(|c| c["decider"]["session_id"].as_str())
            .unwrap_or_else(|| panic!("no copy from {session}: {doc}"))
            .to_string()
    }

    fn inherit(&self, identity: &str, recorder: &str, extra: &[&str]) -> Out {
        let mut args = vec![
            "decisions",
            "inherit",
            identity,
            "--in",
            recorder,
            "--by",
            "session",
        ];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn dismiss(&self, identity: &str, recorder: &str, extra: &[&str]) -> Out {
        let mut args = vec![
            "decisions",
            "dismiss",
            identity,
            "--in",
            recorder,
            "--by",
            "session",
        ];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn history(&self, identity: &str) -> Value {
        self.ok(&["decisions", "history", identity]).json()
    }

    fn remove(&self, name: &str) {
        self.ok(&["session", "cleanup", name, "--force"]);
        assert!(
            !self.sessions().join(name).exists(),
            "{name} is still there"
        );
    }
}

/// Every regular file under `dir`, by path.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

fn ok_json(out: Out) -> Value {
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    out.json()
}

/// A parent `cp` and a child `cpw` that raised one question to it; the
/// question's identity.
fn parent_and_child(env: &Env) -> String {
    env.init("cp");
    env.child("cp", "cpw");
    let id = env.raise("cpw", "q1", "session:cp", &[]);
    format!("{}/{id}", env.session_id("cpw"))
}

/// An inherit once the child finished raises the question again in the
/// parent and closes the original with an `inherited` moot, writing nothing
/// in the child's directory. Run again, it prints the earlier result.
#[test]
fn decisions_inherit_raises_the_question_again_and_closes_the_original() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    let child_before = files(&env.sessions().join("cpw"));

    let out = ok_json(env.inherit(&identity, "cp", &[]));
    assert_eq!(out["earlier"], false, "{out}");
    let item = &out["item"];
    assert_eq!(item["kind"], "escalate", "{out}");
    assert_eq!(item["session"]["name"], "cp");
    assert_eq!(item["subject"]["adopted_from"], identity);
    assert_eq!(item["subject"]["question"], "q1");
    assert_eq!(item["subject"]["text"], "what about q1?");
    assert_eq!(item["subject"]["recipient"], "session:cp");
    let hash = item["subject"]["adopted_history"].as_str().unwrap();
    assert!(hash.starts_with("sha256:"), "{hash}");
    let moot = &out["moot"];
    assert_eq!(moot["kind"], "moot");
    assert_eq!(moot["subject"]["disposition"], "inherited");
    assert_eq!(moot["subject"]["released"], "terminal");
    assert_eq!(moot["subject"]["responsible"], "cp");
    let by = format!(
        "{}/{}",
        item["session"]["id"].as_str().unwrap(),
        item["id"].as_str().unwrap()
    );
    assert_eq!(moot["subject"]["superseded_by"], by);

    let frozen = env.ok(&[
        "context",
        "get",
        "cp",
        &format!("koto/adopted/{}", item["id"].as_str().unwrap()),
    ]);
    assert!(
        frozen.stdout.contains(&identity),
        "the adopted history names the original: {}",
        frozen.stdout
    );

    assert_eq!(
        files(&env.sessions().join("cpw")),
        child_before,
        "the child's directory changed"
    );

    let h = env.history(&identity);
    assert_eq!(h["open"], false, "{h}");
    assert_eq!(h["closed_by"]["disposition"], "inherited", "{h}");
    let adopted = env.history(out["item_identity"].as_str().unwrap());
    assert_eq!(adopted["open"], true, "{adopted}");
    assert_eq!(adopted["question"]["adopted_from"], identity);

    let again = ok_json(env.inherit(&identity, "cp", &[]));
    assert_eq!(again["earlier"], true, "{again}");
    assert_eq!(again["item"]["id"], item["id"]);
    assert_eq!(again["moot"]["id"], moot["id"]);
}

/// While the child still runs, inherit and dismiss are refused naming its
/// state, unless the owner ended it.
#[test]
fn decisions_inherit_waits_for_the_child_unless_the_owner_ended_it() {
    let env = Env::new();
    let identity = parent_and_child(&env);

    let text = env.refused(&[
        "decisions",
        "inherit",
        &identity,
        "--in",
        "cp",
        "--by",
        "session",
    ]);
    assert!(text.contains("still running at state 'work'"), "{text}");
    let text = env.refused(&[
        "decisions",
        "dismiss",
        &identity,
        "--in",
        "cp",
        "--disposition",
        "obsolete",
        "--reason",
        "gone stale",
    ]);
    assert!(text.contains("still running"), "{text}");

    let out = ok_json(env.inherit(&identity, "cp", &["--owner-ended"]));
    assert_eq!(out["moot"]["subject"]["released"], "owner-ended", "{out}");
}

/// Only the session responsible for the child acts for it.
#[test]
fn decisions_inherit_refuses_a_session_not_responsible_for_the_child() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    env.init("other");

    let text = env.refused(&[
        "decisions",
        "inherit",
        &identity,
        "--in",
        "other",
        "--by",
        "session",
    ]);
    assert!(text.contains("'cp' is responsible"), "{text}");
    let h = env.history(&identity);
    assert_eq!(h["open"], true, "nothing was written: {h}");
}

/// A dismissal needs a disposition from the closed set and a reason; it
/// closes the question, and an inherit after it is refused naming it.
#[test]
fn decisions_dismiss_closes_the_question_with_its_disposition() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");

    let text = env.refused(&[
        "decisions",
        "dismiss",
        &identity,
        "--in",
        "cp",
        "--reason",
        "x",
    ]);
    assert!(text.contains("--disposition"), "{text}");
    for bad in ["inherited", "later"] {
        let text = env.refused(&[
            "decisions",
            "dismiss",
            &identity,
            "--in",
            "cp",
            "--disposition",
            bad,
            "--reason",
            "x",
        ]);
        assert!(text.contains("disposition"), "{bad}: {text}");
    }

    let args = ["--disposition", "duplicate", "--reason", "asked twice"];
    let out = ok_json(env.dismiss(&identity, "cp", &args));
    assert_eq!(out["moot"]["subject"]["disposition"], "duplicate", "{out}");
    assert_eq!(out["moot"]["subject"]["reason"], "asked twice");
    assert_eq!(out["moot"]["subject"]["released"], "terminal");
    assert!(out.get("item").is_none(), "{out}");

    let again = ok_json(env.dismiss(&identity, "cp", &args));
    assert_eq!(again["earlier"], true, "{again}");
    assert_eq!(again["moot"]["id"], out["moot"]["id"]);

    let text = env.refused(&[
        "decisions",
        "inherit",
        &identity,
        "--in",
        "cp",
        "--by",
        "session",
    ]);
    assert!(text.contains("disposition duplicate"), "{text}");
    let h = env.history(&identity);
    assert_eq!(h["open"], false, "{h}");
}

/// Once the child is gone, inherit reads the original from its accepted
/// copy, and records the release as `gone`.
#[test]
fn decisions_inherit_reads_a_gone_child_from_its_copy() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    env.remove("cpw");

    let out = ok_json(env.inherit(&identity, "cp", &[]));
    assert_eq!(out["moot"]["subject"]["released"], "gone", "{out}");
    assert_eq!(out["item"]["subject"]["adopted_from"], identity);
    assert_eq!(out["item"]["subject"]["question"], "q1");
}

/// A plain moot carries no disposition, so it stays what it was.
#[test]
fn decisions_lifecycle_plain_moot_writes_no_disposition() {
    let env = Env::new();
    env.init("cp");
    let id = env.raise("cp", "q1", "session:cp", &[]);
    let out = env
        .ok(&[
            "decisions",
            "moot",
            "--in",
            "cp",
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            "cp",
            &id,
        ])
        .json();
    let subject = &out["decision"]["subject"];
    assert!(subject.get("disposition").is_none(), "{out}");
    assert!(subject.get("released").is_none(), "{out}");
}

/// The child `cpw` raised a question to `cp` with question content, ready
/// for a person's prompt answer; returns its identity, id and the prompt
/// header and lines to answer it with.
fn raise_with_content(env: &Env) -> (String, String, String, Vec<Value>) {
    env.init("cp");
    env.child("cp", "cpw");
    let lines = prompt_fixture::lines("accepted");
    let (question, labels) = prompt_fixture::shown(&lines, 1);
    let content = prompt_fixture::content(&question, &labels);
    let packet = format!("packet={}", prompt_fixture::packet(&content));
    let id = env.raise("cpw", "which-way", "session:cp", &[&packet]);
    let file = env.root.join("content");
    std::fs::write(&file, &content).unwrap();
    let written = env
        .ok(&[
            "decisions",
            "content",
            "write",
            "cpw",
            &id,
            "--file",
            file.to_str().unwrap(),
        ])
        .json();
    let header = written["prompt_header"].as_str().unwrap().to_string();
    let identity = format!("{}/{id}", env.session_id("cpw"));
    (identity, id, header, lines)
}

/// The person's verified prompt answer to the child's original, recorded in
/// `cp`; the answer's id.
fn person_answers(env: &Env, id: &str, header: &str, lines: &[Value]) -> String {
    let harness = prompt_fixture::harness();
    prompt_fixture::install(
        &harness,
        &prompt_fixture::render(lines, &harness, &[header]),
    );
    let account = koto_command::test_account_home();
    let prompt = format!("{harness}/{}/1", prompt_fixture::CALL);
    let out = env.run_env(
        &[
            ("CLAUDE_CODE_SESSION_ID", harness.as_str()),
            ("KOTO_TEST_ACCOUNT_HOME", account.to_str().unwrap()),
        ],
        &[
            "decisions",
            "answer",
            "cpw",
            id,
            "--in",
            "cp",
            "--by",
            "person:owner",
            "--prompt",
            &prompt,
        ],
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let answer = out.json();
    assert_eq!(answer["decision"]["prompt"]["mark"]["value"], "verified");
    answer["id"].as_str().unwrap().to_string()
}

/// How a session closed the child's original before the person answered.
enum Close {
    Inherit,
    Dismiss,
    Moot,
}

/// A verified person's answer to the original counts though a session
/// closed it first: the session's close reads as overtaken by it, and an
/// inherit's adopted item reads closed through the original. One test per
/// close, so each has its own prompt record.
fn late_answer_beats(close: Close) {
    let env = Env::new();
    let (identity, id, header, lines) = raise_with_content(&env);
    if let Close::Moot = close {
        env.ok(&[
            "decisions",
            "moot",
            "--in",
            "cpw",
            "--by",
            "session",
            "--reason",
            "no longer needed",
            "--",
            "cpw",
            &id,
        ]);
    }
    env.finish("cpw");
    let adopted = match close {
        Close::Inherit => {
            let out = ok_json(env.inherit(&identity, "cp", &[]));
            Some(out["item_identity"].as_str().unwrap().to_string())
        }
        Close::Dismiss => {
            let args = ["--disposition", "obsolete", "--reason", "stale"];
            ok_json(env.dismiss(&identity, "cp", &args));
            None
        }
        Close::Moot => None,
    };
    let before = env.history(&identity);
    assert_eq!(before["open"], false, "{before}");

    let answer = person_answers(&env, &id, &header, &lines);
    let h = env.history(&identity);
    assert_eq!(h["answer"]["id"], answer, "{h}");
    assert_eq!(h["answer"]["session"], "cp", "{h}");
    assert_eq!(h["answer"]["reading"], "verified", "{h}");
    assert_eq!(h["overtaken"]["by"]["id"], answer, "{h}");

    if let Some(item) = adopted {
        let a = env.history(&item);
        assert_eq!(a["open"], false, "the adopted item closes too: {a}");
        assert_eq!(a["through_original"]["original"], identity, "{a}");
    }
}

#[test]
fn decisions_late_entry_a_verified_answer_beats_an_inherit() {
    late_answer_beats(Close::Inherit);
}

#[test]
fn decisions_late_entry_a_verified_answer_beats_a_dismissal() {
    late_answer_beats(Close::Dismiss);
}

#[test]
fn decisions_late_entry_a_verified_answer_beats_a_plain_moot() {
    late_answer_beats(Close::Moot);
}
