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

/// `--owner-ended` is a flag only: variables a caller might reach for to
/// say the same thing change nothing.
#[test]
fn decisions_inherit_owner_ended_is_never_read_from_the_environment() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    let args = [
        "decisions",
        "inherit",
        identity.as_str(),
        "--in",
        "cp",
        "--by",
        "session",
    ];
    for var in [
        "KOTO_OWNER_ENDED",
        "KOTO_DECISIONS_OWNER_ENDED",
        "OWNER_ENDED",
    ] {
        let out = env.run_env(&[(var, "1")], &args);
        assert_ne!(out.code, 0, "{var}: {}", out.stdout);
        let text = format!("{}{}", out.stdout, out.stderr);
        assert!(text.contains("still running"), "{var}: {text}");
    }
    assert_eq!(env.history(&identity)["open"], true);
}

/// An identity that isn't `<session id>/<decision id>`, or one naming a
/// record that isn't a question, is refused before anything is written.
#[test]
fn decisions_inherit_refuses_a_malformed_identity_and_a_non_question() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    for bad in ["nope", "a/b/c", "/0001"] {
        let text = env.refused(&["decisions", "inherit", bad, "--in", "cp", "--by", "session"]);
        assert!(
            text.contains("<raiser's session id>/<decision id>"),
            "{bad}: {text}"
        );
    }

    let args = ["--disposition", "obsolete", "--reason", "stale"];
    let moot = ok_json(env.dismiss(&identity, "cp", &args))["moot"].clone();
    let moot_identity = format!(
        "{}/{}",
        moot["session"]["id"].as_str().unwrap(),
        moot["id"].as_str().unwrap()
    );
    let text = env.refused(&[
        "decisions",
        "inherit",
        &moot_identity,
        "--in",
        "cp",
        "--by",
        "session",
    ]);
    assert!(text.contains("'moot'"), "names the record's kind: {text}");
}

/// The four checks run in order: where two would fail, the earlier one's
/// message is the one shown.
#[test]
fn decisions_inherit_checks_run_in_order() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.init("other");

    // The child still runs (check 4) and `other` isn't responsible (check
    // 3): check 3 speaks.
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
    assert!(!text.contains("still running"), "{text}");

    // Closed already (check 2) and `other` isn't responsible: check 2
    // speaks, naming the closing entry and its disposition.
    let args = ["--disposition", "answered_elsewhere", "--reason", "settled"];
    let moot = ok_json(env.dismiss(
        &identity,
        "cp",
        &["--owner-ended", args[0], args[1], args[2], args[3]],
    ))["moot"]
        .clone();
    let text = env.refused(&[
        "decisions",
        "dismiss",
        &identity,
        "--in",
        "other",
        "--disposition",
        "obsolete",
        "--reason",
        "x",
        "--by",
        "session",
    ]);
    let closing = format!("cp:{}", moot["id"].as_str().unwrap());
    assert!(text.contains("already closed by"), "{text}");
    assert!(text.contains(&closing), "names {closing}: {text}");
    assert!(text.contains("disposition answered_elsewhere"), "{text}");
    assert!(!text.contains("is responsible"), "{text}");
}

/// An adopted history over the cap refuses the inherit with nothing
/// written. A debug build's seam shrinks the cap so the test needn't build
/// 64 KiB of entries.
#[test]
fn decisions_inherit_refuses_a_history_past_the_cap() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    let cp_before = files(&env.sessions().join("cp"));
    let out = env.run_env(
        &[("KOTO_TEST_DECISIONS_FAULT", "adopted_cap_small")],
        &[
            "decisions",
            "inherit",
            &identity,
            "--in",
            "cp",
            "--by",
            "session",
        ],
    );
    assert_ne!(out.code, 0, "{}", out.stdout);
    let text = format!("{}{}", out.stdout, out.stderr);
    assert!(text.contains("64 KiB cap"), "{text}");
    assert!(text.contains("nothing was written"), "{text}");
    assert_eq!(
        files(&env.sessions().join("cp")),
        cp_before,
        "the recorder's directory changed"
    );
    assert_eq!(env.history(&identity)["open"], true);
}

