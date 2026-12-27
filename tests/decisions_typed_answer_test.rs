//! Integration tests for a person's `answer` given as a reply they typed in
//! the session (`--typed`), checked against the harness's record of the
//! turn.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory, writes a harness
//! record holding the typed turn under the stand-in account home's
//! `.claude/projects/` (a temporary directory the debug build reads through
//! `KOTO_TEST_ACCOUNT_HOME`; see `support/prompt_fixture.rs`), and runs the answer with `CLAUDE_CODE_SESSION_ID` naming that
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
        self.run_full(harness, args, &[], None)
    }

    fn run_full(
        &self,
        harness: Option<&str>,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Out {
        use std::io::Write;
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
        for (k, v) in env {
            cmd.env(k, v);
        }
        let output = match stdin {
            None => cmd.output().unwrap(),
            Some(text) => {
                cmd.stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let mut child = cmd.spawn().unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(text.as_bytes())
                    .unwrap();
                child.wait_with_output().unwrap()
            }
        };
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
        self.raise_in(RAISER, recipient)
    }

    /// Record an undecided attempt in `session`, citing `basis` when given;
    /// its id.
    fn attempt(&self, session: &str, basis: Option<&str>) -> String {
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide part 3",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ];
        if let Some(basis) = basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    /// Raise a question in `raiser` to `recipient` with stored content; a
    /// question to a person cites an undecided attempt recorded first.
    fn raise_in(&self, raiser: &str, recipient: &str) -> String {
        let labels: Vec<String> = LABELS.iter().map(|l| l.to_string()).collect();
        self.raise_content(raiser, recipient, &fx::content(QUESTION, &labels))
    }

    /// [`raise_in`](Self::raise_in) with `content` as what is stored.
    fn raise_content(&self, raiser: &str, recipient: &str, content: &[u8]) -> String {
        let basis = recipient
            .starts_with("person:")
            .then(|| format!("{raiser}:{}", self.attempt(raiser, None)));
        let recipient = format!("recipient={recipient}");
        let packet = format!("packet={}", fx::packet(content));
        let mut args = vec![
            "decisions",
            "record",
            raiser,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=part-3",
            "--subject",
            "text=defer part 3?",
            "--subject",
            "label=part-3",
            "--subject",
            &recipient,
            "--subject",
            &packet,
            "--by",
            "session",
        ];
        if let Some(basis) = &basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        let id = self.ok(&args).json()["id"].as_str().unwrap().to_string();
        let file = self.root.join(format!("content-{id}"));
        std::fs::write(&file, content).unwrap();
        self.ok(&[
            "decisions",
            "content",
            "write",
            raiser,
            &id,
            "--file",
            file.to_str().unwrap(),
        ]);
        id
    }

    /// Answer question `id` from turn `turn` with `extra` flags.
    fn answer(&self, id: &str, by: &str, turn: &str, digest: &str, extra: &[&str]) -> Out {
        self.answer_with(RAISER, id, by, turn, digest, extra, &[], None)
    }

    /// Answer question `id` raised in `raiser`, with `env` set and `stdin`
    /// piped in when given.
    #[allow(clippy::too_many_arguments)]
    fn answer_with(
        &self,
        raiser: &str,
        id: &str,
        by: &str,
        turn: &str,
        digest: &str,
        extra: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Out {
        let typed = format!("{}/{turn}", fx::harness());
        let mut args = vec![
            "decisions",
            "answer",
            raiser,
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
        self.run_full(Some(fx::harness().as_str()), &args, env, stdin)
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

    /// The prompt header of question `id` in the raiser: the `#id` a
    /// message putting it to the owner names.
    fn header(&self, id: &str) -> String {
        self.header_in(RAISER, id)
    }

    fn header_in(&self, session: &str, id: &str) -> String {
        self.ok(&["decisions", "show", session, id]).json()["prompt_header"]
            .as_str()
            .unwrap_or_else(|| panic!("no prompt_header for {session}:{id}"))
            .to_string()
    }

    /// The lines this host's verified-here note holds for the answerer.
    fn notes(&self) -> usize {
        std::fs::read_to_string(
            self.root
                .join("sessions")
                .join(ANSWERER)
                .join("koto-verified-here"),
        )
        .map(|t| t.lines().count())
        .unwrap_or(0)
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

/// The labels of a message a hosting program states a person sent.
fn stated_labels() -> Value {
    json!({"turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "sdk"})
}

/// [`stated_labels`] with `key` set to `value`.
fn stated_with(key: &str, value: Value) -> Value {
    let mut labels = stated_labels();
    labels[key] = value;
    labels
}

/// `labels` without the `origin` field.
fn without_origin(mut labels: Value) -> Value {
    labels.as_object_mut().unwrap().remove("origin");
    labels
}

/// The session's message putting the questions with `headers` to the
/// owner.
fn asking(headers: &[String]) -> Value {
    said(&format!(
        "Waiting on you: {}. Defer it or Keep it? I recommend Defer it.",
        headers.join(", ")
    ))
}

/// The session's message `text`, as the harness records it.
fn said(text: &str) -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "timestamp": fx::now(),
        "message": {"role": "assistant", "content": [{
            "type": "text",
            "text": text,
        }]},
    })
}

/// Write the record: the session's opening turn, the message putting the
/// questions with `headers` to the owner, then `later`.
fn install(headers: &[String], later: &[Value]) {
    let mut text = format!(
        "{}\n{}\n",
        turn("P1", 1, "the brief", typed_labels()),
        asking(headers)
    );
    for l in later {
        text.push_str(&format!("{l}\n"));
    }
    fx::install(&fx::harness(), &text);
}

fn refused(env: &Env, out: &Out, before: usize, needle: &str) {
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), before, "a refusal wrote an entry");
    assert_eq!(env.notes(), before, "a refusal wrote a verified-here note");
    let message = out.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains(needle), "expected {needle}: {message}");
}

/// Close question `old` with a moot naming `new` as what replaced it; the
/// identity of `new`.
fn replace(env: &Env, old: &str, new: &str) -> String {
    let raised = env.ok(&["decisions", "raised", RAISER]).json();
    let need = |n: &&Value| n["id"] == new;
    let needs = raised["needs"].as_array().unwrap();
    let identity = needs.iter().find(need).unwrap()["identity"]
        .as_str()
        .unwrap()
        .to_string();
    env.ok(&[
        "decisions",
        "moot",
        "--in",
        RAISER,
        "--reason",
        "asked again",
        "--by",
        "session",
        "--superseded-by",
        &identity,
        "--",
        RAISER,
        old,
    ]);
    identity
}

const REPLY: &str = "yes, defer it; keep the issue open naming part 3";

#[test]
fn an_option_picked_in_a_typed_reply_is_the_owners_answer() {
    let env = Env::new();
    let id = env.raise();
    assert_eq!(env.open_to_owner(), 1);
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, typed, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, typed, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, labels.clone())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let first = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(first.code, 0, "{}", first.all());
    let again = "actually, keep it";
    install(&[env.header(&id)], &[turn("P3", 3, again, typed_labels())]);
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
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "is already closed");
}

