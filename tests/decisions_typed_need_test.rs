//! Integration tests for a typed need: an `escalate` raised with
//! `--need-file`, whose subject carries `need_kind` and `options` with
//! their meanings, settled by a person picking an option, with the
//! option's meaning copied onto the answer and reported to the raiser.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory. A person's answer
//! is checked against a harness record installed under the stand-in account
//! home (see `support/prompt_fixture.rs`), as the person-answer tests do.
//! Each refusal asserts its exit code, the field it names and that the
//! store is unchanged.

#![cfg(unix)]

#[path = "support/held_marker.rs"]
mod held_marker;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeSet;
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
const CONTROL: &str = "control";

const QUESTION: &str = "Ship the default?";

fn need() -> Value {
    json!({"need_kind": "ask", "context": "c", "problem": "p", "options": [
        {"label": "yes", "meaning": "confirmed", "reason": "r"},
        {"label": "no", "meaning": "declined", "reason": "r"},
    ]})
}

/// The need's options as the escalate's subject and the content koto
/// builds hold them: label, meaning and reason.
fn options() -> Value {
    need()["options"].clone()
}

/// The need's options as the reads (`show`, the scoped read) list them:
/// label and meaning.
fn listed_options() -> Value {
    let mut options = options();
    for o in options.as_array_mut().unwrap() {
        o.as_object_mut().unwrap().remove("reason");
    }
    options
}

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
        env.init(CONTROL);
        env
    }

    fn run_full(&self, harness: Option<&str>, args: &[&str], stdin: Option<&str>) -> Out {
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

    fn run(&self, args: &[&str]) -> Out {
        self.run_full(None, args, None)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    fn init(&self, name: &str) {
        let template = self.root.join("work.md");
        self.ok(&["init", name, "--template", template.to_str().unwrap()]);
    }

    fn write_need(&self, need: &Value) -> PathBuf {
        let path = self.root.join("need.json");
        std::fs::write(&path, serde_json::to_vec(need).unwrap()).unwrap();
        path
    }

    /// The raise of the walkthrough, with `need_file` as the `--need-file`
    /// argument and `extra` flags added.
    fn raise_args(need_file: &str, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            "decisions",
            "record",
            RAISER,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &format!("question={QUESTION}"),
            "--subject",
            "text=the default ships unless the owner says otherwise",
            "--subject",
            "recipient=person:owner",
            "--need-file",
            need_file,
            "--by",
            "session",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        args
    }

    /// Record an undecided attempt in the raiser; the `--basis` naming it.
    fn attempt(&self) -> String {
        let id = self
            .ok(&[
                "decisions",
                "record",
                RAISER,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                "what=could not decide whether to ship the default",
                "--subject",
                "result=undecided",
                "--by",
                "session",
            ])
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        format!("{RAISER}:{id}")
    }

    /// Raise the `yes`/`no` ask need from a file, citing an undecided
    /// attempt recorded first; its id.
    fn raise_need(&self) -> String {
        let file = self.write_need(&need());
        let basis = self.attempt();
        let args = Self::raise_args(file.to_str().unwrap(), &["--basis", &basis]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.ok(&args).json();
        out["id"].as_str().unwrap().to_string()
    }

    /// Raise a question the way koto took one before typed needs: no
    /// need file, its content written by the raiser. A question to a
    /// person cites an undecided attempt recorded first.
    fn raise_plain(&self, recipient: &str, labels: &[&str]) -> String {
        let basis = recipient.starts_with("person:").then(|| self.attempt());
        let labels: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
        let content = fx::content(QUESTION, &labels);
        let packet = format!("packet={}", fx::packet(&content));
        let recipient = format!("recipient={recipient}");
        let mut args = vec![
            "decisions",
            "record",
            RAISER,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=old-style",
            "--subject",
            "text=an old-style question",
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

    fn header(&self, id: &str) -> String {
        self.ok(&["decisions", "show", RAISER, id]).json()["prompt_header"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// A typed answer to question `id` from turn `turn`, with `extra`.
    fn typed(&self, id: &str, turn: &str, digest: &str, extra: &[&str]) -> Out {
        self.typed_with(id, turn, digest, extra, None)
    }

    fn typed_with(
        &self,
        id: &str,
        turn: &str,
        digest: &str,
        extra: &[&str],
        stdin: Option<&str>,
    ) -> Out {
        let typed = format!("{}/{turn}", fx::harness());
        let mut args = vec![
            "decisions",
            "answer",
            RAISER,
            id,
            "--in",
            ANSWERER,
            "--by",
            "person:owner",
            "--typed",
            &typed,
            "--digest",
            digest,
        ];
        args.extend_from_slice(extra);
        self.run_full(Some(fx::harness().as_str()), &args, stdin)
    }

    /// The scoped read of the owner at the raiser.
    fn scoped(&self) -> Value {
        self.ok(&["decisions", "open", "--person", "owner", "--at", RAISER])
            .json()
    }

    /// Every decision file under session `name`'s area, with its bytes.
    fn store_of(&self, name: &str) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(p: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let Ok(rd) = std::fs::read_dir(p) else { return };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.path());
            for e in entries {
                if e.path().is_dir() {
                    walk(&e.path(), out);
                } else if !e.file_name().to_string_lossy().ends_with(".lock") {
                    out.push((e.path(), std::fs::read(e.path()).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(
            &self.root.join("sessions").join(name).join("ctx/koto"),
            &mut out,
        );
        out
    }

    fn store(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all = self.store_of(RAISER);
        all.extend(self.store_of(ANSWERER));
        all
    }
}

fn digest(text: &str) -> String {
    fx::packet(text.as_bytes())
}

fn turn(pid: &str, index: u64, text: &str) -> Value {
    json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "promptId": pid,
        "turnPromptId": pid,
        "turnPosition": {"promptIndex": index, "turnIndex": index},
        "timestamp": fx::now(),
        "message": {"role": "user", "content": text},
        "turnOrigin": "human",
        "origin": {"kind": "human"},
        "promptSource": "typed",
    })
}

fn said(text: &str) -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "timestamp": fx::now(),
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    })
}

/// The harness record: the opening turn, the session putting the question
/// with `header` to the owner with both options, and the owner's reply.
fn install_reply(header: &str, reply: &str) {
    let text = format!(
        "{}\n{}\n{}\n",
        turn("P1", 1, "the brief"),
        said(&format!("Waiting on you: {header}. {QUESTION} yes or no?")),
        turn("P2", 2, reply),
    );
    fx::install(&fx::harness(), &text);
}

/// The `questions` element `koto next` gives the raiser for need `id`.
fn reported(env: &Env, id: &str) -> Value {
    let next = env.ok(&["next", RAISER, "--no-cleanup"]).json();
    next["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("no questions in {next}"))
        .iter()
        .find(|q| q["id"] == id)
        .unwrap_or_else(|| panic!("need {id} not reported: {next}"))
        .clone()
}

/// The parts of a `koto next` response that say how the tick went.
fn tick_shape(v: &Value) -> Value {
    json!({
        "action": v["action"],
        "advanced": v["advanced"],
        "state": v["state"],
        "expects": v["expects"],
        "blocking_conditions": v["blocking_conditions"],
        "error": v["error"],
    })
}

fn refused(out: &Out, field: &str) -> Value {
    assert_eq!(out.code, 2, "{}", out.all());
    let j = out.json();
    assert_eq!(j["code"], "invalid_decision", "{j}");
    assert_eq!(j["field"], field, "{j}");
    j
}

#[test]
fn walkthrough_an_owner_settles_a_typed_ask_by_option_and_the_raiser_reads_the_meaning() {
    let env = Env::new();
    assert!(env.store().is_empty(), "the store starts empty");

    // The raise records and returns its id.
    let id = env.raise_need();
    assert!(!id.is_empty());

    // The raiser's next tick goes as an untouched session's does.
    let raiser = env.ok(&["next", RAISER, "--no-cleanup"]).json();
    let control = env.ok(&["next", CONTROL, "--no-cleanup"]).json();
    assert_eq!(tick_shape(&raiser), tick_shape(&control));
    assert!(raiser.get("questions").is_none(), "{raiser}");

    // `show` prints the need's kind and its options with their meanings.
    let shown = env.ok(&["decisions", "show", RAISER, &id]).json();
    assert_eq!(shown["need_kind"], "ask", "{shown}");
    assert_eq!(shown["options"], listed_options(), "{shown}");
    assert_eq!(shown["decision"]["subject"]["need_kind"], "ask");
    assert_eq!(shown["decision"]["subject"]["options"], options());

    // koto built the question content from the need: its context and
    // problem, the question and each option's label, meaning and reason,
    // under the hash the escalate carries.
    let identity = format!(
        "{}/{id}",
        shown["decision"]["session"]["id"].as_str().unwrap()
    );
    let content = env.ok(&["decisions", "content", "read", &identity]);
    assert_eq!(
        fx::packet(content.stdout.as_bytes()),
        shown["decision"]["subject"]["packet"].as_str().unwrap()
    );
    let content: Value = serde_json::from_str(&content.stdout).unwrap();
    assert_eq!(content["question"], QUESTION);
    assert_eq!(content["options"], options());

    // The owner's scoped read lists it with its kind and options, keeping
    // its top-level shape and the item's lifecycle `kind`.
    let read = env.scoped();
    let keys: BTreeSet<&str> = read
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from(["v", "covered", "items", "unread", "limits"]),
        "{read}"
    );
    assert_eq!(read["limits"], json!([]), "{read}");
    let items = read["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{read}");
    assert_eq!(items[0]["identity"], identity.as_str());
    assert_eq!(items[0]["kind"], "open");
    assert_eq!(items[0]["need_kind"], "ask");
    assert_eq!(items[0]["options"], listed_options());
    assert_eq!(items[0]["waiting_on"], "person:owner");
    assert_eq!(items[0]["raised_by"], RAISER);

    // The owner answers by option, in a reply they typed.
    let reply = "no";
    install_reply(&env.header(&id), reply);
    let out = env.typed(&id, "P2", &digest(reply), &["--option", "no"]);
    assert_eq!(out.code, 0, "{}", out.all());
    let answer = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &answer]).json();
    assert_eq!(shown["option"], "no", "{shown}");
    assert_eq!(shown["meaning"], "declined", "{shown}");
    assert_eq!(shown["decision"]["subject"]["text"], "no");
    assert_eq!(shown["decision"]["subject"]["option"], "no");
    assert_eq!(shown["decision"]["subject"]["meaning"], "declined");

    // The raiser's next tick reports the need with the option and meaning.
    let q = reported(&env, &id);
    assert_eq!(q["need_kind"], "ask", "{q}");
    assert_eq!(q["option"], "no", "{q}");
    assert_eq!(q["meaning"], "declined", "{q}");
    assert_eq!(q["state"], "answered");
    assert_eq!(q["answer"]["text"], "no");
    assert_eq!(q["identity"], identity.as_str());

    // Settled, it leaves the owner's read.
    assert!(env.scoped()["items"].as_array().unwrap().is_empty());
}

#[test]
fn a_need_read_from_standard_input_is_the_need_the_file_form_records() {
    let env = Env::new();
    let from_file = env.raise_need();
    let basis = env.attempt();
    let args = Env::raise_args("-", &["--basis", &basis]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let need = serde_json::to_string(&need()).unwrap();
    let out = env.run_full(None, &args, Some(&need));
    assert_eq!(out.code, 0, "{}", out.all());
    let from_stdin = out.json()["id"].as_str().unwrap().to_string();
    let subject =
        |id: &str| env.ok(&["decisions", "show", RAISER, id]).json()["decision"]["subject"].clone();
    assert_eq!(subject(&from_file), subject(&from_stdin));
    assert_eq!(subject(&from_stdin)["options"], options());
}

#[test]
fn a_prompt_answer_picking_no_records_the_option_and_its_meaning() {
    let env = Env::new();
    let id = env.raise_need();
    let header = env.header(&id);
    let mut lines = fx::lines("accepted");
    {
        let qs = fx::questions_mut(&mut lines);
        qs[0]["question"] = json!(QUESTION);
        qs[0]["options"] = json!([
            {"label": "yes", "description": "confirmed"},
            {"label": "no", "description": "declined"},
        ]);
    }
    lines[1]["toolUseResult"]["answers"] = json!({ QUESTION: "no" });
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&header]),
    );
    let pointer = format!("{}/{}/1", fx::harness(), fx::CALL);
    let out = env.run_full(
        Some(fx::harness().as_str()),
        &[
            "decisions",
            "answer",
            RAISER,
            &id,
            "--in",
            ANSWERER,
            "--by",
            "person:owner",
            "--prompt",
            &pointer,
        ],
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let answer = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &answer]).json();
    assert_eq!(shown["option"], "no", "{shown}");
    assert_eq!(shown["meaning"], "declined", "{shown}");
    assert_eq!(shown["decision"]["subject"]["text"], "no");

    let q = reported(&env, &id);
    assert_eq!(q["need_kind"], "ask");
    assert_eq!(q["option"], "no");
    assert_eq!(q["meaning"], "declined");
}

