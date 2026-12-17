//! Integration tests for `koto decisions raised <session>`: every need a
//! session's run raised and what became of it, read without `koto next`.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory. A person's answer
//! is checked against a harness record installed under the stand-in account
//! home (see `support/prompt_fixture.rs`), as the person-answer tests do.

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
const CONTROL: &str = "control";

/// The question of the ask need the owner answers by option.
const ASK: &str = "Ship the default?";

/// The need file of a typed need of `kind`, with two options whose
/// meanings the kind allows, each with a reason, and the context and
/// problem a person reads.
fn need_of_kind(kind: &str) -> Value {
    let options = match kind {
        "ask" => json!([
            {"label": "yes", "meaning": "confirmed", "reason": "r"},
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

/// The options of a need of `kind` as the reads list them: label and
/// meaning, without the reason the need file gives the person.
fn listed_options(kind: &str) -> Value {
    let mut options = need_of_kind(kind)["options"].clone();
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

/// A raised need: its session, id and the session's id.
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
        let env = Env {
            _records: fx::Records::new(),
            _tmp: tmp,
            root,
        };
        env.init(RAISER, &[]);
        env.init(ANSWERER, &[]);
        env.init(CONTROL, &[]);
        env
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn run_with(&self, harness: Option<&str>, args: &[&str]) -> Out {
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
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        let output = cmd.args(args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_with(None, args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run(args);
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    fn init(&self, name: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    fn rec(name: &str, out: &Value) -> Rec {
        Rec {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        }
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

    /// The `--basis` a raise to `recipient` of a need of `kind` cites: an
    /// undecided attempt recorded first in `name`, when the need reaches a
    /// person and isn't an action.
    fn basis_for(&self, name: &str, kind: &str, recipient: &str) -> Option<String> {
        (recipient.starts_with("person:") && kind != "action").then(|| self.attempt(name))
    }

    /// Raise a typed need of `kind` in `name` to `recipient`, asking
    /// `question`, through `--need-file`.
    fn raise_kind(&self, name: &str, question: &str, kind: &str, recipient: &str) -> Rec {
        let file = self.root.join(format!("need-{name}-{kind}.json"));
        std::fs::write(&file, serde_json::to_vec(&need_of_kind(kind)).unwrap()).unwrap();
        let basis = self.basis_for(name, kind, recipient);
        let q = format!("question={question}");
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
            "text=what about it?",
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
        Self::rec(name, &out)
    }

    /// Raise a question the way koto took one before typed needs.
    fn escalate(&self, name: &str, question: &str, recipient: &str) -> Rec {
        let q = format!("question={question}");
        let r = format!("recipient={recipient}");
        let out = self
            .ok(&[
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
                "text=what about it?",
                "--subject",
                &r,
                "--by",
                "session",
            ])
            .json();
        Self::rec(name, &out)
    }

    /// A raise to a person whose content is a question prompt's, so a
    /// person can answer it through `--prompt`; with its prompt header.
    fn raise_for_prompt(&self, name: &str, recipient: &str) -> (Rec, String) {
        let lines = fx::lines("accepted");
        let (shown, labels) = fx::shown(&lines, 1);
        let content = fx::content(&shown, &labels);
        let basis = self.basis_for(name, "ask", recipient);
        let r = format!("recipient={recipient}");
        let packet = format!("packet={}", fx::packet(&content));
        let mut args = vec![
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=prompted",
            "--subject",
            "text=a prompted question",
            "--subject",
            &r,
            "--subject",
            &packet,
            "--by",
            "session",
        ];
        if let Some(basis) = &basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        let out = self.ok(&args).json();
        let rec = Self::rec(name, &out);
        let file = self.root.join(format!("content-{}", rec.id));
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
        let header = self.ok(&["decisions", "show", name, &rec.id]).json()["prompt_header"]
            .as_str()
            .unwrap()
            .to_string();
        (rec, header)
    }

    /// A person's answer to `q` through the question prompt, in
    /// `in_session`; its id.
    fn prompt_answer(&self, q: &Rec, header: &str, in_session: &str) -> String {
        let harness = fx::harness();
        fx::install(
            &harness,
            &fx::render(&fx::lines("accepted"), &harness, &[header]),
        );
        let pointer = format!("{harness}/{}/1", fx::CALL);
        let out = self.run_with(
            Some(harness.as_str()),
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
        assert_eq!(out.code, 0, "{}", out.all());
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// The owner answers the ask need `q` by option `no`, in a reply they
    /// typed, recorded in the answering session; the answer's id.
    fn typed_option(&self, q: &Rec) -> String {
        let header = self.ok(&["decisions", "show", &q.session, &q.id]).json()["prompt_header"]
            .as_str()
            .unwrap()
            .to_string();
        let reply = "no";
        let text = format!(
            "{}\n{}\n{}\n",
            turn("P1", 1, "the brief"),
            said(&format!("Waiting on you: {header}. {ASK} yes or no?")),
            turn("P2", 2, reply),
        );
        fx::install(&fx::harness(), &text);
        let typed = format!("{}/P2", fx::harness());
        let digest = fx::packet(reply.as_bytes());
        let out = self.run_with(
            Some(fx::harness().as_str()),
            &[
                "decisions",
                "answer",
                &q.session,
                &q.id,
                "--in",
                ANSWERER,
                "--by",
                "person:owner",
                "--typed",
                &typed,
                "--digest",
                &digest,
                "--option",
                "no",
            ],
        );
        assert_eq!(out.code, 0, "{}", out.all());
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// A session's free-text answer to `q` from `in_session`; its id.
    fn session_answer(&self, q: &Rec, in_session: &str, text: &str) -> String {
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--text",
            text,
            "--by",
            "session",
        ])
        .json()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// The raiser settles `q` itself, from the evidence a question waiting
    /// on a session takes.
    fn settle(&self, q: &Rec) {
        let evidence = format!("event:{}:1", q.session);
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "settled",
            "--text",
            "settled",
            "--evidence",
            &evidence,
            "--by",
            "session",
        ]);
    }

    /// The raiser withdraws `q`.
    fn withdraw(&self, q: &Rec) {
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "withdrawn",
            "--reason",
            "no longer needed",
            "--by",
            "session",
        ]);
    }

    /// `koto decisions raised <name> --format v1`, the whole read.
    fn raised(&self, name: &str) -> Value {
        self.ok(&["decisions", "raised", name, "--format", "v1"])
            .json()
    }

    /// The `questions` array `koto next` gives `name`.
    fn reported(&self, name: &str) -> Vec<Value> {
        self.ok(&["next", name, "--no-cleanup"]).json()["questions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Rewrite stored decision `id` of session `name` with `edit`: a record
    /// the write path would refuse.
    fn plant(&self, name: &str, dir: &str, id: &str, edit: impl FnOnce(&mut Value)) {
        let path = self.decision_path(name, dir, id);
        let mut body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut body);
        std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    /// Where decision `id` of session `name` is stored: under
    /// `koto/decisions/` for its own, else in the aimed area named `dir`.
    fn decision_path(&self, name: &str, dir: &str, id: &str) -> PathBuf {
        let base = self.sessions().join(name).join("ctx/koto");
        if dir.is_empty() {
            base.join("decisions").join(id)
        } else {
            base.join("aimed").join(dir).join(id)
        }
    }

    /// Every file under the store, lock files aside, with its bytes.
    fn store(&self) -> Vec<(PathBuf, Vec<u8>)> {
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
        walk(&self.sessions(), &mut out);
        out
    }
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

/// The element of `needs` for `q`, by its identity.
fn need<'a>(needs: &'a [Value], q: &Rec) -> &'a Value {
    needs
        .iter()
        .find(|e| e["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{} not listed in {needs:?}", q.identity()))
}

fn needs(read: &Value) -> Vec<Value> {
    read["needs"].as_array().unwrap().clone()
}

/// The keys of an element, sorted.
fn keys(e: &Value) -> Vec<String> {
    let mut k: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn sorted(list: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    k.sort();
    k
}

#[test]
fn one_run_lists_every_kind_of_need_each_in_the_state_its_record_puts_it_in() {
    let env = Env::new();
    let ask = env.raise_kind(RAISER, ASK, "ask", "person:owner");
    let action = env.raise_kind(RAISER, "Rotate the key", "action", "person:owner");
    let check = env.raise_kind(RAISER, "Is the count right?", "check", "person:owner");
    let review = env.raise_kind(RAISER, "Review the draft", "review", "person:owner");
    let untyped = env.escalate(RAISER, "Which database?", "session:control");
    let answered = env.escalate(RAISER, "Which queue?", "session:answerer");

    // Before anything closes them, all five read open.
    let read = env.raised(RAISER);
    assert_eq!(read["v"], 1, "{read}");
    assert_eq!(read["session"], RAISER);
    let list = needs(&read);
    assert_eq!(list.len(), 6, "{read}");
    for e in &list {
        assert_eq!(e["state"], "open", "{e}");
        assert!(e.get("closed_at").is_none(), "{e}");
    }

    let answer = env.typed_option(&ask);
    env.withdraw(&check);
    env.settle(&untyped);
    env.session_answer(&answered, ANSWERER, "SQS");

    let before = env.store();
    let list = needs(&env.raised(RAISER));
    assert_eq!(env.store(), before, "the read wrote nothing");
    assert_eq!(list.len(), 6);

    // Answered by option: settled, with the option, its meaning, the
    // decider and the reading koto next's report gives the same answer.
    let e = need(&list, &ask);
    assert_eq!(e["session"], RAISER);
    assert_eq!(e["id"], ask.id.as_str());
    assert_eq!(e["question"], ASK);
    assert_eq!(e["need_kind"], "ask");
    assert_eq!(e["options"], listed_options("ask"));
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["option"], "no", "{e}");
    assert_eq!(e["meaning"], "declined", "{e}");
    assert!(e["closed_at"].is_string(), "{e}");
    let shown = env.ok(&["decisions", "show", ANSWERER, &answer]).json();
    assert_eq!(e["closed_at"], shown["decision"]["time"]);
    let reported = env.reported(RAISER);
    let r = reported
        .iter()
        .find(|q| q["id"] == ask.id.as_str())
        .unwrap_or_else(|| panic!("not reported: {reported:?}"));
    assert_eq!(e["decider"], r["answer"]["decider"], "{e}\n{r}");
    assert_eq!(e["decider"]["kind"], "person", "{e}");
    assert_eq!(e["reading"], r["answer"]["reading"], "{e}\n{r}");
    assert!(e["reading"].is_string(), "{e}");
    assert_eq!(e["option"], r["option"]);
    assert_eq!(e["meaning"], r["meaning"]);

    // Nothing closed it: open, with no closing fields.
    let e = need(&list, &action);
    assert_eq!(e["need_kind"], "action");
    assert_eq!(e["state"], "open");
    assert_eq!(
        keys(e),
        sorted(&[
            "identity",
            "session",
            "id",
            "question",
            "need_kind",
            "options",
            "state"
        ]),
        "{e}"
    );

    // Still open.
    let e = need(&list, &review);
    assert_eq!(e["need_kind"], "review");
    assert_eq!(e["state"], "open");

    // Withdrawn by the raiser.
    let e = need(&list, &check);
    assert_eq!(e["need_kind"], "check");
    assert_eq!(e["state"], "withdrawn", "{e}");
    assert!(e["closed_at"].is_string());
    for absent in ["option", "meaning", "decider", "reading"] {
        assert!(e.get(absent).is_none(), "{absent}: {e}");
    }

    // An untyped question reads as an ask with no options; the raiser's
    // own settle reads settled, with no option or meaning.
    let e = need(&list, &untyped);
    assert_eq!(e["need_kind"], "ask");
    assert!(e.get("options").is_none(), "{e}");
    assert_eq!(e["state"], "settled", "{e}");
    assert!(e["closed_at"].is_string());
    for absent in ["option", "meaning", "decider", "reading"] {
        assert!(e.get(absent).is_none(), "{absent}: {e}");
    }

    // A session's free-text answer settles it with its decider and no
    // reading, option or meaning.
    let e = need(&list, &answered);
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["decider"]["kind"], "session", "{e}");
    for absent in ["option", "meaning", "reading"] {
        assert!(e.get(absent).is_none(), "{absent}: {e}");
    }
}

#[test]
fn a_free_text_answer_an_older_koto_accepted_reads_settled_with_no_meaning() {
    let env = Env::new();
    // A need with options, answered by a person in free text: the write
    // path refuses that now, so the need is planted on the question after
    // its answer.
    let (q, header) = env.raise_for_prompt(RAISER, "person:owner");
    env.prompt_answer(&q, &header, ANSWERER);
    env.plant(RAISER, "", &q.id, |body| {
        body["subject"]["need_kind"] = json!("check");
        body["subject"]["options"] = need_of_kind("check")["options"].clone();
    });

    let list = needs(&env.raised(RAISER));
    let e = need(&list, &q);
    assert_eq!(e["need_kind"], "check", "{e}");
    assert_eq!(e["state"], "settled", "{e}");
    assert!(e["closed_at"].is_string());
    assert!(e.get("meaning").is_none(), "{e}");
    assert!(e.get("option").is_none(), "{e}");
}

#[test]
fn a_cited_answer_still_lists_and_the_next_report_keeps_its_citation_rule() {
    let env = Env::new();
    let q = env.escalate(RAISER, "Which database?", "session:answerer");
    let answer = env.session_answer(&q, ANSWERER, "SQLite");
    let before = env.reported(RAISER);
    assert_eq!(before.len(), 1, "{before:?}");

    let basis = format!("{ANSWERER}:{answer}");
    env.ok(&[
        "decisions",
        "record",
        RAISER,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=database",
        "--basis",
        &basis,
        "--by",
        "session",
    ]);
    // koto next stops reporting a cited answer, as it always has.
    assert!(env.reported(RAISER).is_empty());
    // The raised read lists it still, settled.
    let list = needs(&env.raised(RAISER));
    assert_eq!(list.len(), 1);
    assert_eq!(need(&list, &q)["state"], "settled");
}

#[test]
fn an_answer_this_host_cannot_verify_carries_the_reading_the_next_report_gives() {
    let env = Env::new();
    // Raised to a session; a person answers it there, and this host's note
    // in the holder is gone, so the answer reads as a remote session's.
    let (q, header) = env.raise_for_prompt(RAISER, "session:answerer");
    env.prompt_answer(&q, &header, ANSWERER);
    std::fs::remove_file(env.sessions().join(ANSWERER).join("koto-verified-here")).unwrap();

    let reported = env.reported(RAISER);
    assert_eq!(reported.len(), 1, "{reported:?}");
    let r = &reported[0];
    let list = needs(&env.raised(RAISER));
    let e = need(&list, &q);
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["reading"], r["answer"]["reading"], "{e}\n{r}");
    assert_eq!(e["reading"], "a remote session's answer", "{e}");
    assert_eq!(e["decider"], r["answer"]["decider"]);
}

#[test]
fn a_successor_lists_its_predecessors_needs_and_the_predecessor_only_its_own() {
    let env = Env::new();
    env.init("a", &[]);
    let first = env.raise_kind("a", "first", "action", "person:owner");
    env.init("s", &["--continues", "a", "--supersede"]);
    let second = env.raise_kind("s", "second", "check", "person:owner");

    let from_s = needs(&env.raised("s"));
    let mut got: Vec<String> = from_s
        .iter()
        .map(|e| e["identity"].as_str().unwrap().to_string())
        .collect();
    got.sort();
    let mut want = vec![first.identity(), second.identity()];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(need(&from_s, &first)["session"], "a");
    assert_eq!(need(&from_s, &second)["session"], "s");

    let from_a = needs(&env.raised("a"));
    assert_eq!(from_a.len(), 1, "{from_a:?}");
    assert_eq!(from_a[0]["identity"], first.identity().as_str());
}

#[test]
fn a_session_that_raised_nothing_reads_empty_and_an_unknown_one_is_refused() {
    let env = Env::new();
    let out = env.ok(&["decisions", "raised", CONTROL, "--format", "v1"]);
    assert_eq!(
        out.json(),
        json!({"v": 1, "session": CONTROL, "needs": []}),
        "{}",
        out.all()
    );
    // --format is optional, as on decisions open.
    assert_eq!(
        env.ok(&["decisions", "raised", CONTROL]).json()["needs"],
        json!([])
    );

    let before = env.store();
    let out = env.run(&["decisions", "raised", "nobody", "--format", "v1"]);
    assert_ne!(out.code, 0, "{}", out.all());
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(out.json()["error"].as_str().unwrap().contains("nobody"));

    // Like the other v1-only decisions reads, --format text is refused.
    let out = env.run(&["decisions", "raised", CONTROL, "--format", "text"]);
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(out.json()["field"], "format");
    let open = env.run(&["decisions", "open", "--at", CONTROL, "--format", "text"]);
    assert_eq!(open.code, out.code);
    assert_eq!(env.store(), before, "nothing was written");
}

#[test]
fn a_mooted_need_reads_in_its_own_state() {
    let env = Env::new();
    let q = env.raise_kind(RAISER, "Rotate the key", "action", "person:owner");
    let out = env.ok(&[
        "decisions",
        "moot",
        "--in",
        RAISER,
        "--by",
        "session",
        "--reason",
        "no longer needed",
        "--",
        RAISER,
        &q.id,
    ]);
    assert_eq!(out.json()["counts"], true, "{}", out.stdout);
    let list = needs(&env.raised(RAISER));
    let e = need(&list, &q);
    assert_eq!(e["state"], "moot", "{e}");
    assert!(e["closed_at"].is_string());
    assert!(e.get("decider").is_none(), "{e}");
}