/// A typed answer to a question that was replaced is refused, before and
/// after the replacement is answered, with the reason that applies.
#[test]
fn a_replaced_question_is_refused() {
    let env = Env::new();
    let (old, new) = (env.raise(), env.raise());
    let identity = replace(&env, &old, &new);
    install(
        &[env.header(&old), env.header(&new)],
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let typed = |id: &str| {
        let option = ["--option", "Defer it"];
        env.answer(id, "person:owner", "P2", &digest(REPLY), &option)
    };
    let out = typed(&old);
    refused(&env, &out, 0, &identity);
    assert_eq!(out.json()["reason"], "question_replaced");

    let answered = typed(&new);
    assert_eq!(answered.code, 0, "{}", answered.all());
    let out = typed(&old);
    refused(&env, &out, 1, &identity);
    assert_eq!(out.json()["reason"], "replacement_answered");
}

/// A typed answer to a question whose replacement its raiser settled is
/// refused, as one to the replacement itself is.
#[test]
fn a_question_whose_replacement_was_settled_is_refused() {
    let env = Env::new();
    let (old, new) = (env.raise(), env.raise());
    replace(&env, &old, &new);
    let earlier = env.raise();
    install(
        &[env.header(&old), env.header(&new), env.header(&earlier)],
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let typed = |id: &str| {
        let option = ["--option", "Defer it"];
        env.answer(id, "person:owner", "P2", &digest(REPLY), &option)
    };
    let answered = typed(&earlier);
    assert_eq!(answered.code, 0, "{}", answered.all());
    let basis = format!("{ANSWERER}:{}", answered.json()["id"].as_str().unwrap());
    let mut settle = vec!["decisions", "answer", RAISER, &new, "--in", RAISER];
    settle.extend(["--by", "session", "--outcome", "settled"]);
    settle.extend(["--text", "defer it", "--basis", &basis]);
    env.ok(&settle);
    for id in [&new, &old] {
        let out = typed(id);
        refused(&env, &out, 1, "is already closed (settled)");
        assert_eq!(out.json().get("reason"), None, "{}", out.all());
    }
}

/// A typed answer to a question whose replacement was answered by the session
/// it waited on is refused, as one to the replacement itself is.
#[test]
fn a_question_whose_replacement_a_session_answered_is_refused() {
    let env = Env::new();
    let (old, new) = (env.raise(), env.raise_to("session:answerer"));
    replace(&env, &old, &new);
    install(
        &[env.header(&old), env.header(&new)],
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let mut answer = vec!["decisions", "answer", RAISER, &new, "--in", ANSWERER];
    answer.extend(["--by", "session", "--outcome", "answered"]);
    answer.extend(["--text", "defer it"]);
    env.ok(&answer);
    for id in [&new, &old] {
        let option = ["--option", "Defer it"];
        let out = env.answer(id, "person:owner", "P2", &digest(REPLY), &option);
        assert_eq!(out.code, 2, "{}", out.all());
        assert_eq!((env.entries(), env.notes()), (1, 0), "a refusal wrote");
        let refusal = out.json();
        let message = refusal["error"].as_str().unwrap();
        assert!(message.contains("already closed (answered)"), "{message}");
        assert_eq!(refusal.get("reason"), None, "{refusal}");
    }
}

/// A typed answer is refused when the replacement waits on the session that
/// holds a person's answer this host can't verify.
#[test]
fn a_question_whose_replacements_answer_cant_be_verified_is_refused() {
    let env = Env::new();
    let old = env.raise();
    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let content = fx::content(&question, &labels);
    let new = env.raise_content(RAISER, "session:answerer", &content);
    let identity = replace(&env, &old, &new);
    let harness = fx::harness();
    let shown = fx::render(&lines, &harness, &[&env.header(&new)]);
    fx::install(&harness, &shown);
    let prompt = format!("{harness}/{}/1", fx::CALL);
    let mut pick = vec!["decisions", "answer", RAISER, &new, "--in", ANSWERER];
    pick.extend(["--by", "person:owner", "--prompt", &prompt]);
    let picked = env.run_h(Some(&harness), &pick);
    assert_eq!(picked.code, 0, "{}", picked.all());
    let note = env.root.join("sessions").join(ANSWERER);
    std::fs::remove_file(note.join("koto-verified-here")).unwrap();

    install(&[env.header(&old)], &[turn("P2", 2, REPLY, typed_labels())]);
    let option = ["--option", "Defer it"];
    let out = env.answer(&old, "person:owner", "P2", &digest(REPLY), &option);
    assert_eq!(out.code, 3, "{}", out.all());
    assert_eq!((env.entries(), env.notes()), (1, 0), "a refusal wrote");
    let refusal = out.json();
    assert_eq!(refusal["code"], "replacement_unreadable", "{refusal}");
    assert_eq!(refusal["replacement"], identity, "{refusal}");
}

#[test]
fn a_question_passed_to_someone_else_is_refused() {
    let env = Env::new();
    let id = env.raise_to("session:answerer");
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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
        let basis = format!(
            "{RAISER}:{}",
            env.attempt(RAISER, Some(&format!("{RAISER}:{id}")))
        );
        env.ok(&[
            "decisions",
            "readdress",
            RAISER,
            &id,
            "--in",
            RAISER,
            "--to",
            to,
            "--basis",
            &basis,
            "--by",
            "session",
        ]);
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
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

#[test]
fn a_question_the_message_did_not_name_is_refused() {
    let env = Env::new();
    let named = env.raise();
    let unnamed = env.raise();
    install(
        &[env.header(&named)],
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let out = env.answer(
        &unnamed,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "'named' check");
    // The message named the other one, which the reply answers.
    let out = env.answer(
        &named,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(env.open_to_owner(), 1, "the unnamed question stays open");
}

#[test]
fn another_sessions_question_the_message_did_not_name_is_refused() {
    let env = Env::new();
    env.init("elsewhere");
    let ours = env.raise();
    let theirs = env.raise_in("elsewhere", "person:owner");
    install(
        &[env.header(&ours)],
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let out = env.answer_with(
        "elsewhere",
        &theirs,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
        &[],
        None,
    );
    refused(&env, &out, 0, "'named' check");
    // Named in the message, the same reply answers it.
    install(
        &[env.header(&ours), env.header_in("elsewhere", &theirs)],
        &[turn("P3", 3, REPLY, typed_labels())],
    );
    let out = env.answer_with(
        "elsewhere",
        &theirs,
        "person:owner",
        "P3",
        &digest(REPLY),
        &["--option", "Defer it"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn one_reply_answers_each_question_the_message_named() {
    let env = Env::new();
    let one = env.raise();
    let two = env.raise();
    install(
        &[env.header(&one), env.header(&two)],
        &[turn("P2", 2, "defer both", typed_labels())],
    );
    for id in [&one, &two] {
        let out = env.answer(
            id,
            "person:owner",
            "P2",
            &digest("defer both"),
            &["--option", "Defer it"],
        );
        assert_eq!(out.code, 0, "{}", out.all());
        assert_eq!(out.json()["decision"]["prompt"]["call"], "P2");
    }
    assert_eq!(env.open_to_owner(), 0);
}

#[test]
fn an_unattended_run_refuses_a_typed_reply() {
    for (env_mode, flag) in [
        (Some("unattended"), None),
        (None, Some("unattended")),
        (Some("unattended"), Some("attended")),
    ] {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
        let mut extra = vec!["--option", "Defer it"];
        if let Some(f) = flag {
            extra.extend(["--run-mode", f]);
        }
        let vars: Vec<(&str, &str)> = env_mode.map(|m| ("KOTO_RUN_MODE", m)).into_iter().collect();
        let out = env.answer_with(
            RAISER,
            &id,
            "person:owner",
            "P2",
            &digest(REPLY),
            &extra,
            &vars,
            None,
        );
        refused(&env, &out, 0, "reads unattended");
    }
}

#[test]
fn a_harness_session_marked_unattended_refuses_a_typed_reply() {
    // A dispatched worker with no KOTO_RUN_MODE reads koto's run mode as
    // unknown; the harness's own CLAUDE_CODE_SESSION_ATTENDED=0 still marks
    // it as a background session, so no turn labelled typed in it is the
    // owner's reply.
    let env = Env::new();
    let id = env.raise();
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer_with(
        RAISER,
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
        &[("CLAUDE_CODE_SESSION_ATTENDED", "0")],
        None,
    );
    refused(
        &env,
        &out,
        0,
        "CLAUDE_CODE_SESSION_ATTENDED reads unattended",
    );
    assert_eq!(env.open_to_owner(), 1);

    // Marked attended, the same reply is the owner's answer.
    let out = env.answer_with(
        RAISER,
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
        &[("CLAUDE_CODE_SESSION_ATTENDED", "1")],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(env.open_to_owner(), 0);
}

/// Pick `Defer it` for question `id` from turn P2, with `env` set.
fn pick(env: &Env, id: &str, vars: &[(&str, &str)], flags: &[&str]) -> Out {
    let extra = [&["--option", "Defer it"], flags].concat();
    env.answer_with(
        RAISER,
        id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &extra,
        vars,
        None,
    )
}

/// A message the hosting program states a person sent is the owner's reply.
#[test]
fn a_reply_its_host_states_a_person_sent_is_recorded() {
    for vars in [&[][..], &[("CLAUDE_CODE_SESSION_ATTENDED", "1")][..]] {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, stated_labels())]);
        let out = pick(&env, &id, vars, &[]);
        assert_eq!(out.code, 0, "{vars:?}: {}", out.all());
        let d = &out.json()["decision"];
        assert_eq!(d["subject"]["text"], "Defer it", "{vars:?}");
        assert_eq!(d["prompt"]["typed"]["text"], REPLY, "{vars:?}");
        assert_eq!(d["decider"]["kind"], "person", "{vars:?}");
        assert_eq!(d["decider"]["handle"]["value"], "owner", "{vars:?}");
        assert_eq!(env.open_to_owner(), 0, "{vars:?}");
    }
}

/// The stored surface follows the label of the reply's own message. The
/// session's first message is labelled as typed in every row.
#[test]
fn a_reply_through_a_hosting_program_is_stored_as_hosted() {
    for (source, surface) in [
        (json!("sdk"), "hosted"),
        (json!("typed"), "terminal"),
        (json!("queued"), "terminal"),
        (json!("suggestion_accepted"), "terminal"),
        (Value::Null, "terminal"),
    ] {
        let env = Env::new();
        let id = env.raise();
        let reply = turn("P2", 2, REPLY, stated_with("promptSource", source.clone()));
        install(&[env.header(&id)], &[reply]);
        let out = pick(&env, &id, &[], &[]);
        assert_eq!(out.code, 0, "{source}: {}", out.all());
        let answer = out.json();
        let decider = &answer["decision"]["decider"];
        assert_eq!(decider["surface"], surface, "{source}");
        let id = answer["id"].as_str().unwrap();
        let shown = env.ok(&["decisions", "show", ANSWERER, id]).json();
        assert_eq!(shown["decision"]["decider"], *decider, "{source}");
    }
}

/// A person's decider as a koto that doesn't know the surface `hosted` reads
/// it: the field is any string.
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum DeciderBefore {
    Person { surface: String },
}

/// Two answers in one store, one typed in a terminal and one handed in by the
/// hosting program: every read says the same of both, an older koto reads the
/// surface, and recording the second leaves the first as it was stored.
#[test]
fn a_hosted_answer_reads_counts_and_closes_like_one_from_a_terminal() {
    let env = Env::new();
    let (one, two) = (env.raise(), env.raise());
    let headers = [env.header(&one), env.header(&two)];
    // Every stored answer of the answering session, by file.
    let stored = || {
        let aimed = env.root.join("sessions").join(ANSWERER);
        let mut files = std::collections::BTreeMap::new();
        for raiser in std::fs::read_dir(aimed.join("ctx/koto/aimed")).unwrap() {
            for file in std::fs::read_dir(raiser.unwrap().path()).unwrap() {
                let path = file.unwrap().path();
                files.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
        files
    };
    // What the reads say of `answer`, less its ids and times.
    let read = |answer: &Value| {
        let id = answer["id"].as_str().unwrap();
        let shown = env.ok(&["decisions", "show", ANSWERER, id]).json();
        let question = answer["question"].as_str().unwrap();
        let history = env.ok(&["decisions", "history", question]).json();
        assert_eq!(history["answer"]["id"], answer["id"], "{history}");
        assert_eq!(history["open"], false, "{history}");
        json!([
            shown["reading"],
            shown["evidence"],
            history["answer"]["outcome"],
            history["answer"]["settled_by"],
            history["answer"]["reading"],
        ])
    };

    assert_eq!(env.open_to_owner(), 2);
    let typed = turn("P2", 2, REPLY, typed_labels());
    install(&headers, &[typed]);
    let out = pick(&env, &one, &[], &[]);
    assert_eq!(out.code, 0, "{}", out.all());
    let terminal = out.json();
    assert_eq!(env.open_to_owner(), 1);
    let before = stored();
    assert_eq!(before.len(), 1, "{:?}", before.keys());

    let hosted = turn("P3", 3, REPLY, stated_labels());
    install(&headers, &[hosted]);
    let out = env.answer(
        &two,
        "person:owner",
        "P3",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let hosted = out.json();
    assert_eq!(env.open_to_owner(), 0);

    let after = stored();
    assert_eq!(after.len(), 2, "{:?}", after.keys());
    let (path, bytes) = before.iter().next().unwrap();
    assert_eq!(&after[path], bytes, "the earlier answer changed");
    let surfaces: Vec<String> = [&terminal, &hosted]
        .map(|a| {
            let id = a["id"].as_str().unwrap();
            let (_, bytes) = after.iter().find(|(p, _)| p.ends_with(id)).unwrap();
            let body: Value = serde_json::from_slice(bytes).unwrap();
            let DeciderBefore::Person { surface } =
                serde_json::from_value(body["decider"].clone()).unwrap();
            surface
        })
        .to_vec();
    assert_eq!(surfaces, ["terminal", "hosted"]);
    assert_eq!(read(&hosted), read(&terminal));
}

#[test]
fn a_hosted_reply_without_the_statement_is_refused() {
    for labels in [
        without_origin(stated_labels()),
        stated_with("origin", Value::Null),
        stated_with("origin", json!({"kind": "peer"})),
    ] {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, labels)]);
        refused(&env, &pick(&env, &id, &[], &[]), 0, "'typed' check");
        assert_eq!(env.open_to_owner(), 1);
    }
}

const HARNESS_UNATTENDED: (&str, &str) = ("CLAUDE_CODE_SESSION_ATTENDED", "0");
const KOTO_UNATTENDED: (&str, &str) = ("KOTO_RUN_MODE", "unattended");

/// `out` is the refusal every typed reply got in an unattended session before
/// koto read a host's statement, and nothing was written.
fn refused_as_unattended(env: &Env, out: &Out, what: &str) {
    assert_eq!(out.code, 2, "{what}: {}", out.all());
    let refusal = out.json();
    assert_eq!(refusal["code"], "invalid_decision", "{what}: {refusal}");
    assert_eq!(refusal["field"], "typed", "{what}: {refusal}");
    assert_eq!(
        refusal["error"],
        "koto's run mode or the harness's CLAUDE_CODE_SESSION_ATTENDED reads unattended, so no \
         person is there to have typed a reply; a typed reply is recorded only in an attended \
         session",
        "{what}"
    );
    assert_eq!(env.entries(), 0, "{what}: a refusal wrote an entry");
    assert_eq!(env.notes(), 0, "{what}: a refusal wrote a note");
    assert_eq!(env.open_to_owner(), 1, "{what}");
}

#[test]
fn an_unattended_session_records_a_reply_its_host_states_a_person_sent() {
    for (vars, flags) in [
        (&[HARNESS_UNATTENDED][..], &[][..]),
        (&[KOTO_UNATTENDED][..], &[][..]),
        (&[HARNESS_UNATTENDED, KOTO_UNATTENDED][..], &[][..]),
        (&[KOTO_UNATTENDED][..], &["--run-mode", "attended"][..]),
    ] {
        let what = format!("{vars:?} {flags:?}");
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, stated_labels())]);
        let out = pick(&env, &id, vars, flags);
        assert_eq!(out.code, 0, "{what}: {}", out.all());
        let d = &out.json()["decision"];
        assert_eq!(d["decider"]["kind"], "person", "{what}");
        assert_eq!(d["subject"]["text"], "Defer it", "{what}");
        assert_eq!(env.open_to_owner(), 0, "{what}");
    }
}

/// The caller says itself that nobody is there, so no statement counts.
#[test]
fn a_caller_that_says_unattended_records_no_reply() {
    for vars in [
        &[][..],
        &[("CLAUDE_CODE_SESSION_ATTENDED", "1")][..],
        &[HARNESS_UNATTENDED][..],
    ] {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, REPLY, stated_labels())]);
        let out = pick(&env, &id, vars, &["--run-mode", "unattended"]);
        refused_as_unattended(&env, &out, &format!("{vars:?}"));
    }
}

/// A prompt another program delivers into an unattended run carries the
/// typed labels, `origin` included: only the `sdk` source lifts the refusal.
#[test]
fn an_unattended_session_records_no_other_reply() {
    let mut aside = turn("P2", 2, REPLY, stated_labels());
    aside["isSidechain"] = json!(true);
    let labelled = |labels: Value| turn("P2", 2, REPLY, labels);
    for turn in [
        labelled(stated_with("promptSource", json!("typed"))),
        labelled(stated_with("promptSource", json!("queued"))),
        labelled(stated_with("promptSource", json!("suggestion_accepted"))),
        labelled(stated_with("promptSource", Value::Null)),
        labelled(stated_with("promptSource", json!("system"))),
        labelled(without_origin(stated_labels())),
        labelled(stated_with("origin", Value::Null)),
        labelled(stated_with("origin", json!({"kind": "peer"}))),
        labelled(stated_with("turnOrigin", json!("scheduled"))),
        labelled(stated_with("rowSource", json!("hook"))),
        labelled(stated_with("hookText", json!(true))),
        labelled(stated_with("isMeta", json!(true))),
        aside,
    ] {
        for var in [HARNESS_UNATTENDED, KOTO_UNATTENDED] {
            let env = Env::new();
            let id = env.raise();
            let mut turn = turn.clone();
            turn["sessionId"] = json!(fx::harness());
            install(&[env.header(&id)], &[turn.clone()]);
            let out = pick(&env, &id, &[var], &[]);
            refused_as_unattended(&env, &out, &format!("{var:?} {turn}"));
        }
    }
}

/// The unattended refusal comes first, whichever check would also have
/// failed.
#[test]
fn an_unattended_session_keeps_its_refusal_for_a_turn_it_cant_take() {
    let later = || turn("P3", 3, "something else", stated_labels());
    let hook = || turn("P2", 2, "hook says", json!({"rowSource": "hook"}));
    type Rows = Vec<Value>;
    let records: [(&str, Rows); 5] = [
        (
            "not stated and not the latest",
            vec![turn("P2", 2, REPLY, typed_labels()), later()],
        ),
        ("not in the record", vec![later()]),
        (
            "stated and typed",
            vec![
                turn("P2", 2, REPLY, stated_labels()),
                turn("P2", 2, REPLY, typed_labels()),
            ],
        ),
        (
            "stated, with a hook's row",
            vec![turn("P2", 2, REPLY, stated_labels()), hook()],
        ),
        (
            "a record koto can't read",
            vec![json!({"type":"user","promptId":"P2"})],
        ),
    ];
    for (what, rows) in records {
        let env = Env::new();
        let id = env.raise();
        let rows: Rows = rows
            .into_iter()
            .map(|mut row| {
                row["sessionId"] = json!(fx::harness());
                row
            })
            .collect();
        install(&[env.header(&id)], &rows);
        let out = pick(&env, &id, &[HARNESS_UNATTENDED], &[]);
        refused_as_unattended(&env, &out, what);
    }

    let env = Env::new();
    let id = env.raise();
    let out = pick(&env, &id, &[HARNESS_UNATTENDED], &[]);
    refused_as_unattended(&env, &out, "no record");
}

/// A stated turn has passed the unattended refusal: what's wrong with it
/// beyond that is named by its own check.
#[test]
fn an_unattended_session_names_the_check_a_stated_reply_fails() {
    let stated = |pid: &str, index: u64| turn(pid, index, REPLY, stated_labels());
    let mut old = stated("P2", 2);
    let long_ago = json!("2020-01-01T00:00:00.000Z");
    old["timestamp"] = long_ago.clone();
    let later = turn("P3", 3, "something else", stated_labels());
    let unnamed = said("Shall I go on?");
    for (rows, check) in [
        (vec![stated("P2", 1)], "'opening' check"),
        (vec![stated("P2", 2), later], "'latest' check"),
        (vec![old], "'window' check"),
        (
            vec![stated("P9", 2), unnamed, stated("P2", 3)],
            "'named' check",
        ),
    ] {
        let env = Env::new();
        let id = env.raise();
        let rows: Vec<Value> = rows
            .into_iter()
            .map(|mut row| {
                row["sessionId"] = json!(fx::harness());
                // Every other turn starts after the question was raised.
                if row["timestamp"] != long_ago {
                    row["timestamp"] = json!(fx::now());
                }
                row
            })
            .collect();
        install(&[env.header(&id)], &rows);
        for vars in [&[HARNESS_UNATTENDED][..], &[KOTO_UNATTENDED][..], &[][..]] {
            let out = pick(&env, &id, vars, &[]);
            refused(&env, &out, 0, check);
            assert_eq!(out.json()["code"], "prompt_unverified", "{check}");
        }
    }
}

#[test]
fn a_secret_shaped_reply_is_refused() {
    let env = Env::new();
    let id = env.raise();
    let typed = format!("defer it, and use ghp_{} for the push", "x".repeat(30));
    install(&[env.header(&id)], &[turn("P2", 2, &typed, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(&typed),
        &["--option", "Defer it"],
    );
    refused(&env, &out, 0, "'secret' check");
    assert!(!out.all().contains("ghp_"), "the refusal echoed the secret");
}

#[test]
fn the_words_come_from_standard_input_or_a_file() {
    let typed = "defer part 3, but keep the issue open";
    {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, typed, typed_labels())]);
        let out = env.answer_with(
            RAISER,
            &id,
            "person:owner",
            "P2",
            &digest(typed),
            &["--words-file", "-"],
            &[],
            Some(typed),
        );
        assert_eq!(out.code, 0, "{}", out.all());
        assert_eq!(out.json()["decision"]["subject"]["text"], typed);
    }
    {
        let env = Env::new();
        let id = env.raise();
        install(&[env.header(&id)], &[turn("P2", 2, typed, typed_labels())]);
        let file = env.root.join("words.txt");
        std::fs::write(&file, format!("{typed}\n")).unwrap();
        let out = env.answer(
            &id,
            "person:owner",
            "P2",
            &digest(typed),
            &["--words-file", file.to_str().unwrap()],
        );
        assert_eq!(out.code, 0, "{}", out.all());
        assert_eq!(out.json()["decision"]["subject"]["text"], typed);
    }
}

#[test]
fn a_turn_an_earlier_answer_cites_is_refused() {
    // The first answer's note is lost, so on this host it reads as a
    // remote session's answer and no longer closes the question. The same
    // turn still can't answer it a second time.
    let env = Env::new();
    let id = env.raise();
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let first = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(first.code, 0, "{}", first.all());
    std::fs::remove_file(
        env.root
            .join("sessions")
            .join(ANSWERER)
            .join("koto-verified-here"),
    )
    .unwrap();
    assert_eq!(
        env.open_to_owner(),
        1,
        "the unverified answer doesn't close it"
    );
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Keep it"],
    );
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), 1, "a refusal wrote an entry");
    assert_eq!(env.notes(), 0, "a refusal wrote a verified-here note");
    let message = out.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains("'turn-reused' check"), "{message}");
}