#[test]
fn an_option_the_need_does_not_offer_is_refused_and_the_need_stays_open() {
    let env = Env::new();
    let id = env.raise_need();
    let reply = "maybe";
    install_reply(&env.header(&id), reply);
    let before = env.store();
    let out = env.typed(&id, "P2", &digest(reply), &["--option", "maybe"]);
    let j = refused(&out, "option");
    let message = j["error"].as_str().unwrap();
    assert!(
        message.contains("'yes'") && message.contains("'no'"),
        "{message}"
    );
    assert_eq!(env.store(), before, "a refusal changed the store");
    assert_eq!(env.scoped()["items"].as_array().unwrap().len(), 1);
}

#[test]
fn free_text_on_a_need_with_options_is_refused_on_field_option() {
    let env = Env::new();
    let id = env.raise_need();
    let reply = "no thanks";
    install_reply(&env.header(&id), reply);
    let before = env.store();

    let words = env.typed(&id, "P2", &digest(reply), &["--words", reply]);
    refused(&words, "option");

    let file = env.root.join("words.txt");
    std::fs::write(&file, reply).unwrap();
    let words_file = env.typed(
        &id,
        "P2",
        &digest(reply),
        &["--words-file", file.to_str().unwrap()],
    );
    refused(&words_file, "option");

    let session_text = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &id,
        "--in",
        ANSWERER,
        "--by",
        "session",
        "--text",
        "no",
    ]);
    refused(&session_text, "option");

    assert_eq!(env.store(), before, "a refusal changed the store");
    assert_eq!(env.scoped()["items"].as_array().unwrap().len(), 1);
}