/// The frozen history is write-once, matched without regard to case, and
/// the packet is copied byte for byte.
#[test]
fn decisions_inherit_freezes_its_history_and_copies_the_packet() {
    let env = Env::new();
    let (identity, id, _header, _lines) = raise_with_content(&env);
    let content = std::fs::read(env.root.join("content")).unwrap();
    let _ = id;
    env.finish("cpw");
    let out = ok_json(env.inherit(&identity, "cp", &[]));
    let new_id = out["item"]["id"].as_str().unwrap().to_string();

    let packet = env.ok(&["context", "get", "cp", &format!("koto/packets/{new_id}")]);
    assert_eq!(packet.stdout.as_bytes(), content.as_slice());

    let frozen = env.ok(&["context", "get", "cp", &format!("koto/adopted/{new_id}")]);
    let hash = out["item"]["subject"]["adopted_history"].as_str().unwrap();
    let file = env.root.join("frozen");
    std::fs::write(&file, frozen.stdout.as_bytes()).unwrap();
    let digest = sha256_hex(frozen.stdout.as_bytes());
    assert_eq!(hash, format!("sha256:{digest}"));

    let other = env.root.join("other");
    std::fs::write(&other, b"changed").unwrap();
    for key in [
        format!("koto/adopted/{new_id}"),
        format!("KOTO/Adopted/{new_id}"),
        "koto/ADOPTED/anything".to_string(),
    ] {
        let text = env.refused(&[
            "context",
            "add",
            "cp",
            &key,
            "--from-file",
            other.to_str().unwrap(),
        ]);
        assert!(
            text.contains("write-once") || text.contains("koto/"),
            "{key}: {text}"
        );
        let text = env.refused(&["context", "remove", "cp", &key]);
        assert!(
            text.contains("write-once") || text.contains("koto/"),
            "{key}: {text}"
        );
    }
    let again = env.ok(&["context", "get", "cp", &format!("koto/adopted/{new_id}")]);
    assert_eq!(again.stdout, frozen.stdout, "the frozen history changed");
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Two inherits of one question run at once in one session give one item
/// and one moot.
#[test]
fn decisions_inherit_concurrent_runs_in_one_session_write_one_item() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    let spawn = || {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(env.root.join("ws"))
            .env("HOME", env.root.join("home"))
            .env("KOTO_HOME", env.root.join("home"))
            .env("KOTO_SESSIONS_BASE", env.sessions())
            .env("KOTO_TEST_ACCOUNT_HOME", env.root.join("account"))
            .args([
                "decisions",
                "inherit",
                identity.as_str(),
                "--in",
                "cp",
                "--by",
                "session",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn(), spawn());
    let mut items = Vec::new();
    let mut moots = Vec::new();
    for child in [a, b] {
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let v: Value = serde_json::from_str(stdout.trim()).unwrap();
        items.push(v["item"]["id"].clone());
        moots.push(v["moot"]["id"].clone());
    }
    assert_eq!(items[0], items[1], "two items: {items:?}");
    assert_eq!(moots[0], moots[1], "two moots: {moots:?}");
    let adopted: Vec<_> = files(&env.sessions().join("cp"))
        .keys()
        .filter(|p| p.to_string_lossy().contains("koto/adopted/"))
        .cloned()
        .collect();
    assert_eq!(adopted.len(), 1, "{adopted:?}");
}

/// Another session's close written before this one's: an inherit that
/// loses withdraws its own item, and a dismissal that loses leaves an inert
/// moot. Both stay in history. A debug build's seam hides the other close
/// from check 2, as a session that judged before it was written saw it.
#[test]
fn decisions_handoff_a_losing_inherit_or_dismissal_is_inert() {
    for inherit in [true, false] {
        let env = Env::new();
        let identity = parent_and_child(&env);
        let id = identity.split_once('/').unwrap().1.to_string();
        env.ok(&[
            "decisions",
            "moot",
            "--in",
            "cpw",
            "--by",
            "session",
            "--reason",
            "the child closed it first",
            "--",
            "cpw",
            &id,
        ]);
        env.finish("cpw");
        let mut args = vec![
            "decisions",
            if inherit { "inherit" } else { "dismiss" },
            identity.as_str(),
            "--in",
            "cp",
            "--by",
            "session",
        ];
        if !inherit {
            args.extend_from_slice(&["--disposition", "obsolete", "--reason", "stale"]);
        }
        let out = env.run_env(
            &[("KOTO_TEST_DECISIONS_FAULT", "handoff_closed_unseen")],
            &args,
        );
        let v = ok_json(out);
        assert_eq!(v["counts"], false, "{v}");
        assert_eq!(v["lost_to"]["session"], "cpw", "{v}");
        let h = env.history(&identity);
        assert_eq!(h["open"], false, "{h}");
        assert_eq!(
            h["closed_by"]["session"], "cpw",
            "the first close wins: {h}"
        );
        let text = h.to_string();
        let moot_id = v["moot"]["id"].as_str().unwrap();
        assert!(
            text.contains(moot_id),
            "the loser's moot stays in history: {h}"
        );
        if inherit {
            assert_eq!(v["withdrawn"], true, "{v}");
            let adopted = env.history(v["item_identity"].as_str().unwrap());
            assert_eq!(
                adopted["open"], false,
                "the withdrawn item is closed: {adopted}"
            );
        }
    }
}

/// How `cp` reads the copy of `identity` it holds: its standing and whether
/// it is open, as `koto decisions copies` judges it (the read rule over the
/// copies and `cp`'s own entries, the owner chain read from the copy).
fn copy_reads(env: &Env, identity: &str) -> (String, bool) {
    let doc = env
        .ok(&["decisions", "copies", "--in", "cp", "--json"])
        .json();
    let item = doc["accepted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["identity"] == identity)
        .unwrap_or_else(|| panic!("no copy of {identity}: {doc}"))
        .clone();
    (
        item["standing"].as_str().unwrap_or_default().to_string(),
        item["open"].as_bool().unwrap(),
    )
}

/// A gone child's questions are dismissed and inherited from their
/// accepted copies, and the responsible session's moot counts under the
/// read rule, which reads the gone child's owner chain from its copy: each
/// reads closed, while the one left alone stays open.
#[test]
fn decisions_handoff_reads_a_gone_childs_owner_chain_from_its_copy() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    let sid = env.session_id("cpw");
    let second = format!("{sid}/{}", env.raise("cpw", "q2", "session:cp", &[]));
    let third = format!("{sid}/{}", env.raise("cpw", "q3", "session:cp", &[]));
    env.finish("cpw");
    env.remove("cpw");
    assert!(copy_reads(&env, &identity).1, "open before the dismissal");

    let args = ["--disposition", "invalid", "--reason", "malformed ask"];
    let out = ok_json(env.dismiss(&identity, "cp", &args));
    assert_eq!(out["moot"]["subject"]["released"], "gone", "{out}");
    let (standing, open) = copy_reads(&env, &identity);
    assert!(!open, "the dismissal closes it: {standing}");

    let out = ok_json(env.inherit(&second, "cp", &[]));
    assert!(!copy_reads(&env, &second).1, "the inherit closes it");
    let adopted = env.history(out["item_identity"].as_str().unwrap());
    assert_eq!(adopted["open"], true, "{adopted}");

    assert!(
        copy_reads(&env, &third).1,
        "the question left alone stays open"
    );
}

/// A moot written by a session off the raiser's owner chain closes nothing:
/// the question stays open and its history shows the moot as not counting.
#[test]
fn decisions_lifecycle_an_off_chain_moot_closes_nothing() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    let id = identity.split_once('/').unwrap().1.to_string();
    env.finish("cpw");
    env.init("other");
    let moot = env.run(&[
        "decisions",
        "moot",
        "--in",
        "other",
        "--by",
        "session",
        "--reason",
        "not mine to close",
        "--",
        "cpw",
        &id,
    ]);
    assert_eq!(
        moot.code, 0,
        "the moot is written: {}\n{}",
        moot.stdout, moot.stderr
    );
    let h = env.history(&identity);
    assert_eq!(h["open"], true, "an off-chain moot closes nothing: {h}");
    assert!(
        h.to_string().contains("not mine to close"),
        "the moot stays in history: {h}"
    );

    let out = ok_json(env.inherit(&identity, "cp", &[]));
    assert_eq!(
        out["counts"], true,
        "the responsible session's close counts: {out}"
    );
    let h = env.history(&identity);
    assert_eq!(h["open"], false, "{h}");
    assert_eq!(h["closed_by"]["disposition"], "inherited", "{h}");
}

/// With the child gone, the adopted item reads open before the person's
/// answer to the original and closed after it.
#[test]
fn decisions_inherit_adopted_item_closes_through_its_original_with_the_child_gone() {
    let env = Env::new();
    let (identity, id, header, lines) = raise_with_content(&env);
    env.finish("cpw");
    let out = ok_json(env.inherit(&identity, "cp", &[]));
    let item = out["item_identity"].as_str().unwrap().to_string();
    let answer = person_answers(&env, &id, &header, &lines);
    env.remove("cpw");

    let a = env.history(&item);
    assert_eq!(a["open"], false, "{a}");
    assert_eq!(a["through_original"]["original"], identity, "{a}");
    assert_eq!(a["through_original"]["id"], answer, "{a}");
}

/// An answer written before an inherit or a dismissal closes the question,
/// so check 2 refuses the later act.
#[test]
fn decisions_handoff_an_earlier_answer_refuses_the_later_act() {
    let env = Env::new();
    let (identity, id, header, lines) = raise_with_content(&env);
    let answer = person_answers(&env, &id, &header, &lines);
    env.finish("cpw");
    let closing = format!("cp:{answer}");
    let text = env.refused(&[
        "decisions",
        "inherit",
        &identity,
        "--in",
        "cp",
        "--by",
        "session",
    ]);
    assert!(text.contains("already closed by"), "{text}");
    assert!(text.contains(&closing), "{text}");
    let text = env.refused(&[
        "decisions",
        "dismiss",
        &identity,
        "--in",
        "cp",
        "--disposition",
        "obsolete",
        "--reason",
        "x",
        "--by",
        "session",
    ]);
    assert!(text.contains(&closing), "{text}");
}

/// A session's close ordered after an inherit reads as late, naming the
/// inherit's new item, and leaves the inherit in effect. Only a race gets
/// one written, so a debug build's seam hides the inherit from check 2.
#[test]
fn decisions_lifecycle_a_session_close_after_an_inherit_is_late() {
    let env = Env::new();
    let identity = parent_and_child(&env);
    env.finish("cpw");
    let out = ok_json(env.inherit(&identity, "cp", &[]));
    let successor = out["moot"]["subject"]["superseded_by"].clone();
    let dismissed = ok_json(env.run_env(
        &[("KOTO_TEST_DECISIONS_FAULT", "handoff_closed_unseen")],
        &[
            "decisions",
            "dismiss",
            &identity,
            "--in",
            "cp",
            "--by",
            "session",
            "--disposition",
            "obsolete",
            "--reason",
            "closed again later",
        ],
    ));
    assert_eq!(dismissed["counts"], false, "{dismissed}");
    let h = env.history(&identity);
    assert_eq!(h["closed_by"]["disposition"], "inherited", "{h}");
    let late = h["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("no entries: {h}"))
        .iter()
        .find(|e| e.to_string().contains("closed again later"))
        .unwrap_or_else(|| panic!("the later close is in history: {h}"));
    assert_eq!(late["late"], true, "{late}");
    assert_eq!(late["late_after"]["successor"], successor, "{late}");
}