#[test]
fn an_older_reader_that_drops_the_typed_evidence_reads_it_unverified() {
    // With no signing key the answer reads verified here only by this
    // host's note, sealed over the answer as stored. An older koto parses
    // the answer without `typed`; the answer it then seals isn't the one
    // noted, so it reads the answer as a remote session's: it fails closed.
    use koto_session_reader::decisions::body::DecisionBody;
    use koto_session_reader::decisions::prompt::note_line;
    let env = Env::new();
    let id = env.raise();
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.json()["decision"]["unsigned"], "no_key");
    let stored = out.json()["decision"].clone();
    let host_hex = std::fs::read_to_string(env.root.join("home").join("host-id")).unwrap();
    let host: [u8; 32] = hex_bytes(host_hex.trim()).try_into().unwrap();
    let note = std::fs::read_to_string(
        env.root
            .join("sessions")
            .join(ANSWERER)
            .join("koto-verified-here"),
    )
    .unwrap();
    let current: DecisionBody = serde_json::from_value(stored.clone()).unwrap();
    assert!(note
        .lines()
        .any(|l| l == note_line(&host, ANSWERER, &current)));
    let mut older = stored;
    older["prompt"].as_object_mut().unwrap().remove("typed");
    let older: DecisionBody = serde_json::from_value(older).unwrap();
    assert!(!note
        .lines()
        .any(|l| l == note_line(&host, ANSWERER, &older)));
}