#[test]
fn answering_a_need_that_does_not_exist_keeps_decision_not_found() {
    let env = Env::new();
    env.raise_need();
    let reply = "no";
    install_reply("#none", reply);
    let out = env.typed("000000000099", "P2", &digest(reply), &["--option", "no"]);
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(out.json()["code"], "decision_not_found", "{}", out.all());
}

#[test]
fn need_fields_given_as_subjects_point_at_need_file_and_write_nothing() {
    let env = Env::new();
    for (field, pair) in [
        ("subject.need_kind", "need_kind=ask"),
        ("subject.options", "options=yes,no"),
    ] {
        let out = env.run(&[
            "decisions",
            "record",
            RAISER,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=q",
            "--subject",
            "text=t",
            "--subject",
            "recipient=person:owner",
            "--subject",
            pair,
            "--by",
            "session",
        ]);
        let j = refused(&out, field);
        assert!(j["error"].as_str().unwrap().contains("--need-file"), "{j}");
        assert!(env.store().is_empty(), "a refusal wrote something");
    }
}

#[test]
fn a_typed_need_passed_to_a_session_is_refused_on_to_and_writes_nothing() {
    let env = Env::new();
    let id = env.raise_need();
    let before = env.store_of(RAISER);
    let to = format!("session:{CONTROL}");
    let out = env.run(&[
        "decisions",
        "readdress",
        RAISER,
        &id,
        "--in",
        RAISER,
        "--to",
        &to,
        "--by",
        "session",
    ]);
    let j = refused(&out, "to");
    assert!(
        j["error"].as_str().unwrap().contains("waits on a person"),
        "{j}"
    );
    assert_eq!(env.store_of(RAISER), before, "a refusal wrote something");
}

