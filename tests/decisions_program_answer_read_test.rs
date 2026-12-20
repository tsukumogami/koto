//! Integration tests for how every read counts and reports a person's
//! answer that a program entered for them: an `answered` answer with a
//! person decider of surface `program`, a program name, an option and no
//! prompt, held in the raiser's own session.
//!
//! No command writes such an answer yet, so each test plants one by hand:
//! a session's answer stored by the real write path, reshaped into a
//! program answer and stored in the raiser's aimed area, then noted on this
//! host with koto's own `note_verified_here`, as the program route will.
//! Removing the note shows what another machine that synced the raiser
//! reads.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::PathBuf;
use std::sync::Mutex;

use assert_fs::TempDir;
use koto_session_reader::session_questions::{self as sq, QuestionsRead, Reading, Status};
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

/// The id the planted program answer takes in the raiser.
const PLANTED: &str = "000000000090";

/// The program named on the planted answer.
const PROGRAM: &str = "owner-app";

/// The session feed reads `KOTO_HOME` from the process environment.
static ENV_LOCK: Mutex<()> = Mutex::new(());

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
        let env = Env { _tmp: tmp, root };
        env.init(RAISER);
        env.init(ANSWERER);
        env
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn run(&self, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.home());
        cmd.env("KOTO_HOME", self.home());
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
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    fn init(&self, name: &str) {
        let template = self.root.join("work.md");
        self.ok(&["init", name, "--template", template.to_str().unwrap()]);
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

    /// Record an undecided attempt in `name`; its id.
    fn attempt(&self, name: &str) -> String {
        self.attempt_with(name, "result=undecided")
    }

    /// Record an attempt in `name` with `result`; its id.
    fn attempt_with(&self, name: &str, result: &str) -> String {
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
            result,
            "--by",
            "session",
        ]);
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// Raise an ask need labelled `label` in `name` to `person:owner`,
    /// citing the attempt `attempt`.
    fn raise(&self, name: &str, question: &str, label: &str, attempt: &str) -> Rec {
        self.raise_citing(name, question, label, attempt, None)
    }

    /// [`Env::raise`], citing `also` beside the attempt when given.
    fn raise_citing(
        &self,
        name: &str,
        question: &str,
        label: &str,
        attempt: &str,
        also: Option<&str>,
    ) -> Rec {
        let need = json!({
            "need_kind": "ask", "context": "c", "problem": "p",
            "options": [
                {"label": "yes", "meaning": "confirmed", "reason": "r"},
                {"label": "no", "meaning": "declined", "reason": "r"},
            ],
        });
        let file = self
            .root
            .join(format!("need-{name}-{label}-{question}.json"));
        std::fs::write(&file, serde_json::to_vec(&need).unwrap()).unwrap();
        let q = format!("question={question}");
        let l = format!("label={label}");
        let basis = format!("{name}:{attempt}");
        let also = also.map(|a| format!("{name}:{a}"));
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
            "recipient=person:owner",
            "--subject",
            &l,
            "--need-file",
            file.to_str().unwrap(),
            "--by",
            "session",
            "--basis",
            &basis,
        ];
        if let Some(a) = &also {
            args.extend_from_slice(&["--basis", a]);
        }
        let out = self.ok(&args).json();
        std::fs::remove_file(&file).unwrap();
        Self::rec(name, &out)
    }

    /// A stored answer body from the real write path, for the planted
    /// answer to start from: `answerer`'s answer to a question `name`
    /// raises to it.
    fn stored_answer(&self, name: &str) -> Value {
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
                "question=template",
                "--subject",
                "text=a template",
                "--subject",
                "recipient=session:answerer",
                "--by",
                "session",
            ])
            .json();
        let t = Self::rec(name, &out);
        let id = self
            .ok(&[
                "decisions",
                "answer",
                &t.session,
                &t.id,
                "--in",
                ANSWERER,
                "--text",
                "x",
                "--by",
                "session",
            ])
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let path = self
            .sessions()
            .join(ANSWERER)
            .join("ctx/koto/aimed")
            .join(&t.session_id)
            .join(&id);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// Plant, in `q`'s raiser, an answer a program entered for
    /// `person:owner` choosing `no`, and note it on this host as the
    /// program route will. The planted body.
    fn plant_program_answer(&self, q: &Rec, label: &str) -> Value {
        let mut body = self.stored_answer(&q.session);
        let raiser = self.ok(&["decisions", "show", &q.session, &q.id]).json();
        body["session"] = raiser["decision"]["session"].clone();
        body["id"] = json!(PLANTED);
        body["target"] = json!({"name": q.session, "id": q.session_id, "decision": q.id});
        body["subject"] = json!({
            "id": q.id, "session": q.session, "text": "no",
            "option": "no", "meaning": "declined", "label": label,
        });
        body["decider"] = json!({
            "kind": "person",
            "handle": {"value": "owner", "source": "handed"},
            "surface": "program",
            "program": PROGRAM,
            "entering": {
                "session": {"value": "", "source": "observed"},
                "harness": {"value": "", "source": "observed"},
                "anchor": {"value": "", "source": "observed"}
            }
        });
        body["written_by"] = json!(q.session);
        let path = self.planted_path(q);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        let parsed =
            koto::decisions::body::DecisionBody::parse(&serde_json::to_vec(&body).unwrap())
                .unwrap();
        koto::decisions::prompt::note_verified_here(
            &self.home(),
            &self.sessions().join(&q.session),
            &q.session,
            &parsed,
        )
        .unwrap();
        body
    }

    fn planted_path(&self, q: &Rec) -> PathBuf {
        self.sessions()
            .join(&q.session)
            .join("ctx/koto/aimed")
            .join(&q.session_id)
            .join(PLANTED)
    }

    /// Remove this host's note in `name`'s directory: what a machine that
    /// synced the session holds.
    fn drop_note(&self, name: &str) {
        std::fs::remove_file(self.sessions().join(name).join("koto-verified-here")).unwrap();
    }

    fn raised(&self, name: &str) -> Vec<Value> {
        self.ok(&["decisions", "raised", name, "--format", "v1"])
            .json()["needs"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn show(&self, name: &str, id: &str) -> Value {
        self.ok(&["decisions", "show", name, id]).json()
    }

    /// The raiser settles `q` citing the planted answer.
    fn settle_from_planted(&self, q: &Rec) -> Out {
        let basis = format!("{}:{PLANTED}", q.session);
        self.run(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "settled",
            "--option",
            "yes",
            "--basis",
            &basis,
            "--by",
            "session",
        ])
    }

    /// The question `q` as the session feed (what a desktop client reads)
    /// gives it.
    fn fed(&self, q: &Rec) -> sq::Question {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("KOTO_HOME", self.home());
        let read = sq::read(&self.sessions(), &q.session);
        std::env::remove_var("KOTO_HOME");
        let QuestionsRead::Read { questions, .. } = read else {
            panic!("the session feed read nothing for {}", q.session);
        };
        questions
            .into_iter()
            .find(|e| e.identity == q.identity())
            .unwrap_or_else(|| panic!("{} not in the feed", q.identity()))
    }
}