#[test]
fn a_typed_answer_reads_as_typed_turn_evidence() {
    let env = Env::new();
    let id = env.raise();
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let answer = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &answer]).json();
    assert_eq!(shown["evidence"], "typed-turn");
}

fn hex_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn a_test_account_home_naming_no_usable_directory_is_ignored() {
    // The debug build reads KOTO_TEST_ACCOUNT_HOME only when it names an
    // existing absolute directory. Otherwise it reads the account database's
    // home, never $HOME, so the record installed under the stand-in home
    // (and a copy under the command's $HOME) is not found.
    let env = Env::new();
    let id = env.raise();
    install(&[env.header(&id)], &[turn("P2", 2, REPLY, typed_labels())]);
    let stand_in = koto_command::test_account_home();
    let in_home = env
        .root
        .join("home/.claude/projects/p")
        .join(format!("{}.jsonl", fx::harness()));
    std::fs::create_dir_all(in_home.parent().unwrap()).unwrap();
    std::fs::copy(fx::record_path(&fx::harness()), &in_home).unwrap();
    let file = env.root.join("not-a-dir");
    std::fs::write(&file, "x").unwrap();
    let missing = stand_in.join("missing");
    let file = file.display().to_string();
    let missing = missing.display().to_string();
    for value in [missing.as_str(), file.as_str(), "relative/home", ""] {
        let out = env.answer_with(
            RAISER,
            &id,
            "person:owner",
            "P2",
            &digest(REPLY),
            &["--option", "Defer it"],
            &[(koto_command::TEST_ACCOUNT_HOME, value)],
            None,
        );
        assert_ne!(out.code, 0, "{value:?}: {}", out.all());
        assert_eq!(env.entries(), 0, "{value:?}: a refusal wrote an entry");
    }
    assert_eq!(env.open_to_owner(), 1);
}