#[test]
fn a_typed_raise_that_supplies_its_own_packet_is_refused() {
    let env = Env::new();
    let file = env.write_need(&need());
    let packet = format!("packet={}", fx::packet(b"other content"));
    let args = Env::raise_args(file.to_str().unwrap(), &["--subject", &packet]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    refused(&env.run(&args), "subject.packet");
    assert!(env.store().is_empty(), "a refusal wrote something");
}

#[test]
fn a_meaning_outside_the_kind_or_the_set_is_refused_on_its_option() {
    let env = Env::new();
    for meaning in ["done", "maybe"] {
        let file = env.write_need(&json!({"need_kind": "ask", "options": [
            {"label": "yes", "meaning": "confirmed"},
            {"label": "no", "meaning": meaning},
        ]}));
        let args = Env::raise_args(file.to_str().unwrap(), &[]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        refused(&env.run(&args), "subject.options[1].meaning");
        assert!(env.store().is_empty(), "a refusal wrote something");
    }
}

#[test]
fn an_old_style_question_reads_as_an_ask_with_every_earlier_field_unchanged() {
    let env = Env::new();
    let old = env.raise_plain("person:owner", &["Defer it", "Keep it"]);

    // The fields each read carried before typed needs, unchanged in name;
    // the only additions are the need's kind (and options, which an
    // old-style question has none of), `need`, `recipient`, and where the
    // question was raised.
    let item = env.scoped()["items"][0].clone();
    let keys: BTreeSet<String> = item.as_object().unwrap().keys().cloned().collect();
    let before: BTreeSet<String> = [
        "identity",
        "question",
        "raised_by",
        "machine",
        "age_seconds",
        "waiting_on",
        "raised_by_now",
        "waiting_on_now",
        "kind",
        "raiser_ended",
        "key",
        "links",
        "anomalies",
        "unverified_answers",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let added: BTreeSet<String> = keys.difference(&before).cloned().collect();
    let expected: BTreeSet<String> = [
        "need_kind",
        "need",
        "recipient",
        "raised_in",
        "raised_in_this_home",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(added, expected, "{item}");
    assert!(before.is_subset(&keys), "{item}");
    assert_eq!(item["need_kind"], "ask");
    assert_eq!(item["kind"], "open");
    assert_eq!(item["question"], "an old-style question");
    assert_eq!(item["waiting_on"], "person:owner");

    let listed = env.ok(&["decisions", "open", "--person", "owner"]).json();
    let element = &listed["questions"][0];
    assert_eq!(element["need_kind"], "ask");
    assert!(element.get("options").is_none());
    assert_eq!(element["question"], "old-style");
    assert_eq!(element["need"], "decision");

    let shown = env.ok(&["decisions", "show", RAISER, &old]).json();
    assert_eq!(shown["need_kind"], "ask");
    assert!(shown.get("options").is_none());
    assert!(shown["decision"]["subject"].get("need_kind").is_none());

    // A plain-text typed answer still records and reaches the raiser, with
    // no option and no meaning.
    let reply = "keep it, but trim the scope";
    let text = format!(
        "{}\n{}\n{}\n",
        turn("P1", 1, "the brief"),
        said(&format!(
            "Waiting on you: {}. Defer it or Keep it?",
            env.header(&old)
        )),
        turn("P2", 2, reply),
    );
    fx::install(&fx::harness(), &text);
    let out = env.typed(&old, "P2", &digest(reply), &["--words", reply]);
    assert_eq!(out.code, 0, "{}", out.all());
    let q = reported(&env, &old);
    assert_eq!(q["answer"]["text"], reply);
    assert_eq!(q["need_kind"], "ask");
    assert!(
        q.get("option").is_none() && q.get("meaning").is_none(),
        "{q}"
    );

    // And a session's --text answer to an old-style question addressed to
    // a session still records.
    let to_session = env.raise_plain("session:answerer", &["a", "b"]);
    let out = env.ok(&[
        "decisions",
        "answer",
        RAISER,
        &to_session,
        "--in",
        ANSWERER,
        "--by",
        "session",
        "--text",
        "go with a",
    ]);
    assert_eq!(out.json()["decision"]["subject"]["text"], "go with a");
    let q = reported(&env, &to_session);
    assert_eq!(q["answer"]["text"], "go with a");
    assert!(
        q.get("option").is_none() && q.get("meaning").is_none(),
        "{q}"
    );
}

// ===== A typed reply racing a settle or a program's answer =====

const PROGRAM: &str = "owner-app";

impl Env {
    /// The command [`Env::run_full`] runs, spawned with `envs` set and its
    /// output piped, without waiting for it.
    fn spawn(
        &self,
        harness: Option<&str>,
        envs: &[(&str, &str)],
        args: &[String],
    ) -> std::process::Child {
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
        cmd.envs(envs.iter().copied());
        cmd.args(args);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// The raiser's session id, which a need's identity starts with.
    fn raiser_id(&self, id: &str) -> String {
        self.ok(&["decisions", "show", RAISER, id]).json()["decision"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Raise the `yes`/`no` ask need labelled `label`, citing an undecided
    /// attempt; its id.
    fn raise_labelled(&self, label: &str) -> String {
        let file = self.write_need(&need());
        let basis = self.attempt();
        let l = format!("label={label}");
        let args = Self::raise_args(
            file.to_str().unwrap(),
            &["--basis", &basis, "--subject", &l],
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    /// Every answer stored for need `id`, in the raiser and the answerer.
    fn answers_to(&self, id: &str) -> usize {
        self.store()
            .iter()
            .filter_map(|(_, bytes)| serde_json::from_slice::<Value>(bytes).ok())
            .filter(|v| v["kind"] == "answer" && v["target"]["decision"] == id)
            .count()
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// The program route's answer to need `id`, picking `option`.
fn program_args(id: &str, option: &str) -> Vec<String> {
    strings(&[
        "decisions",
        "answer",
        RAISER,
        id,
        "--by",
        "person:owner",
        "--program",
        PROGRAM,
        "--option",
        option,
    ])
}

/// The typed reply `no` to need `id`, from turn P2 of the record
/// [`install_reply`] put down.
fn typed_args(id: &str) -> Vec<String> {
    let typed = format!("{}/P2", fx::harness());
    strings(&[
        "decisions",
        "answer",
        RAISER,
        id,
        "--in",
        ANSWERER,
        "--by",
        "person:owner",
        "--typed",
        &typed,
        "--digest",
        &digest("no"),
        "--option",
        "no",
    ])
}

/// Race a typed reply to need `id` against `other` with both held at the
/// need's marker until both reach it (`support/held_marker.rs`), so both
/// read the need open before either writes. The loser must be refused as
/// closed on field `id` by the re-check under the marker, never told that
/// another typed answer is being recorded, and the need must hold one
/// answer.
fn typed_race(env: &Env, id: &str, other: &[String], round: usize) {
    // A fresh record for this need, its header and the reply after it.
    let _ = std::fs::remove_file(fx::record_path(&fx::harness()));
    install_reply(&env.header(id), "no");
    let identity = format!("{}/{id}", env.raiser_id(id));
    let arrived = held_marker::arrival_dir(&env.root, &identity);
    let held = held_marker::hold(&env.root.join("home"), &identity);
    let seam = [(held_marker::ARRIVED_ENV, arrived.to_str().unwrap())];
    let harness = fx::harness();
    let mut typed = env.spawn(Some(harness.as_str()), &seam, &typed_args(id));
    let mut other = env.spawn(None, &seam, other);
    let reached = held_marker::await_both(&arrived, &mut typed, &mut other);
    drop(held);
    let outs: Vec<Out> = [typed, other]
        .into_iter()
        .map(|c| {
            let o = c.wait_with_output().unwrap();
            Out {
                code: o.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            }
        })
        .collect();
    let (t, o) = (&outs[0], &outs[1]);
    assert_eq!(
        reached,
        2,
        "round {round}: both writers reach the marker before it is released\n{}\n{}",
        t.all(),
        o.all()
    );
    let (won, lost) = match (t.code, o.code) {
        (0, _) => (t, o),
        (_, 0) => (o, t),
        _ => panic!("round {round}: neither won\n{}\n{}", t.all(), o.all()),
    };
    assert_eq!(won.code, 0, "round {round}");
    let j = refused(lost, "id");
    let message = j["error"].as_str().unwrap();
    assert!(message.contains("already closed"), "round {round}: {j}");
    assert!(
        !message.contains("another typed answer"),
        "round {round}: {j}"
    );
    assert_eq!(env.answers_to(id), 1, "round {round}");
}

#[test]
fn a_typed_reply_racing_a_program_answer_loses_as_closed_20_times() {
    let env = Env::new();
    for round in 0..20 {
        let id = env.raise_need();
        typed_race(&env, &id, &program_args(&id, "yes"), round);
    }
}

/// A typed reply answers only an open question, so it is refused once a
/// program answered by a label only the question's content offers.
#[test]
fn a_typed_reply_after_a_programs_answer_by_the_contents_option_is_refused() {
    let env = Env::new();
    let id = env.raise_plain("person:owner", &["yes", "no"]);
    let args = program_args(&id, "yes");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    env.ok(&args);

    install_reply(&env.header(&id), "no");
    let before = env.store();
    let out = env.typed(&id, "P2", &digest("no"), &["--option", "no"]);
    assert_eq!(out.code, 2, "{}", out.all());
    let refusal = out.json();
    assert_eq!(refusal["field"], "id", "{refusal}");
    assert!(
        refusal["error"]
            .as_str()
            .unwrap()
            .contains("already closed"),
        "{refusal}"
    );
    assert_eq!(env.store(), before, "a refusal wrote something");
}

#[test]
fn a_typed_reply_racing_the_raisers_settle_loses_as_closed_20_times() {
    let env = Env::new();
    // A counted person answer under the same label: the settle's basis.
    let first = env.raise_labelled("race");
    let out = env.run(
        &program_args(&first, "yes")
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let basis = format!("{RAISER}:{}", out.json()["id"].as_str().unwrap());
    for round in 0..20 {
        let id = env.raise_labelled("race");
        let settle = strings(&[
            "decisions",
            "answer",
            RAISER,
            &id,
            "--in",
            RAISER,
            "--outcome",
            "settled",
            "--option",
            "yes",
            "--basis",
            &basis,
            "--by",
            "session",
        ]);
        typed_race(&env, &id, &settle, round);
    }
}