fn need<'a>(needs: &'a [Value], q: &Rec) -> &'a Value {
    needs
        .iter()
        .find(|e| e["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{} not listed in {needs:?}", q.identity()))
}

/// `v` reports the planted answer as a program's: settled by
/// `person-program`, reading `program`, naming the program, and never as
/// verified, as a remote session's answer, or with no reading.
fn assert_program(v: &Value, site: &str) {
    assert_eq!(v["settled_by"], "person-program", "{site}: {v}");
    assert_eq!(v["reading"], "program", "{site}: {v}");
    assert_eq!(v["program"], PROGRAM, "{site}: {v}");
    assert!(v.get("attestation").is_none(), "{site}: {v}");
}

#[test]
fn one_program_answer_reads_person_program_at_every_site() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    // A provisional attempt the need also cites, so `show` gives its review.
    let provisional = env.attempt_with(RAISER, "result=provisional");
    let q = env.raise_citing(
        RAISER,
        "Ship the default?",
        "ship",
        &attempt,
        Some(&provisional),
    );
    env.plant_program_answer(&q, "ship");

    // koto decisions raised: settled, by the program.
    let needs = env.raised(RAISER);
    let e = need(&needs, &q);
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["option"], "no", "{e}");
    assert_eq!(e["meaning"], "declined", "{e}");
    assert_program(e, "raised");

    // The questions report in koto next.
    let next = env.ok(&["next", RAISER, "--no-cleanup"]).json();
    let reported = next["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("no questions: {next}"))
        .iter()
        .find(|r| r["id"] == q.id.as_str())
        .unwrap_or_else(|| panic!("not reported: {next}"))
        .clone();
    assert_eq!(reported["state"], "answered", "{reported}");
    assert_program(&reported["answer"], "koto next");

    // History: the entry and the answer in effect.
    let history = env.ok(&["decisions", "history", &q.identity()]).json();
    let entry = history["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == PLANTED)
        .unwrap_or_else(|| panic!("not in history: {history}"))
        .clone();
    assert_program(&entry, "history entry");
    let in_effect = history["answer"].clone();
    assert_eq!(in_effect["id"], PLANTED, "{history}");
    assert_program(&in_effect, "history in effect");

    // show and list.
    let shown = env.show(RAISER, PLANTED);
    assert_eq!(shown["counted"], true, "{shown}");
    assert_eq!(shown["governs"], true, "{shown}");
    assert_program(&shown, "show");
    let listed = |decider: &str| -> Vec<Value> {
        env.ok(&["decisions", "list", RAISER, "--decider", decider])
            .json()["decisions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let persons = listed("person");
    let entry = persons
        .iter()
        .find(|e| e["id"] == PLANTED)
        .unwrap_or_else(|| panic!("--decider person misses it: {persons:?}"));
    assert_program(entry, "list --decider person");
    for e in &persons {
        assert!(
            ["person", "person-program"].contains(&e["settled_by"].as_str().unwrap_or("")),
            "{e}"
        );
    }
    let sessions = listed("session");
    assert!(
        sessions.iter().all(|e| e["id"] != PLANTED),
        "--decider session lists it: {sessions:?}"
    );
    for e in sessions.iter().filter(|e| e.get("settled_by").is_some()) {
        assert_eq!(e["settled_by"], "session", "{e}");
    }

    // The precedent read.
    let precedent = env
        .ok(&[
            "decisions",
            "precedent",
            "--person",
            "owner",
            "--chain",
            RAISER,
        ])
        .json();
    let p = precedent["answers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == PLANTED)
        .unwrap_or_else(|| panic!("not a precedent: {precedent}"))
        .clone();
    assert_program(&p, "precedent");

    // The attempts review of the attempt the need cites.
    let review = env.show(RAISER, &provisional)["review"].clone();
    assert_eq!(review["state"], "reviewed", "{review}");
    assert_eq!(review["answer"]["id"], PLANTED, "{review}");
    assert_program(&review["answer"], "attempts review");

    // The session feed a desktop client reads.
    let fed = env.fed(&q);
    let Status::Closed(closed) = &fed.status else {
        panic!("the feed reads it open: {:?}", fed.status);
    };
    assert_eq!(closed.id, PLANTED);
    assert_eq!(closed.reading, Some(Reading::Program));
    assert_eq!(closed.settled_by(), "person-program");
    assert_eq!(closed.program.as_deref(), Some(PROGRAM));

    // Without this host's note, as on a machine that synced the raiser:
    // the need reads open, the entry still reads as the program's and
    // doesn't count, and the open read lists it as an answer not counted.
    env.drop_note(RAISER);
    let needs = env.raised(RAISER);
    assert_eq!(need(&needs, &q)["state"], "open");
    let shown = env.show(RAISER, PLANTED);
    assert_eq!(shown["counted"], false, "{shown}");
    assert_program(&shown, "show without the note");
    let open = env
        .ok(&["decisions", "open", "--person", "owner", "--at", RAISER])
        .json();
    let item = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("not open: {open}"))
        .clone();
    let un = &item["unverified_answers"];
    assert_eq!(un.as_array().map(Vec::len), Some(1), "{item}");
    assert_eq!(un[0]["id"], PLANTED, "{item}");
    assert_program(&un[0], "unverified answers");
    let fed = env.fed(&q);
    assert_eq!(fed.status, Status::Open);
}

#[test]
fn a_noted_program_answer_closes_its_need_settles_another_and_keeps_its_raiser() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let other = env.raise(RAISER, "Ship it here too?", "ship", &attempt);
    env.plant_program_answer(&q, "ship");

    // The need is closed, so it leaves the open count the limit of twenty
    // takes; the other need is still in it.
    let open = env
        .ok(&["decisions", "open", "--person", "owner", "--at", RAISER])
        .json();
    let listed: Vec<&str> = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["identity"].as_str())
        .collect();
    assert!(!listed.contains(&q.identity().as_str()), "{open}");
    assert!(listed.contains(&other.identity().as_str()), "{open}");

    // A settle basis: the raiser settles the other need from it.
    let out = env.settle_from_planted(&other);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(need(&env.raised(RAISER), &other)["state"], "settled");

    // It keeps its raiser through cleanup, as a person's answer does.
    let out = env.run(&["cancel", RAISER, "--cleanup"]);
    assert_eq!(out.code, 2, "{}", out.all());
    let v = out.json();
    assert_eq!(v["error"]["code"], "holds_question", "{v}");
    let holds = v["error"]["questions"].as_array().unwrap();
    assert!(
        holds
            .iter()
            .any(|h| h["held"] == "person_answer" && h["question"] == q.identity().as_str()),
        "{v}"
    );
    assert!(env.sessions().join(RAISER).exists());
}

#[test]
fn without_the_note_a_program_answer_counts_for_nothing() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let other = env.raise(RAISER, "Ship it here too?", "ship", &attempt);
    env.plant_program_answer(&q, "ship");
    env.drop_note(RAISER);

    let open = env
        .ok(&["decisions", "open", "--person", "owner", "--at", RAISER])
        .json();
    let listed: Vec<&str> = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["identity"].as_str())
        .collect();
    assert!(listed.contains(&q.identity().as_str()), "{open}");

    let out = env.settle_from_planted(&other);
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(
        out.all()
            .contains("is a program's answer this host's note doesn't list"),
        "{}",
        out.all()
    );
    assert_eq!(need(&env.raised(RAISER), &other)["state"], "open");
}