/// Write the record: the opening turn, the session's message `message`,
/// then `later`.
fn install_said(message: &str, later: &[Value]) {
    let text = format!(
        "{}\n{}\n{}\n",
        turn("P1", 1, "the brief", typed_labels()),
        said(message),
        later
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
    fx::install(&fx::harness(), &text);
}

#[test]
fn an_option_the_message_did_not_put_is_refused() {
    // The message names the question but not the option picked, or names
    // it only inside a longer word.
    for message in [
        "Waiting on you: {h}. Should part 3 wait?",
        "Waiting on you: {h}. Defer items or keep them?",
    ] {
        let env = Env::new();
        let id = env.raise();
        let header = env.header(&id);
        install_said(
            &message.replace("{h}", &header),
            &[turn("P2", 2, REPLY, typed_labels())],
        );
        let out = env.answer(
            &id,
            "person:owner",
            "P2",
            &digest(REPLY),
            &["--option", "Defer it"],
        );
        refused(&env, &out, 0, "'offered' check");
        // It says to ask again, never to record the reply as the person's
        // words, which carry no option check.
        assert!(out.all().contains("ask the person again"), "{}", out.all());
        assert!(!out.all().contains("--words"), "{}", out.all());
        assert_eq!(env.open_to_owner(), 1, "{message}");
    }
}

#[test]
fn an_option_the_message_put_in_any_case_is_accepted() {
    let env = Env::new();
    let id = env.raise();
    let header = env.header(&id);
    install_said(
        &format!("{header}: should we DEFER IT, or keep it?"),
        &[turn("P2", 2, REPLY, typed_labels())],
    );
    let out = env.answer(
        &id,
        "person:owner",
        "P2",
        &digest(REPLY),
        &["--option", "Defer it"],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(env.open_to_owner(), 0);
}