/// A person's answer this host checked still counts once the session
/// holding it is renamed along with its parent: koto's own rename carries
/// the host's note.
#[test]
fn a_child_renamed_with_its_parent_keeps_its_verified_answer() {
    const CHILD: &str = "cp.w";
    let env = Env::new();
    let template = env.root.join("work.md");
    let init = |name: &str, extra: &[&str]| {
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        env.ok(&args);
    };
    let go = env.root.join("go.json");
    std::fs::write(&go, r#"{"go": "go"}"#).unwrap();
    let go = format!("@{}", go.display());
    init("cp", &[]);
    init(CHILD, &["--parent", "cp", "--dispatched-by", "cp"]);
    let attempt = env.attempt(CHILD);
    let q = env.raise(CHILD, "Ship the default?", "ship", &attempt);
    env.plant_program_answer(&q, "ship");
    for name in [CHILD, "cp"] {
        env.ok(&["next", name, "--no-cleanup", "--with-data", &go]);
    }
    init("cp", &["--replace-terminal"]);
    // Another session has the child's old name now, and raised nothing.
    init(CHILD, &["--parent", "cp"]);

    let needs = env.raised("cp_r1.w");
    let e = need(&needs, &q);
    assert_eq!(e["state"], "settled", "{e}");
    assert_program(e, "raised, after the rename");
    assert_eq!(env.raised(CHILD), Vec::<Value>::new());
    // The question's content is read from the session that raised it.
    let history = env.ok(&["decisions", "history", &q.identity()]).json();
    assert_eq!(history["question"]["content_stored"], true, "{history}");
    assert_eq!(history["answer"]["id"], PLANTED, "{history}");
    let fed = env.fed(&Rec {
        session: "cp_r1.w".to_string(),
        ..q.clone()
    });
    assert!(matches!(fed.status, Status::Closed(_)), "{fed:?}");
}
