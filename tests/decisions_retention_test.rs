//! Integration tests for keeping sessions that hold open questions: the
//! terminal tick's `open_question` retention, answers and pass-ups as
//! hierarchy edges, the prunes, and the `holds_question` refusal of
//! `koto session cleanup` and `koto cancel --cleanup` with its `--force`.
//!
//! Every local test runs the real binary with `HOME` and
//! `KOTO_SESSIONS_BASE` pointed into its own temporary directory, and with
//! every variable koto reads an identity or a backend from removed. The
//! cloud case runs against the in-process endpoint in `support/fake_s3.rs`.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/mode_guard.rs"]
mod mode_guard;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use prompt_fixture as fx;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use assert_fs::TempDir;
use mode_guard::ModeGuard;
use serde_json::{json, Value};

/// Variables koto reads an identity, a run mode, an authority or a
/// session backend from.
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

/// A retention short enough for a test to wait out.
const FAST: [(&str, &str); 1] = [("KOTO_RETENTION_KEEP", "1s")];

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

/// Wait out [`FAST`]'s retention.
fn settle() {
    std::thread::sleep(std::time::Duration::from_secs(2));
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

    /// The last non-empty stdout line as JSON, for a command that prints a
    /// text preview before its report.
    fn last_json(&self) -> Value {
        let line = self
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_else(|| panic!("no output\n{}", self.stderr));
        serde_json::from_str(line)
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

    fn template(&self) -> String {
        self.root.join("work.md").to_string_lossy().into_owned()
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn run_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        self.run_input(envs, args, None)
    }

    /// Run koto with `envs` set and `input` on its stdin (none: empty).
    fn run_input(&self, envs: &[(&str, &str)], args: &[&str], input: Option<&str>) -> Out {
        self.run_at(&self.root.join("ws"), envs, args, input)
    }

    /// [`Env::run_input`] from directory `cwd`.
    fn run_at(&self, cwd: &Path, envs: &[(&str, &str)], args: &[&str], input: Option<&str>) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.current_dir(cwd);
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            if let Some(input) = input {
                stdin.write_all(input.as_bytes()).unwrap();
            }
        }
        let output = child.wait_with_output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn ok(&self, args: &[&str]) -> Out {
        self.ok_env(&[], args)
    }

    fn ok_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.run_env(envs, args);
        assert_eq!(
            out.code, 0,
            "expected success from {args:?}\n{}\n{}",
            out.stdout, out.stderr
        );
        out
    }

    fn init(&self, name: &str, extra: &[&str]) {
        let template = self.template();
        let mut args = vec!["init", name, "--template", template.as_str()];
        args.extend_from_slice(extra);
        self.ok(&args);
    }

    fn escalate(&self, name: &str, question: &str, recipient: &str) -> Rec {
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
        // An ask reaching a person cites the raiser's own undecided attempt
        // and names its content (DESIGN-typed-needs.md, Decision 6).
        // Every question carries its content's hash, so one raised to a
        // session can still be passed up to a person.
        let (shown, labels) = fx::shown(&fx::lines("accepted"), 1);
        let packet = format!("packet={}", fx::packet(&fx::content(&shown, &labels)));
        args.extend_from_slice(&["--subject", &packet]);
        let basis;
        if recipient.starts_with("person:") {
            basis = format!("{name}:{}", self.attempt(name, question, None));
            args.extend_from_slice(&["--basis", &basis]);
        }
        args.extend_from_slice(&["--by", "session"]);
        let out = self.ok(&args).json();
        Rec {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        }
    }

    /// Record an undecided attempt at `question` in `name`, citing `basis`
    /// when given; its id.
    fn attempt(&self, name: &str, question: &str, basis: Option<&str>) -> String {
        let what = format!("what=could not decide {question}");
        let mut args = vec![
            "decisions",
            "record",
            name,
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
        ];
        if let Some(basis) = basis {
            args.extend_from_slice(&["--basis", basis]);
        }
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    /// Answer `q` from `in_session`; returns the answer's id.
    fn answer(&self, q: &Rec, in_session: &str, text: &str) -> String {
        let out = self.ok(&[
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
        ]);
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// Pass `q` up from `in_session` to `to`.
    fn readdress(&self, q: &Rec, in_session: &str, to: &str) -> String {
        let mut args = vec![
            "decisions",
            "readdress",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--to",
            to,
        ];
        // A pass-up to a person cites the passer's own undecided attempt,
        // tied to the question by its basis.
        let basis;
        if to.starts_with("person:") {
            let question = format!("{}:{}", q.session, q.id);
            let id = self.attempt(in_session, &question, Some(&question));
            basis = format!("{in_session}:{id}");
            args.extend_from_slice(&["--basis", &basis]);
        }
        args.extend_from_slice(&["--by", "session"]);
        let out = self.ok(&args);
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// Where `holder` stores its entry `id` aimed at `q`.
    fn aimed_path(&self, holder: &str, q: &Rec, id: &str) -> PathBuf {
        self.sessions()
            .join(holder)
            .join("ctx/koto/aimed")
            .join(&q.session_id)
            .join(id)
    }

    fn stored(&self, holder: &str, q: &Rec, id: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.aimed_path(holder, q, id)).unwrap()).unwrap()
    }

    /// Store `body` as `holder`'s entry `id` aimed at `q`, the way
    /// `tests/decisions_precedence_test.rs` places an entry koto's commands
    /// won't write.
    fn plant(&self, holder: &str, q: &Rec, id: &str, body: &Value) {
        let path = self.aimed_path(holder, q, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(body).unwrap()).unwrap();
    }

    /// `koto decisions show <holder> <id>`.
    fn show(&self, holder: &str, id: &str) -> Value {
        self.ok(&["decisions", "show", holder, id]).json()
    }

    /// Raise `question` in `name` to `recipient` with the content the
    /// accepted prompt fixture shows stored for it, so a person's answer
    /// can be recorded to it; the question and its prompt header.
    fn raise_for_person(&self, name: &str, question: &str, recipient: &str) -> (Rec, String) {
        let lines = fx::lines("accepted");
        let (shown, labels) = fx::shown(&lines, 1);
        let content = fx::content(&shown, &labels);
        let q = format!("question={question}");
        let t = format!("text=what about {question}?");
        let r = format!("recipient={recipient}");
        let packet = format!("packet={}", fx::packet(&content));
        let basis = format!("{name}:{}", self.attempt(name, question, None));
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
                &t,
                "--subject",
                &r,
                "--subject",
                &packet,
                "--basis",
                &basis,
                "--by",
                "session",
            ])
            .json();
        let rec = Rec {
            session: name.to_string(),
            id: out["id"].as_str().unwrap().to_string(),
            session_id: out["decision"]["session"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        };
        let file = self.root.join(format!("content-{name}-{}", rec.id));
        std::fs::write(&file, &content).unwrap();
        let written = self
            .ok(&[
                "decisions",
                "content",
                "write",
                name,
                &rec.id,
                "--file",
                file.to_str().unwrap(),
            ])
            .json();
        let header = written["prompt_header"].as_str().unwrap().to_string();
        (rec, header)
    }

    /// Record `person:owner`'s verified answer to `q` in `in_session` from
    /// the accepted fixture, installed as this thread's harness record
    /// (the caller holds a [`fx::Records`]); its id.
    fn person_answer(&self, q: &Rec, header: &str, in_session: &str) -> String {
        self.person_answer_at(q, header, in_session, "toolu_ZQXMARKERretention01")
    }

    /// [`Env::person_answer`] from harness tool call `call`, so a test can
    /// record more than one: a call position is used once.
    fn person_answer_at(&self, q: &Rec, header: &str, in_session: &str, call: &str) -> String {
        let lines = fx::with_call(&fx::lines("accepted"), call);
        let harness = fx::harness();
        fx::install(&harness, &fx::render(&lines, &harness, &[header]));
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

    /// The person answers `q` through a program, by the first option of the
    /// content [`Env::raise_for_person`] stored; the answer's id.
    fn program_answer(&self, q: &Rec) -> String {
        let (_, labels) = fx::shown(&fx::lines("accepted"), 1);
        let args = ["decisions", "answer", &q.session, &q.id];
        let person = ["--by", "person:owner", "--program", "owner-app"];
        let option = ["--option", &labels[0]];
        let out = self.ok(&[&args[..], &person, &option].concat());
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// `q`'s raiser withdraws it, recorded in `in_session`.
    fn withdraw(&self, q: &Rec, in_session: &str, reason: &str) {
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            in_session,
            "--outcome",
            "withdrawn",
            "--reason",
            reason,
            "--by",
            "session",
        ]);
    }

    /// `q`'s raiser settles it from `--evidence event:<raiser>:1`, recorded
    /// in `in_session`: the evidence a question waiting on a session or
    /// anchor takes.
    fn settle_q(&self, q: &Rec, in_session: &str) {
        let evidence = format!("event:{}:1", q.session);
        self.ok(&[
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            in_session,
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

    /// Reverse `q` from `in_session`.
    fn reverse(&self, q: &Rec, in_session: &str) {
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

    fn open(&self, person: &str) -> Vec<Value> {
        let out = self.ok(&["decisions", "open", "--person", person]).json();
        out["questions"].as_array().unwrap().clone()
    }

    fn at(&self, position: &str) -> Vec<Value> {
        let out = self.ok(&["decisions", "open", "--at", position]).json();
        out["questions"].as_array().unwrap().clone()
    }

    /// Whether `koto decisions open --at <raiser>` lists `q` as raised there.
    fn listed_as_raised(&self, q: &Rec) -> bool {
        self.at(&q.session)
            .iter()
            .any(|e| e["identity"] == q.identity().as_str() && e["relation"] == "raised")
    }

    /// The terminal tick: `koto next <name>` with the evidence that ends the
    /// workflow, without `--no-cleanup`.
    fn finish(&self, name: &str) -> Value {
        self.finish_env(&[], name)
    }

    fn finish_env(&self, envs: &[(&str, &str)], name: &str) -> Value {
        let out = self.ok_env(envs, &["next", name, "--with-data", r#"{"go":"go"}"#]);
        let v = out.json();
        assert_eq!(v["action"], "done", "{v}");
        v
    }

    fn exists(&self, name: &str) -> bool {
        self.sessions().join(name).is_dir()
    }

    fn hierarchy(&self, name: &str) -> Value {
        self.ok(&["session", "hierarchy", name, "--json"]).json()
    }

    fn prune(&self, args: &[&str]) -> Value {
        let mut all = vec!["session", "prune"];
        all.extend_from_slice(args);
        self.ok_env(&FAST, &all).json()
    }

    fn cleanup(&self, name: &str, extra: &[&str]) -> Out {
        let mut args = vec!["session", "cleanup", name];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    /// Every file under the scratch root (the sessions directory, the koto
    /// home, the workspace) with its bytes, lock files aside.
    fn snapshot_all(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        snapshot_dir(&self.root)
    }

    /// [`Env::snapshot_all`] less session `removed`'s directory and the
    /// wakes directory: what a forced removal of `removed` must leave
    /// byte-identical.
    fn snapshot_except(&self, removed: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let gone = Path::new("sessions").join(removed);
        let wakes = Path::new("home").join("wakes");
        self.snapshot_all()
            .into_iter()
            .filter(|(p, _)| !p.starts_with(&gone) && !p.starts_with(&wakes))
            .collect()
    }

    /// Make session `name`'s `ctx/koto/decisions` unreadable until the guard
    /// drops; `None`, with the mode put back, when it can still be listed
    /// (the tests run as root), so the caller skips.
    fn lock_decisions(&self, name: &str) -> Option<ModeGuard> {
        let dir = self.decisions_dir(name);
        assert!(dir.is_dir(), "{} has no decisions", name);
        let locked = ModeGuard::set(&dir, 0o000);
        if std::fs::read_dir(&dir).is_ok() {
            eprintln!("skipped: a mode-000 directory is still readable here (root?)");
            return None;
        }
        Some(locked)
    }

    fn decisions_dir(&self, name: &str) -> PathBuf {
        self.sessions().join(name).join("ctx/koto/decisions")
    }

    /// `koto init <name> --replace-terminal`.
    fn replace(&self, name: &str) -> Out {
        let template = self.template();
        self.run_env(
            &FAST,
            &[
                "init",
                name,
                "--template",
                template.as_str(),
                "--replace-terminal",
            ],
        )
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

fn snapshot_dir(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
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
    walk(dir, dir, &mut out);
    out
}

fn session(name: &str) -> Value {
    json!({"typed": true, "kind": "session", "name": name})
}

fn person(handle: &str) -> Value {
    json!({"typed": true, "kind": "person", "handle": handle})
}

/// The sorted `name` of each entry of a JSON array.
fn names_of(list: &Value) -> Vec<String> {
    let mut out: Vec<String> = list
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {list}"))
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn identities(qs: &[Value]) -> Vec<String> {
    qs.iter()
        .map(|q| q["identity"].as_str().unwrap().to_string())
        .collect()
}

/// The `joined_by` vias of every member of a hierarchy report, sorted.
fn vias(h: &Value) -> Vec<String> {
    let mut out: Vec<String> = h["members"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["joined_by"].as_array().unwrap().clone())
        .map(|e| e["via"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `kept` entry for `name` in a prune preview.
fn kept_entry<'a>(preview: &'a Value, name: &str) -> &'a Value {
    preview["kept"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == name)
        .unwrap_or_else(|| panic!("{name} isn't kept: {preview:#}"))
}

/// Assert `out` is the `holds_question` refusal of `name` for `holds`, each
/// a question identity with what is held of it.
fn assert_holds_refusal(out: &Out, name: &str, holds: &[(&str, &str)]) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err = &out.json()["error"];
    assert_eq!(err["code"], "holds_question", "{err}");
    assert_eq!(err["session"], name);
    let force = format!("koto session cleanup {name} --force");
    assert_eq!(err["force_command"], force.as_str());
    let message = err["message"].as_str().unwrap();
    assert!(message.contains(&force), "{message}");
    let expected: Vec<Value> = holds
        .iter()
        .map(|(q, held)| json!({"question": q, "held": held}))
        .collect();
    assert_eq!(err["questions"], Value::Array(expected));
    for (q, held) in holds {
        assert!(message.contains(q), "{message}");
        let says = match *held {
            "raised" => "raised the open question",
            "answer" => "holds the answer in effect",
            "pass_up" => "holds a pass-up",
            "person_answer" => "holds the verified person answer",
            other => panic!("unknown hold {other}"),
        };
        assert!(message.contains(says), "{message}");
    }
}

/// Assert `out` is `koto init <name> --replace-terminal` refused with
/// `holds_question` for `holds`, in the shape every `koto init` refusal
/// has: `error` the text, `command: init`, `code` beside it.
fn assert_replace_refusal(out: &Out, name: &str, holds: &[(&str, &str)]) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["code"], "holds_question", "{v}");
    assert_eq!(v["command"], "init", "{v}");
    assert_eq!(v["session"], name, "{v}");
    let force = format!("koto session cleanup {name} --force");
    assert_eq!(v["force_command"], force.as_str(), "{v}");
    let message = v["error"].as_str().unwrap_or_else(|| panic!("{v}"));
    assert!(message.contains(&force), "{message}");
    assert!(message.contains("koto init again"), "{message}");
    let expected: Vec<Value> = holds
        .iter()
        .map(|(q, held)| json!({"question": q, "held": held}))
        .collect();
    assert_eq!(v["questions"], Value::Array(expected), "{v}");
    for (q, _) in holds {
        assert!(message.contains(q), "{message}");
    }
}

/// Assert `out` is the `holds_question` refusal of `name` for decisions
/// that can't be read, the first of them in session `unreadable_in`.
fn assert_unreadable_refusal(out: &Out, name: &str, unreadable_in: &str) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let err = &out.json()["error"];
    assert_eq!(err["code"], "holds_question", "{err}");
    assert_eq!(err["session"], name);
    assert_eq!(
        err["force_command"],
        format!("koto session cleanup {name} --force").as_str()
    );
    let listed = err["decisions_unreadable"]
        .as_array()
        .unwrap_or_else(|| panic!("{err}"));
    assert!(!listed.is_empty(), "{err}");
    let first = listed[0].as_str().unwrap();
    assert!(
        first.contains(&format!("'{unreadable_in}'")) && first.contains("can't be"),
        "{first}"
    );
    let message = err["message"].as_str().unwrap();
    assert!(message.contains("can't be read"), "{message}");
    assert!(message.contains(first), "{message}");
    assert_unreadable_way_out(message, name, "");
}

/// Assert `message`, a refusal of `name` for decisions that couldn't be
/// read and nothing held, says `--force` removes the session without the
/// check and ends with the force command, then `suffix`; nothing to answer,
/// reverse or pass is named.
fn assert_unreadable_way_out(message: &str, name: &str, suffix: &str) {
    let tail = format!(
        ". --force removes the session without checking what it holds: koto session cleanup \
         {name} --force{suffix}"
    );
    assert!(message.ends_with(&tail), "{message}");
    assert!(!message.contains("Answer, reverse or pass"), "{message}");
}

/// The `questions` entry for a session holding `answer` (`<holder session
/// id>/<answer id>`), a verified person answer to `q`.
fn person_hold(q: &Rec, answer: &str) -> Value {
    json!({"question": q.identity(), "held": "person_answer", "answer": answer})
}

/// `<session id>/<id>` of the decision `id` that `holder` holds.
fn answer_identity(env: &Env, holder: &str, id: &str) -> String {
    let shown = env.show(holder, id);
    format!(
        "{}/{}",
        shown["decision"]["session"]["id"].as_str().unwrap(),
        id
    )
}

/// Assert `out` is the `holds_question` refusal of `name` holding only the
/// verified person answer `answer` to `q`, as `koto session cleanup` and
/// `koto cancel --cleanup` print it (`error` an object) or, with
/// `replace`, as `koto init --replace-terminal` does (`error` the text).
fn assert_person_refusal(out: &Out, name: &str, q: &Rec, answer: &str, replace: bool) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    let (body, message) = if replace {
        assert_eq!(v["command"], "init", "{v}");
        (&v, v["error"].as_str().unwrap_or_else(|| panic!("{v}")))
    } else {
        let err = &v["error"];
        (
            err,
            err["message"].as_str().unwrap_or_else(|| panic!("{v}")),
        )
    };
    assert_eq!(body["code"], "holds_question", "{v}");
    assert_eq!(body["session"], name, "{v}");
    let force = format!("koto session cleanup {name} --force");
    assert_eq!(body["force_command"], force.as_str(), "{v}");
    assert_eq!(body["questions"], json!([person_hold(q, answer)]), "{v}");
    assert!(body.get("decisions_unreadable").is_none(), "{v}");
    for part in [
        force.as_str(),
        q.identity().as_str(),
        answer,
        "holds the verified person answer",
        "A verified person answer is kept until its session is removed",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
}

/// `a` raises a question to `person:owner`, `b` records the person's
/// answer to it, verified on this host, and `a` (which holds nothing once
/// its question is answered) is removed without `--force`. Returns the
/// question and the answer's `<session id>/<id>`.
fn verified_without_raiser(env: &Env) -> (Rec, String) {
    env.init("a", &[]);
    env.init("b", &[]);
    let (q, header) = env.raise_for_person("a", "q1", "person:owner");
    let id = env.person_answer(&q, &header, "b");
    assert_eq!(env.show("b", &id)["reading"], "verified");
    let out = env.cleanup("a", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert!(!env.exists("a"));
    (q, answer_identity(env, "b", &id))
}

// ===== Kept at the terminal tick =====

#[test]
fn an_unlinked_raiser_is_kept_at_its_terminal_tick_for_its_open_question() {
    let env = Env::new();
    env.init("a", &[]);
    let q = env.escalate("a", "q1", "person:owner");

    let end = env.finish("a");
    assert_eq!(
        end["retention"],
        json!({
            "retained": true,
            "reason": "open_question",
            "open_questions": [q.identity()],
        })
    );
    assert!(env.exists("a"));
    assert_eq!(identities(&env.open("owner")), vec![q.identity()]);
}

#[test]
fn a_session_with_no_open_question_is_removed_at_its_terminal_tick() {
    let env = Env::new();

    // No decision at all.
    env.init("plain", &[]);
    assert_eq!(env.finish("plain")["retention"], json!({"retained": false}));
    assert!(!env.exists("plain"));

    // A decision, but not a question.
    env.init("judged", &[]);
    env.ok(&[
        "decisions",
        "record",
        "judged",
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=x",
        "--by",
        "session",
    ]);
    assert_eq!(
        env.finish("judged")["retention"],
        json!({"retained": false})
    );
    assert!(!env.exists("judged"));

    // An escalation whose recipient is untyped.
    env.init("untyped", &[]);
    env.escalate("untyped", "q0", "coord");
    assert_eq!(
        env.finish("untyped")["retention"],
        json!({"retained": false})
    );
    assert!(!env.exists("untyped"));

    // A question whose escalate was reversed.
    env.init("reversed", &[]);
    let q = env.escalate("reversed", "q1", "person:owner");
    env.reverse(&q, "reversed");
    assert!(env.open("owner").is_empty());
    assert_eq!(
        env.finish("reversed")["retention"],
        json!({"retained": false})
    );
    assert!(!env.exists("reversed"));
}

#[test]
fn the_terminal_tick_keeps_a_raiser_exactly_when_the_open_read_lists_its_question() {
    let env = Env::new();
    env.init("b", &[]);
    env.init("c", &[]);

    // Each point gets its own raiser, since a session ends only once.
    let check = |q: &Rec, expect_open: bool| {
        let listed = env.listed_as_raised(q);
        assert_eq!(listed, expect_open, "open --at {}", q.session);
        let end = env.finish(&q.session);
        let kept_for_question = end["retention"]["reason"] == "open_question";
        assert_eq!(
            kept_for_question, listed,
            "{}: open read lists it: {listed}; retention: {}",
            q.session, end["retention"]
        );
        if kept_for_question {
            assert_eq!(end["retention"]["open_questions"], json!([q.identity()]));
        } else {
            assert!(end["retention"].get("open_questions").is_none());
        }
    };

    // Raised.
    env.init("raised", &[]);
    let q = env.escalate("raised", "q1", "session:b");
    check(&q, true);

    // Passed up.
    env.init("passed", &[]);
    let q = env.escalate("passed", "q1", "session:b");
    env.readdress(&q, "b", "person:owner");
    check(&q, true);

    // Answered.
    env.init("answered", &[]);
    let q = env.escalate("answered", "q1", "session:c");
    env.answer(&q, "c", "yes");
    check(&q, false);

    // Reversed.
    env.init("reversed", &[]);
    let q = env.escalate("reversed", "q1", "person:owner");
    env.reverse(&q, "reversed");
    check(&q, false);
}

#[test]
fn an_answer_or_pass_up_aimed_at_a_question_joins_holder_and_raiser() {
    let env = Env::new();

    // An answer: holder and raiser are each kept with `hierarchy`.
    env.init("asker", &[]);
    env.init("answerer", &[]);
    let q = env.escalate("asker", "q1", "session:answerer");
    env.answer(&q, "answerer", "yes");
    assert_eq!(
        env.finish("answerer")["retention"],
        json!({"retained": true, "reason": "hierarchy"})
    );
    assert_eq!(
        env.finish("asker")["retention"],
        json!({"retained": true, "reason": "hierarchy"})
    );
    assert!(env.exists("asker") && env.exists("answerer"));
    for name in ["asker", "answerer"] {
        let h = env.hierarchy(name);
        assert_eq!(names_of(&h["members"]), vec!["answerer", "asker"], "{h:#}");
        assert_eq!(vias(&h), vec!["answer aimed at its question"], "{h:#}");
    }

    // A pass-up: its holder is kept with `hierarchy`, and the raiser, whose
    // question is still open, with `open_question`.
    env.init("raiser", &[]);
    env.init("passer", &[]);
    let q = env.escalate("raiser", "q1", "session:passer");
    env.readdress(&q, "passer", "person:owner");
    assert_eq!(
        env.finish("passer")["retention"],
        json!({"retained": true, "reason": "hierarchy"})
    );
    assert_eq!(env.finish("raiser")["retention"]["reason"], "open_question");
    for name in ["raiser", "passer"] {
        let h = env.hierarchy(name);
        assert_eq!(names_of(&h["members"]), vec!["passer", "raiser"], "{h:#}");
        assert_eq!(vias(&h), vec!["pass-up aimed at its question"], "{h:#}");
    }
}

#[test]
fn a_terminal_raiser_kept_for_its_question_still_gets_the_answer() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    assert_eq!(env.finish("a")["retention"]["reason"], "open_question");
    env.answer(&q, "b", "SQLite");

    let next = env.ok(&["next", "a"]).json();
    let qs = next["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("{next}"));
    assert_eq!(qs.len(), 1, "{next}");
    assert_eq!(qs[0]["identity"], q.identity().as_str());
    assert_eq!(qs[0]["state"], "answered");
    assert_eq!(qs[0]["answer"]["text"], "SQLite");
}

// ===== Kept by the prunes =====

/// `raiser` raised a question to `passer`, which passed it up to a person:
/// both are terminal, the question is open, and the retention has passed.
fn held_pair(env: &Env) -> Rec {
    env.init("raiser", &[]);
    env.init("passer", &[]);
    let q = env.escalate("raiser", "q1", "session:passer");
    env.readdress(&q, "passer", "person:owner");
    env.finish_env(&FAST, "raiser");
    env.finish_env(&FAST, "passer");
    settle();
    q
}

#[test]
fn a_hierarchy_holding_an_open_question_is_kept_by_every_prune() {
    let env = Env::new();
    let q = held_pair(&env);
    let id = q.identity();

    for member in ["raiser", "passer"] {
        let h = env
            .ok_env(&FAST, &["session", "hierarchy", member, "--json"])
            .json();
        assert_eq!(h["kept"], true, "{h:#}");
        let keepers = h["keepers"].as_array().unwrap();
        assert_eq!(keepers.len(), 1, "{h:#}");
        assert_eq!(keepers[0]["name"], "raiser");
        assert_eq!(keepers[0]["alive"], false);
        assert_eq!(keepers[0]["open_questions"], json!([id]));
    }

    let preview = env.prune(&[]);
    assert!(
        preview["remove"].as_array().unwrap().is_empty(),
        "{preview:#}"
    );
    assert_eq!(names_of(&preview["kept"]), vec!["passer", "raiser"]);
    for member in ["raiser", "passer"] {
        let detail = kept_entry(&preview, member)["detail"].as_str().unwrap();
        assert!(
            detail.contains(&format!("holds open question {id}")),
            "{member}: {detail}"
        );
    }

    let applied = env.prune(&["--apply", "--all"]);
    assert_eq!(applied["removed"], json!([]), "{applied:#}");
    assert_eq!(names_of(&applied["kept"]), vec!["passer", "raiser"]);
    assert!(env.exists("raiser") && env.exists("passer"));

    for root in ["raiser", "passer"] {
        let out = env.run_env(&FAST, &["workspace", "prune", "--root", root, "--yes"]);
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        let report = out.last_json();
        assert_eq!(report["removed"], json!([]), "{report:#}");
        assert_eq!(report["pruned"], false);
        assert!(env.exists("raiser") && env.exists("passer"));

        let out = env.run_input(
            &FAST,
            &["workspace", "prune", "--root", root, "--yes", "--force"],
            Some("force-prune\n"),
        );
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
        let report = out.last_json();
        assert_eq!(report["removed"], json!([]), "{report:#}");
        assert!(env.exists("raiser") && env.exists("passer"));
    }
    assert_eq!(identities(&env.open("owner")), vec![id.clone()]);

    // A same-name replace is refused: moving the raiser aside would rename
    // it, and its question would stop reading.
    let before = env.snapshot_all();
    let out = env.replace("raiser");
    assert_replace_refusal(&out, "raiser", &[(&id, "raised")]);
    assert_eq!(env.snapshot_all(), before);
    assert_eq!(identities(&env.open("owner")), vec![id.clone()]);
}

#[test]
fn the_hold_ends_with_the_question() {
    let env = Env::new();
    let q = held_pair(&env);
    // A session never answers a question waiting on a person: the raiser
    // ends it by withdrawing it.
    env.withdraw(&q, "raiser", "not needed");

    let preview = env.prune(&[]);
    assert_eq!(
        names_of(&preview["remove"]),
        vec!["passer", "raiser"],
        "{preview:#}"
    );
    assert!(
        preview["kept"].as_array().unwrap().is_empty(),
        "{preview:#}"
    );

    env.prune(&["--apply", "--all"]);
    for name in ["passer", "raiser"] {
        assert!(!env.exists(name), "{name} is still there");
    }
}

/// `w`, dispatched by `coord`; with `reverse`, `w` records a question
/// that `coord` reverses, so `coord` holds a reversal aimed at `w`. Both
/// end; returns each terminal retention, the hierarchy's vias and the
/// prune preview's removed names once the retention has passed.
fn reversal_world(reverse: bool) -> (Value, Value, Vec<String>, Vec<String>) {
    let env = Env::new();
    env.init("coord", &[]);
    env.init("w", &["--dispatched-by", "coord"]);
    if reverse {
        let q = env.escalate("w", "q1", "person:owner");
        env.reverse(&q, "coord");
        assert_eq!(env.aimed_files("coord", &q.session_id).len(), 1);
    }
    let w_end = env.finish_env(&FAST, "w")["retention"].clone();
    let coord_end = env.finish_env(&FAST, "coord")["retention"].clone();
    let h = env.hierarchy("coord");
    settle();
    let preview = env.prune(&[]);
    (w_end, coord_end, vias(&h), names_of(&preview["remove"]))
}

/// `hierarchy` reads decisions only for the hierarchy it judges and what
/// judging it needs (koto#843); `prune` reads every session's. `coord`
/// dispatched `w`. `others` are made next, each `(name, dispatcher)`,
/// then `w` raises a question to `recipient`, and `close` closes it, or
/// keeps it open, from wherever it does. Returns `hierarchy`'s answer for
/// `coord` once every session has finished and retention has passed, and
/// the sessions `prune` would remove.
fn closed_from_outside(
    recipient: &str,
    others: &[(&str, Option<&str>)],
    close: impl Fn(&Env, &Rec),
) -> (Value, Vec<String>) {
    let env = Env::new();
    env.init("coord", &[]);
    env.init("w", &["--dispatched-by", "coord"]);
    for (name, by) in others {
        match by {
            Some(by) => env.init(name, &["--dispatched-by", by]),
            None => env.init(name, &[]),
        }
    }
    let q = env.escalate("w", "q1", recipient);
    close(&env, &q);
    let others: Vec<&str> = others.iter().map(|(n, _)| *n).collect();
    for name in ["w", "coord"].iter().chain(&others) {
        // A superseded session is finished by its successor's run.
        let superseded = env
            .sessions()
            .join(name)
            .join("ctx/koto/superseded-by")
            .exists();
        if !superseded {
            env.finish_env(&FAST, name);
        }
    }
    settle();
    let h = env
        .ok_env(&FAST, &["session", "hierarchy", "coord", "--json"])
        .json();
    (h, names_of(&env.prune(&[])["remove"]))
}

#[test]
fn a_question_closed_from_outside_the_hierarchy_reads_closed_as_prune_reads_it() {
    // Left open: kept, and so says prune.
    let (h, removed) = closed_from_outside("person:owner", &[], |_, _| {});
    assert_eq!(h["kept"], true, "{h:#}");
    assert_eq!(names_of(&h["members"]), vec!["coord", "w"], "{h:#}");
    assert!(removed.is_empty(), "{removed:?}");

    // Reversed by the hierarchy's own coordinator: a reversal joins
    // nothing, and the read finds it through the question's target.
    let (h, removed) = closed_from_outside("person:owner", &[], |env, q| env.reverse(q, "coord"));
    assert_eq!(h["kept"], false, "{h:#}");
    assert_eq!(names_of(&h["members"]), vec!["coord", "w"], "{h:#}");
    assert_eq!(removed, vec!["coord", "w"]);

    // Raised to a session of another hierarchy, which passes it up to a
    // person (still open) or answers it (closed). Either record is aimed
    // at the question, so it joins that hierarchy to this one, and the
    // answer that closes the question is held in the other hierarchy.
    let other = [("coord2", None), ("p", Some("coord2"))];
    let (h, removed) = closed_from_outside("session:p", &other, |env, q| {
        env.readdress(q, "p", "person:owner");
    });
    assert_eq!(h["kept"], true, "{h:#}");
    assert!(removed.is_empty(), "{removed:?}");
    let (h, removed) = closed_from_outside("session:p", &other, |env, q| {
        env.answer(q, "p", "yes");
    });
    assert_eq!(h["kept"], false, "{h:#}");
    assert_eq!(
        names_of(&h["members"]),
        vec!["coord", "coord2", "p", "w"],
        "{h:#}"
    );
    assert_eq!(removed, vec!["coord", "coord2", "p", "w"]);

    // Reversed by the session continuing `w`: neither the continues link
    // nor a reversal is an edge, so the reversal that closes the question
    // is held outside the hierarchy, and only a read of the records aimed
    // at `w` finds it.
    let (h, removed) = closed_from_outside("person:owner", &[], |env, q| {
        env.init("succ", &["--continues", "w", "--supersede"]);
        env.reverse(q, "succ");
        env.finish_env(&FAST, "succ");
    });
    assert_eq!(names_of(&h["members"]), vec!["coord", "w"], "{h:#}");
    let keepers = h["keepers"].as_array().unwrap();
    assert!(
        keepers.iter().all(|k| k.get("open_questions").is_none()),
        "{h:#}"
    );
    assert_eq!(
        h["kept"] == true,
        !removed.contains(&"coord".to_string()),
        "{h:#} {removed:?}"
    );

    // Settled, on evidence, by the session continuing `w`. The continues
    // link joins nothing; the settle, aimed at the question, joins it.
    let (h, removed) = closed_from_outside("session:coord", &[], |env, q| {
        env.init("succ", &["--continues", "w", "--supersede"]);
        env.settle_q(q, "succ");
        env.finish_env(&FAST, "succ");
    });
    assert_eq!(names_of(&h["members"]), vec!["coord", "succ", "w"], "{h:#}");
    // Whatever else keeps `w` (its successor's standing), no question does.
    let keepers = h["keepers"].as_array().unwrap();
    assert!(
        keepers.iter().all(|k| k.get("open_questions").is_none()),
        "{h:#}"
    );
    assert_eq!(
        h["kept"] == true,
        !removed.contains(&"coord".to_string()),
        "{h:#} {removed:?}"
    );
}

#[test]
fn a_reversal_aimed_elsewhere_keeps_its_holder_exactly_as_before() {
    let with_reversal = reversal_world(true);
    let without = reversal_world(false);
    assert_eq!(with_reversal, without);
    let (w_end, coord_end, vias, removed) = with_reversal;
    assert_eq!(w_end, json!({"retained": true, "reason": "hierarchy"}));
    assert_eq!(coord_end, json!({"retained": true, "reason": "hierarchy"}));
    // The reversal adds no edge: only the dispatched-by link joins them.
    assert_eq!(vias, vec!["dispatched-by link"]);
    assert_eq!(removed, vec!["coord", "w"]);
}

// ===== Explicit removal =====

#[test]
fn cleanup_refuses_a_raiser_and_changes_nothing() {
    let env = Env::new();
    env.init("a", &[]);
    let q = env.escalate("a", "q1", "person:owner");
    let before = env.snapshot_all();

    let out = env.cleanup("a", &[]);
    assert_holds_refusal(&out, "a", &[(&q.identity(), "raised")]);
    assert_eq!(env.snapshot_all(), before);

    // And after its terminal tick kept it.
    env.finish("a");
    let before = env.snapshot_all();
    let out = env.cleanup("a", &[]);
    assert_holds_refusal(&out, "a", &[(&q.identity(), "raised")]);
    assert_eq!(env.snapshot_all(), before);
}

#[test]
fn cleanup_refuses_the_holder_of_the_answer_in_effect_or_a_resting_pass_up() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("answerer", &[]);
    let answered = env.escalate("a", "q1", "session:answerer");
    env.answer(&answered, "answerer", "yes");
    let before = env.snapshot_all();
    let out = env.cleanup("answerer", &[]);
    assert_holds_refusal(&out, "answerer", &[(&answered.identity(), "answer")]);
    assert_eq!(env.snapshot_all(), before);

    env.init("r", &[]);
    env.init("passer", &[]);
    let passed = env.escalate("r", "q1", "session:passer");
    env.readdress(&passed, "passer", "person:owner");
    let before = env.snapshot_all();
    let out = env.cleanup("passer", &[]);
    assert_holds_refusal(&out, "passer", &[(&passed.identity(), "pass_up")]);
    assert_eq!(env.snapshot_all(), before);
}

#[test]
fn cancel_cleanup_is_refused_before_the_cancel() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("answerer", &[]);
    env.init("r", &[]);
    env.init("passer", &[]);
    let q = env.escalate("a", "q1", "person:owner");
    let answered = env.escalate("a", "q2", "session:answerer");
    env.answer(&answered, "answerer", "yes");
    let passed = env.escalate("r", "q1", "session:passer");
    env.readdress(&passed, "passer", "person:owner");

    let cases = [
        ("a", q.identity(), "raised"),
        ("answerer", answered.identity(), "answer"),
        ("passer", passed.identity(), "pass_up"),
    ];
    for (name, identity, held) in &cases {
        let before = env.snapshot_all();
        let out = env.run(&["cancel", name, "--cleanup"]);
        assert_holds_refusal(&out, name, &[(identity, held)]);
        assert_eq!(env.snapshot_all(), before, "the store changed for {name}");
        // Not cancelled: it still advances.
        let next = env.ok(&["next", name, "--no-cleanup"]).json();
        assert_eq!(next["state"], "work", "{name}: {next}");
    }
}

#[test]
fn the_refusal_follows_the_raisers_id_not_its_name() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("passer", &[]);
    env.init("answerer", &[]);
    let passed = env.escalate("a", "q1", "session:passer");
    env.readdress(&passed, "passer", "person:owner");
    let answered = env.escalate("a", "q2", "session:answerer");
    env.answer(&answered, "answerer", "yes");

    let out = env.cleanup("a", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    env.init("a", &[]);

    // The new `a` is joined to neither holder and is removed at its end.
    let h = env.hierarchy("a");
    assert_eq!(names_of(&h["members"]), vec!["a"], "{h:#}");
    assert_eq!(env.finish("a")["retention"], json!({"retained": false}));
    assert!(!env.exists("a"));

    // Neither holder refuses cleanup.
    for name in ["passer", "answerer"] {
        let out = env.cleanup(name, &[]);
        assert_eq!(out.code, 0, "{name}\n{}\n{}", out.stdout, out.stderr);
        assert!(out.json().get("orphaned_questions").is_none());
        assert!(!env.exists(name));
    }
}

#[test]
fn holds_that_no_open_question_rests_on_are_removed_without_force() {
    let env = Env::new();

    // The raiser of an answered question, then its answerer, whose answer
    // now aims at a session no longer in the store. (An answer that isn't
    // the one in effect is the `counted: false` and outranked cases below.)
    env.init("a", &[]);
    env.init("first", &[]);
    let q = env.escalate("a", "q1", "session:first");
    env.answer(&q, "first", "yes");
    let out = env.cleanup("a", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let out = env.cleanup("first", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);

    // A pass-up of a question since answered: `passer` passes it up to its
    // dispatcher, which answers it.
    env.init("r", &[]);
    env.init("answerer", &[]);
    env.init("passer", &["--dispatched-by", "answerer"]);
    let q = env.escalate("r", "q1", "session:passer");
    env.readdress(&q, "passer", "session:answerer");
    env.answer(&q, "answerer", "yes");
    let out = env.cleanup("passer", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);

    for name in ["a", "first", "passer"] {
        assert!(!env.exists(name), "{name} is still there");
    }
}

#[test]
fn a_forced_removal_of_the_answer_reopens_the_question() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    assert!(!env.listed_as_raised(&q));

    let before = env.snapshot_except("b");
    let out = env.cleanup("b", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(env.snapshot_except("b"), before);
    let v = out.json();
    assert_eq!(
        v["orphaned_questions"],
        json!([{"question": q.identity(), "held": "answer"}])
    );
    assert!(v["live_members"].is_array(), "{v}");
    assert!(
        out.stderr.contains("with --force") && out.stderr.contains(&q.identity()),
        "{}",
        out.stderr
    );
    assert!(!env.exists("b"));

    assert!(env.listed_as_raised(&q));
    let next = env.ok(&["next", "a", "--no-cleanup"]).json();
    assert!(next.get("questions").is_none(), "{next}");
    assert_eq!(
        env.finish("a")["retention"],
        json!({
            "retained": true,
            "reason": "open_question",
            "open_questions": [q.identity()],
        })
    );
}

#[test]
fn a_forced_removal_of_a_pass_up_returns_the_question_to_its_earlier_addressee() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("passer", &[]);
    let q = env.escalate("a", "q1", "session:passer");
    env.readdress(&q, "passer", "person:owner");
    let before = env.open("owner");
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0]["addressees"],
        json!([session("passer"), person("owner")])
    );

    let before = env.snapshot_except("passer");
    let out = env.cleanup("passer", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(env.snapshot_except("passer"), before);
    assert_eq!(
        out.json()["orphaned_questions"],
        json!([{"question": q.identity(), "held": "pass_up"}])
    );

    assert!(env.open("owner").is_empty());
    let at = env.at("a");
    assert_eq!(at.len(), 1, "{at:?}");
    assert_eq!(at[0]["identity"], q.identity().as_str());
    assert_eq!(at[0]["addressee"], session("passer"));
    assert_eq!(at[0]["addressees"], json!([session("passer")]));
}

#[test]
fn a_forced_removal_of_the_raiser_leaves_the_aimed_entries_listed() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("passer", &[]);
    let q = env.escalate("a", "q1", "session:passer");
    env.readdress(&q, "passer", "person:owner");

    let before = env.snapshot_except("a");
    let out = env.cleanup("a", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(env.snapshot_except("a"), before);
    assert_eq!(
        out.json()["orphaned_questions"],
        json!([{"question": q.identity(), "held": "raised"}])
    );
    assert!(!env.exists("a"));

    assert!(env.open("owner").is_empty());
    assert!(env.at("passer").is_empty());
    let listing = env
        .ok(&["decisions", "list", "passer", "--format", "v1"])
        .json();
    let entries = listing["decisions"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["decision"]["kind"] == "readdress"
            && e["decision"]["target"]["id"] == q.session_id.as_str()),
        "{listing:#}"
    );
}

#[test]
fn a_pinned_session_is_refused_for_its_pin_with_or_without_force() {
    let env = Env::new();
    env.init("a", &[]);
    env.escalate("a", "q1", "person:owner");
    env.ok(&["session", "pin", "a", "--reason", "x"]);
    let before = env.snapshot_all();
    for extra in [&[][..], &["--force"][..]] {
        let out = env.cleanup("a", extra);
        assert_eq!(out.code, 2, "{extra:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
        assert_eq!(env.snapshot_all(), before);
    }
}

#[test]
fn a_pinned_holder_of_an_answer_or_a_pass_up_is_refused_for_its_pin_even_with_force() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("answerer", &[]);
    env.init("r", &[]);
    env.init("passer", &[]);
    let answered = env.escalate("a", "q1", "session:answerer");
    env.answer(&answered, "answerer", "yes");
    let passed = env.escalate("r", "q1", "session:passer");
    env.readdress(&passed, "passer", "person:owner");
    for name in ["answerer", "passer"] {
        env.ok(&["session", "pin", name, "--reason", "x"]);
    }

    let before = env.snapshot_all();
    for name in ["answerer", "passer"] {
        for extra in [&[][..], &["--force"][..]] {
            let out = env.cleanup(name, extra);
            assert_eq!(
                out.code, 2,
                "{name} {extra:?}\n{}\n{}",
                out.stdout, out.stderr
            );
            assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
            assert_eq!(env.snapshot_all(), before, "{name} {extra:?}");
        }
        // `koto cancel --cleanup` too, before anything is cancelled.
        let out = env.run(&["cancel", name, "--cleanup"]);
        assert_eq!(out.code, 2, "{name}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
        assert_eq!(env.snapshot_all(), before, "{name} cancel");
    }
    assert!(env
        .open("owner")
        .iter()
        .any(|q| q["identity"] == passed.identity().as_str()));
}

#[test]
fn cleanup_of_a_session_holding_no_question_prints_what_it_did_before() {
    let env = Env::new();
    for extra in [&[][..], &["--force"][..]] {
        env.init("a", &[]);
        let out = env.cleanup("a", extra);
        assert_eq!(out.code, 0, "{extra:?}\n{}\n{}", out.stdout, out.stderr);
        let v = out.json();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec!["children", "cleaned_up", "live_members", "name"],
            "{extra:?}: {v}"
        );
        assert_eq!(
            v,
            json!({"name": "a", "cleaned_up": true, "children": [], "live_members": []}),
            "{extra:?}"
        );
        assert!(!env.exists("a"), "{extra:?}");
    }
}

#[test]
fn force_leaves_children_hierarchy_members_and_the_raiser_byte_identical() {
    let env = Env::new();
    env.init("coord", &[]);
    env.init("b", &["--dispatched-by", "coord"]);
    env.init("child", &["--parent", "b"]);
    env.init("a", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");

    let before = env.snapshot_except("b");
    let out = env.cleanup("b", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(
        out.json()["orphaned_questions"],
        json!([{"question": q.identity(), "held": "answer"}])
    );
    assert!(!env.exists("b"));
    // The child, the dispatcher and the raiser: every byte as it was.
    assert_eq!(env.snapshot_except("b"), before);
    for name in ["coord", "child", "a"] {
        assert!(env.exists(name), "{name} is gone");
    }
}

// ===== Replacing a finished holder =====

#[test]
fn a_replace_over_a_finished_question_holder_is_refused_and_moves_nothing() {
    let env = Env::new();
    // A raiser, kept at its end for its open question.
    env.init("a", &[]);
    let raised = env.escalate("a", "q1", "person:owner");
    assert_eq!(env.finish("a")["retention"]["reason"], "open_question");
    // A pass-up holder, kept with the raiser's hierarchy.
    env.init("r", &[]);
    env.init("passer", &[]);
    let passed = env.escalate("r", "q1", "session:passer");
    env.readdress(&passed, "passer", "person:owner");
    env.finish("passer");
    // The holder of the answer in effect.
    env.init("asker", &[]);
    env.init("answerer", &[]);
    let answered = env.escalate("asker", "q1", "session:answerer");
    env.answer(&answered, "answerer", "yes");
    env.finish("answerer");

    let cases = [
        ("a", raised.identity(), "raised"),
        ("passer", passed.identity(), "pass_up"),
        ("answerer", answered.identity(), "answer"),
    ];
    for (name, identity, held) in &cases {
        let before = env.snapshot_all();
        let out = env.replace(name);
        assert_replace_refusal(&out, name, &[(identity, held)]);
        assert_eq!(env.snapshot_all(), before, "the store changed for {name}");
        assert!(!env.exists(&format!("{name}_r1")), "{name} was moved aside");
    }
    // Each question reads as it did.
    let open = identities(&env.open("owner"));
    assert_eq!(open, vec![raised.identity(), passed.identity()]);
    assert!(!env.listed_as_raised(&answered));

    // The way out the message names: remove it with --force, then init.
    env.ok(&["session", "cleanup", "a", "--force"]);
    let out = env.replace("a");
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["outcome"], "created");
}

// ===== By-rule prunes keep a holder whose raiser stays =====

/// `a` asks `b`, `b` answers; both end and the retention passes.
fn answered_pair(env: &Env) -> Rec {
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    env.finish_env(&FAST, "a");
    env.finish_env(&FAST, "b");
    settle();
    q
}

/// Assert `detail` keeps a holder of `q`'s answer for its raiser `a`.
fn assert_kept_for_raiser(detail: &str, q: &Rec) {
    assert!(
        detail.contains(&q.identity())
            && detail.contains("holds the answer in effect")
            && detail.contains("its raiser a isn't removed with it"),
        "{detail}"
    );
}

#[test]
fn workspace_prune_of_the_answerer_alone_keeps_it_while_the_asker_stays() {
    let env = Env::new();
    let q = answered_pair(&env);

    let out = env.run_env(&FAST, &["workspace", "prune", "--root", "b", "--yes"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let report = out.last_json();
    assert_eq!(report["removed"], json!([]), "{report:#}");
    assert_eq!(report["pruned"], false, "{report:#}");
    let kept = report["kept"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "b")
        .unwrap_or_else(|| panic!("{report:#}"));
    assert_kept_for_raiser(kept["reason"].as_str().unwrap(), &q);
    assert!(env.exists("a") && env.exists("b"));
    // The question is still answered.
    assert!(!env.listed_as_raised(&q));
}

#[test]
fn workspace_prune_removes_asker_and_answerer_together() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &["--parent", "a"]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    env.finish_env(&FAST, "b");
    env.finish_env(&FAST, "a");
    settle();

    let out = env.run_env(&FAST, &["workspace", "prune", "--root", "a", "--yes"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    let report = out.last_json();
    let mut removed: Vec<String> = report["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    removed.sort();
    assert_eq!(removed, vec!["a", "b"], "{report:#}");
    assert!(!env.exists("a") && !env.exists("b"));
}

#[test]
fn session_prune_apply_plan_keeps_an_answerer_whose_asker_stays_and_an_open_raiser() {
    let env = Env::new();
    // `a` asked `b`, which answered; `r` raised a question still open;
    // `z` holds nothing. `b`, `r` and `z` end first, `a` three seconds
    // later.
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    env.init("r", &[]);
    let open = env.escalate("r", "q1", "person:owner");
    env.init("z", &[]);
    env.finish_env(&FAST, "b");
    env.finish_env(&FAST, "r");
    env.ok_env(
        &FAST,
        &["next", "z", "--with-data", r#"{"go":"go"}"#, "--no-cleanup"],
    );
    std::thread::sleep(std::time::Duration::from_secs(3));
    env.finish_env(&FAST, "a");
    settle();

    // `b`, `r` and `z` stopped over four seconds ago, `a` about two: the
    // asker stays.
    let preview = env.prune(&["--older-than", "4s"]);
    assert_eq!(names_of(&preview["remove"]), vec!["z"], "{preview:#}");
    let kept = kept_entry(&preview, "b");
    assert_eq!(kept["rule"], "h", "{kept}");
    assert_kept_for_raiser(kept["detail"].as_str().unwrap(), &q);
    let kept = kept_entry(&preview, "r")["detail"].as_str().unwrap();
    assert!(
        kept.contains(&format!("holds open question {}", open.identity())),
        "{kept}"
    );
    let token = preview["plan"].as_str().unwrap().to_string();

    // What the apply may change: the removed session, the wakes, and the
    // stored plan it consumes.
    let unchanged = |env: &Env| -> BTreeMap<PathBuf, Vec<u8>> {
        let plans = Path::new("sessions").join(".prune-plans");
        env.snapshot_except("z")
            .into_iter()
            .filter(|(p, _)| !p.starts_with(&plans))
            .collect()
    };
    let before = unchanged(&env);
    let applied = env.prune(&["--apply", "--plan", &token]);
    assert_eq!(
        names_of(&applied["removed"]),
        names_of(&preview["remove"]),
        "{applied:#}"
    );
    assert_eq!(applied["skipped"], json!([]), "{applied:#}");
    assert_eq!(applied["failed"], json!([]), "{applied:#}");
    assert_eq!(names_of(&applied["kept"]), names_of(&preview["kept"]));
    assert_eq!(unchanged(&env), before);
    assert!(!env.exists("z"));
    for name in ["a", "b", "r"] {
        assert!(env.exists(name), "{name}");
    }
    assert!(!env.listed_as_raised(&q));
    assert!(env.listed_as_raised(&open));
}

#[test]
fn session_prune_older_than_keeps_an_answerer_whose_asker_is_too_young() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    env.finish_env(&FAST, "b");
    std::thread::sleep(std::time::Duration::from_secs(3));
    env.finish_env(&FAST, "a");
    settle();

    // `b` stopped over four seconds ago, `a` about two.
    let preview = env.prune(&["--older-than", "4s"]);
    assert!(
        preview["remove"].as_array().unwrap().is_empty(),
        "{preview:#}"
    );
    let kept = kept_entry(&preview, "b");
    assert_eq!(kept["rule"], "h", "{kept}");
    assert_kept_for_raiser(kept["detail"].as_str().unwrap(), &q);

    let applied = env.prune(&["--older-than", "4s", "--apply"]);
    assert_eq!(applied["removed"], json!([]), "{applied:#}");
    assert!(env.exists("a") && env.exists("b"));
    assert!(!env.listed_as_raised(&q));

    // Both old enough: removed together.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let applied = env.prune(&["--older-than", "3s", "--apply"]);
    assert_eq!(names_of(&applied["removed"]), vec!["a", "b"], "{applied:#}");
    assert!(!env.exists("a") && !env.exists("b"));
}

#[test]
fn session_prune_by_execution_dir_keeps_an_answerer_whose_asker_is_elsewhere() {
    let env = Env::new();
    let sub = env.root.join("ws").join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub_arg = sub.to_string_lossy().into_owned();
    env.init("a", &[]);
    env.init("b", &["--execution-dir", sub_arg.as_str()]);
    let q = env.escalate("a", "q1", "session:b");
    env.answer(&q, "b", "yes");
    env.finish_env(&FAST, "a");
    let out = env.run_at(
        &sub,
        &FAST,
        &["next", "b", "--with-data", r#"{"go":"go"}"#],
        None,
    );
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    settle();

    let preview = env.prune(&["--execution-dir", sub_arg.as_str()]);
    assert!(
        preview["remove"].as_array().unwrap().is_empty(),
        "{preview:#}"
    );
    assert_kept_for_raiser(kept_entry(&preview, "b")["detail"].as_str().unwrap(), &q);
    let applied = env.prune(&["--execution-dir", sub_arg.as_str(), "--apply"]);
    assert_eq!(applied["removed"], json!([]), "{applied:#}");
    assert!(env.exists("a") && env.exists("b"));
    assert!(!env.listed_as_raised(&q));

    // A directory holding both: removed together.
    let ws = env.root.join("ws").to_string_lossy().into_owned();
    let applied = env.prune(&["--execution-dir", ws.as_str(), "--apply"]);
    assert_eq!(names_of(&applied["removed"]), vec!["a", "b"], "{applied:#}");
    assert!(!env.exists("a") && !env.exists("b"));
}

// ===== What closes a question, and which entry holds it =====

/// Assert a plain `koto session cleanup <name>`, without `--force`, removed
/// it and reported nothing orphaned.
fn assert_cleaned_without_force(env: &Env, name: &str) {
    let out = env.cleanup(name, &[]);
    assert_eq!(out.code, 0, "{name}\n{}\n{}", out.stdout, out.stderr);
    assert!(
        out.json().get("orphaned_questions").is_none(),
        "{}",
        out.stdout
    );
    assert!(!env.exists(name), "{name} is still there");
}

#[test]
fn a_withdrawn_question_is_not_open_and_holds_nothing() {
    let env = Env::new();
    // At the terminal tick.
    env.init("w1", &[]);
    let q = env.escalate("w1", "q1", "person:owner");
    env.withdraw(&q, "w1", "not needed");
    assert!(!env.listed_as_raised(&q));
    assert!(env.open("owner").is_empty());
    assert_eq!(env.finish("w1")["retention"], json!({"retained": false}));
    assert!(!env.exists("w1"));

    // At cleanup.
    env.init("w2", &[]);
    let q = env.escalate("w2", "q1", "person:owner");
    env.withdraw(&q, "w2", "not needed");
    assert_cleaned_without_force(&env, "w2");
}

#[test]
fn a_settled_question_is_not_open_and_holds_nothing() {
    let env = Env::new();
    env.init("b", &[]);
    // At the terminal tick.
    env.init("s1", &[]);
    let q = env.escalate("s1", "q1", "session:b");
    env.settle_q(&q, "s1");
    assert!(!env.listed_as_raised(&q));
    assert_eq!(env.finish("s1")["retention"], json!({"retained": false}));
    assert!(!env.exists("s1"));

    // At cleanup, of the raiser and of the addressee it waited on.
    env.init("s2", &[]);
    let q = env.escalate("s2", "q1", "session:b");
    env.settle_q(&q, "s2");
    assert_cleaned_without_force(&env, "s2");
    assert_cleaned_without_force(&env, "b");
}

#[test]
fn an_answer_that_doesnt_count_holds_nothing() {
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    env.init("x", &[]);
    let q1 = env.escalate("a", "q1", "session:b");
    let q2 = env.escalate("a", "q2", "session:b");
    // `b`'s answer to q2, placed in `x` as an answer to q1 recorded there:
    // `x` isn't q1's addressee, so it doesn't count.
    let id = env.answer(&q2, "b", "planted");
    let mut body = env.stored("b", &q2, &id);
    let judged = env
        .ok(&[
            "decisions",
            "record",
            "x",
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
    body["session"] = judged["decision"]["session"].clone();
    body["id"] = json!("000000000050");
    body["target"]["decision"] = json!(q1.id);
    body["subject"]["id"] = json!(q1.id);
    env.plant("x", &q1, "000000000050", &body);
    let shown = env.show("x", "000000000050");
    assert_eq!(shown["counted"], false, "{shown}");
    assert_eq!(shown["governs"], false, "{shown}");
    assert!(env.listed_as_raised(&q1));

    assert_cleaned_without_force(&env, "x");
    // q1 still waits on `b`; its raiser still holds it.
    assert!(env.listed_as_raised(&q1));
    assert_holds_refusal(&env.cleanup("a", &[]), "a", &[(&q1.identity(), "raised")]);
}

#[test]
fn a_persons_answer_in_effect_is_the_hold_and_the_outranked_answer_is_released() {
    let _records = fx::Records::new();
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    env.init("p", &[]);
    let (q, header) = env.raise_for_person("a", "q1", "session:b");
    let by_session = env.answer(&q, "b", "Postgres");
    let by_person = env.person_answer(&q, &header, "p");
    let s = env.show("b", &by_session);
    assert_eq!(
        (&s["counted"], &s["governs"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(env.show("p", &by_person)["governs"], true);

    // The person's answer is the one in effect and reads verified here:
    // its holder is refused for it, by cleanup and by a replace once it
    // has finished, which keeps it for that answer.
    let answer = answer_identity(&env, "p", &by_person);
    let before = env.snapshot_all();
    let out = env.cleanup("p", &[]);
    assert_person_refusal(&out, "p", &q, &answer, false);
    assert_eq!(env.snapshot_all(), before);
    assert_eq!(
        env.finish("p")["retention"],
        json!({
            "retained": true,
            "reason": "person_answer",
            "answered_questions": [q.identity()],
        })
    );
    let before = env.snapshot_all();
    assert_person_refusal(&env.replace("p"), "p", &q, &answer, true);
    assert_eq!(env.snapshot_all(), before);

    // The outranked session answer holds nothing.
    assert_cleaned_without_force(&env, "b");
    assert!(!env.listed_as_raised(&q));
    assert!(env.exists("p") && env.exists("a"));
}

#[test]
fn a_pass_up_that_doesnt_count_holds_nothing() {
    let env = Env::new();
    env.init("r", &[]);
    env.init("d", &[]);
    env.init("passer", &["--dispatched-by", "d"]);
    let q = env.escalate("r", "q1", "session:passer");
    let id = env.readdress(&q, "passer", "session:d");
    // Edited to a destination other than the dispatcher it recorded: the
    // destination rule leaves it out of the history.
    let mut body = env.stored("passer", &q, &id);
    body["subject"]["recipient"] = json!("session:elsewhere");
    env.plant("passer", &q, &id, &body);
    let shown = env.show("passer", &id);
    assert_eq!(shown["counted"], false, "{shown}");
    assert_eq!(shown["reason"], "destination", "{shown}");
    let at = env.at("r");
    assert_eq!(at.len(), 1, "{at:?}");
    assert_eq!(at[0]["addressees"], json!([session("passer")]));

    assert_cleaned_without_force(&env, "passer");
    assert!(env.listed_as_raised(&q));
}

// ===== A verified person answer keeps its holder =====

#[test]
fn cleanup_refuses_the_holder_of_a_verified_person_answer_after_its_raiser_is_gone() {
    let _records = fx::Records::new();
    let env = Env::new();
    let (q, answer) = verified_without_raiser(&env);

    let before = env.snapshot_all();
    let out = env.cleanup("b", &[]);
    assert_person_refusal(&out, "b", &q, &answer, false);
    assert_eq!(env.snapshot_all(), before);
    assert!(env.exists("b"));

    // `--force` removes exactly `b`, listed with its warning.
    let before = env.snapshot_except("b");
    let out = env.cleanup("b", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(env.snapshot_except("b"), before);
    assert_eq!(
        out.json()["orphaned_questions"],
        json!([person_hold(&q, &answer)])
    );
    assert!(
        out.stderr.contains("with --force")
            && out.stderr.contains("holds the verified person answer")
            && out.stderr.contains(&q.identity())
            && out.stderr.contains(&answer),
        "{}",
        out.stderr
    );
    assert!(!env.exists("b"));
}

#[test]
fn a_verified_person_answer_keeps_its_holder_at_its_tick_and_through_every_prune() {
    let _records = fx::Records::new();
    let env = Env::new();
    let (q, _) = verified_without_raiser(&env);
    let id = q.identity();

    assert_eq!(
        env.finish_env(&FAST, "b")["retention"],
        json!({
            "retained": true,
            "reason": "person_answer",
            "answered_questions": [id],
        })
    );
    assert!(env.exists("b"));
    settle();

    let h = env
        .ok_env(&FAST, &["session", "hierarchy", "b", "--json"])
        .json();
    assert_eq!(h["kept"], true, "{h:#}");
    let keepers = h["keepers"].as_array().unwrap();
    assert_eq!(keepers.len(), 1, "{h:#}");
    assert_eq!(keepers[0]["name"], "b");
    assert_eq!(keepers[0]["alive"], false);
    assert_eq!(keepers[0]["answered_questions"], json!([id]));
    let says = format!("b holds a verified person answer to question {id}");

    let preview = env.prune(&[]);
    assert!(
        preview["remove"].as_array().unwrap().is_empty(),
        "{preview:#}"
    );
    let detail = kept_entry(&preview, "b")["detail"].as_str().unwrap();
    assert!(detail.contains(&says), "{detail}");

    for args in [
        &["--apply", "--all"][..],
        &["--older-than", "1s", "--apply"][..],
    ] {
        let applied = env.prune(args);
        assert_eq!(applied["removed"], json!([]), "{args:?}: {applied:#}");
        assert_eq!(names_of(&applied["kept"]), vec!["b"], "{args:?}");
        assert!(env.exists("b"), "{args:?}");
    }

    let out = env.run_env(&FAST, &["workspace", "prune", "--root", "b", "--yes"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.last_json()["removed"], json!([]));
    assert!(env.exists("b"));
}

#[test]
fn a_session_answer_or_a_remote_reading_person_answer_goes_once_its_raiser_is_gone() {
    let _records = fx::Records::new();
    let env = Env::new();
    env.init("a", &[]);
    // `s` holds only a session's answer.
    env.init("s", &[]);
    let by_session = env.escalate("a", "q1", "session:s");
    env.answer(&by_session, "s", "yes");
    // `r` and `t` each hold only a person's answer that reads as a remote
    // session's answer: this host's note in their directories is gone.
    env.init("r", &[]);
    env.init("t", &[]);
    let mut remote = Vec::new();
    for (holder, question, call) in [
        ("r", "q2", "toolu_ZQXMARKERretention02"),
        ("t", "q3", "toolu_ZQXMARKERretention03"),
    ] {
        let (q, header) = env.raise_for_person("a", question, "person:owner");
        let id = env.person_answer_at(&q, &header, holder, call);
        std::fs::remove_file(env.sessions().join(holder).join("koto-verified-here")).unwrap();
        assert_eq!(
            env.show(holder, &id)["reading"],
            "a remote session's answer"
        );
        remote.push(q);
    }

    // While the raiser is here, the session's answer holds as before, and
    // the remote-reading answers, which don't count for a question waiting
    // on a person, hold nothing.
    assert_holds_refusal(
        &env.cleanup("s", &[]),
        "s",
        &[(&by_session.identity(), "answer")],
    );
    for q in &remote {
        assert!(env.listed_as_raised(q));
    }

    let out = env.cleanup("a", &["--force"]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);

    // Removed without force, by cleanup and at the terminal tick.
    assert_cleaned_without_force(&env, "s");
    assert_cleaned_without_force(&env, "r");
    assert_eq!(env.finish("t")["retention"], json!({"retained": false}));
    assert!(!env.exists("t"));
}

#[test]
fn cancel_cleanup_and_replace_refuse_the_holder_of_a_verified_person_answer() {
    let _records = fx::Records::new();
    let env = Env::new();
    let (q, answer) = verified_without_raiser(&env);

    let before = env.snapshot_all();
    let out = env.run(&["cancel", "b", "--cleanup"]);
    assert_person_refusal(&out, "b", &q, &answer, false);
    assert_eq!(env.snapshot_all(), before);
    // Not cancelled: it still advances.
    let next = env.ok(&["next", "b", "--no-cleanup"]).json();
    assert_eq!(next["state"], "work", "{next}");

    assert_eq!(env.finish("b")["retention"]["reason"], "person_answer");
    let before = env.snapshot_all();
    let out = env.replace("b");
    assert_person_refusal(&out, "b", &q, &answer, true);
    assert_eq!(env.snapshot_all(), before);
    assert!(!env.exists("b_r1"), "b was moved aside");
}

#[test]
fn a_pinned_holder_of_a_verified_person_answer_is_refused_for_its_pin_even_with_force() {
    let _records = fx::Records::new();
    let env = Env::new();
    env.init("a", &[]);
    env.init("b", &[]);
    let (q, header) = env.raise_for_person("a", "q1", "person:owner");
    let id = env.person_answer_at(&q, &header, "b", "toolu_ZQXMARKERretention04");
    assert_eq!(env.show("b", &id)["reading"], "verified");
    // The raiser goes, so what `b` holds is the person answer alone.
    let out = env.cleanup("a", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    env.ok(&["session", "pin", "b", "--reason", "x"]);

    let before = env.snapshot_all();
    for extra in [&[][..], &["--force"][..]] {
        let out = env.cleanup("b", extra);
        assert_eq!(out.code, 2, "{extra:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
        assert_eq!(env.snapshot_all(), before, "{extra:?}");
    }
    let out = env.run(&["cancel", "b", "--cleanup"]);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["error"]["code"], "pinned", "{}", out.stdout);
    assert_eq!(env.snapshot_all(), before, "cancel");
    assert_eq!(env.show("b", &id)["reading"], "verified");
}

// ===== Decisions that can't be read =====

#[test]
fn unreadable_decisions_refuse_cleanup_cancel_and_replace_and_remove_nothing() {
    let env = Env::new();
    env.init("a", &[]);
    env.escalate("a", "q1", "person:owner");
    // `d` answered `c`'s question; `c`'s decisions will be unreadable.
    env.init("c", &[]);
    env.init("d", &[]);
    let cq = env.escalate("c", "q1", "session:d");
    env.answer(&cq, "d", "yes");

    let before = env.snapshot_all();
    let Some(locked) = env.lock_decisions("a") else {
        return;
    };
    let out = env.cleanup("a", &[]);
    drop(locked);
    assert_unreadable_refusal(&out, "a", "a");
    assert_eq!(out.json()["error"]["questions"], json!([]));
    assert_eq!(env.snapshot_all(), before);

    let locked = env.lock_decisions("a").unwrap();
    let out = env.run(&["cancel", "a", "--cleanup"]);
    drop(locked);
    assert_unreadable_refusal(&out, "a", "a");
    assert_eq!(env.snapshot_all(), before);

    // The answerer of a question whose session can't be read.
    let locked = env.lock_decisions("c").unwrap();
    let out = env.cleanup("d", &[]);
    drop(locked);
    assert_unreadable_refusal(&out, "d", "c");
    assert_eq!(env.snapshot_all(), before);

    // The replace of a finished session whose decisions can't be read.
    assert_eq!(env.finish("a")["retention"]["reason"], "open_question");
    let before = env.snapshot_all();
    let locked = env.lock_decisions("a").unwrap();
    let out = env.replace("a");
    drop(locked);
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["code"], "holds_question", "{v}");
    assert_eq!(v["command"], "init", "{v}");
    assert!(
        v["decisions_unreadable"][0]
            .as_str()
            .is_some_and(|u| u.contains("'a'")),
        "{v}"
    );
    let message = v["error"].as_str().unwrap();
    assert!(message.contains("can't be read"), "{v}");
    assert!(
        message.starts_with("finished session 'a' wasn't replaced: "),
        "{message}"
    );
    assert_unreadable_way_out(message, "a", ", then run koto init again");
    assert_eq!(env.snapshot_all(), before);
    assert!(!env.exists("a_r1"));
}

#[test]
fn a_refusal_for_holds_and_unreadable_decisions_keeps_the_hold_wording() {
    let env = Env::new();
    // `d` raised an open question and answered `c`'s, whose decisions
    // will be unreadable.
    env.init("c", &[]);
    env.init("d", &[]);
    let raised = env.escalate("d", "q1", "person:owner");
    let cq = env.escalate("c", "q1", "session:d");
    env.answer(&cq, "d", "yes");

    let before = env.snapshot_all();
    let Some(locked) = env.lock_decisions("c") else {
        return;
    };
    let out = env.cleanup("d", &[]);
    let cancel = env.run(&["cancel", "d", "--cleanup"]);
    drop(locked);
    for out in [&out, &cancel] {
        assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
        let err = &out.json()["error"];
        assert_eq!(err["code"], "holds_question", "{err}");
        assert_eq!(
            err["questions"],
            json!([{"question": raised.identity(), "held": "raised"}]),
            "{err}"
        );
        assert!(err["decisions_unreadable"][0]
            .as_str()
            .is_some_and(|u| u.contains("'c'")));
        let message = err["message"].as_str().unwrap();
        assert!(
            message.contains(&raised.identity()) && message.contains("can't be read"),
            "{message}"
        );
        assert!(
            message.ends_with(
                ". --force removes the session without checking what couldn't be read. \
                 Answer, reverse or pass the question first, or remove the session anyway \
                 with: koto session cleanup d --force"
            ),
            "{message}"
        );
    }
    assert_eq!(env.snapshot_all(), before);
}

#[test]
fn a_forced_cleanup_of_unreadable_decisions_warns_what_went_unchecked() {
    let env = Env::new();
    env.init("a", &[]);
    env.escalate("a", "q1", "person:owner");
    let Some(locked) = env.lock_decisions("a") else {
        return;
    };
    let out = env.cleanup("a", &["--force"]);
    drop(locked);
    // What follows is what koto did before questions were kept; only the
    // warning, said before anything goes, is new.
    assert!(
        out.stderr
            .contains("with --force without checking what it holds")
            && out.stderr.contains("the decisions of 'a'"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    assert_ne!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
}

// ===== Cloud backend =====

const BUCKET: &str = "koto-retention";
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

#[test]
fn a_cloud_cleanup_refusal_deletes_nothing_from_the_bucket() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let tmp = tempfile::TempDir::new().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (home, cache, ws) = (root.join("home"), root.join("cache"), root.join("ws"));
    for dir in [&home, &cache, &ws] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(ws.join("work.md"), TEMPLATE).unwrap();
    let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
    let run = |args: &[&str]| -> Out {
        let o = koto_command::koto_std()
            .env_clear()
            .current_dir(&ws)
            .env("PATH", format!("{}:{}", koto_dir.display(), SYSTEM_PATH))
            .env("HOME", &home)
            .env(
                koto_command::TEST_ACCOUNT_HOME,
                koto_command::test_account_home(),
            )
            .env("XDG_CACHE_HOME", &cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args)
            .output()
            .unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    };
    let ok = |args: &[&str]| -> Value {
        let out = run(args);
        assert_eq!(out.code, 0, "{args:?}\n{}\n{}", out.stdout, out.stderr);
        out.json()
    };

    ok(&["init", "a", "--template", "work.md"]);
    // An ask reaching a person cites the raiser's undecided attempt and
    // names its content.
    let attempt = ok(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=could not decide q1",
        "--subject",
        "result=undecided",
        "--by",
        "session",
    ]);
    let basis = format!("a:{}", attempt["id"].as_str().unwrap());
    let (shown, labels) = fx::shown(&fx::lines("accepted"), 1);
    let packet = format!("packet={}", fx::packet(&fx::content(&shown, &labels)));
    let recorded = ok(&[
        "decisions",
        "record",
        "a",
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=q1",
        "--subject",
        "text=which?",
        "--subject",
        "recipient=person:owner",
        "--subject",
        &packet,
        "--basis",
        &basis,
        "--by",
        "session",
    ]);
    let identity = format!(
        "{}/{}",
        recorded["decision"]["session"]["id"].as_str().unwrap(),
        recorded["id"].as_str().unwrap()
    );
    let local = home.join(".koto/sessions/a");
    assert!(local.is_dir(), "no local copy at {}", local.display());
    let (keys, files) = (s3.keys(), snapshot_dir(&local));
    assert!(!keys.is_empty());

    s3.clear_requests();
    let out = run(&["session", "cleanup", "a"]);
    assert_holds_refusal(&out, "a", &[(&identity, "raised")]);
    let deletes: Vec<String> = s3
        .requests()
        .iter()
        .filter(|r| r.method == "DELETE" || r.method == "POST")
        .map(|r| format!("{} {}", r.method, r.key))
        .collect();
    assert!(deletes.is_empty(), "the refusal deleted: {deletes:?}");
    assert_eq!(s3.keys(), keys);
    assert_eq!(snapshot_dir(&local), files);

    // `koto cancel --cleanup` is refused the same way.
    s3.clear_requests();
    let out = run(&["cancel", "a", "--cleanup"]);
    assert_holds_refusal(&out, "a", &[(&identity, "raised")]);
    assert!(
        s3.requests().iter().all(|r| r.method != "DELETE"),
        "{:?}",
        s3.requests()
    );
    assert_eq!(s3.keys(), keys);
    assert_eq!(snapshot_dir(&local), files);
}

// Typed needs: only an `ask` holds its raiser at the terminal tick and
// fails the owner gate. An open `action`, `check` or `review` need still
// lists in the reads, still keeps its raiser from cleanup, is named in the
// gate's `other_needs`, and counts toward the limit of twenty.

/// The options each need kind is raised with here.
fn need_of_kind(kind: &str) -> Value {
    let options = match kind {
        "ask" => json!([
            {"label": "yes", "meaning": "confirmed"},
            {"label": "no", "meaning": "declined"},
        ]),
        "action" => json!([
            {"label": "done", "meaning": "done"},
            {"label": "skip", "meaning": "declined"},
        ]),
        "check" => json!([
            {"label": "right", "meaning": "confirmed"},
            {"label": "wrong", "meaning": "overturned"},
        ]),
        "review" => json!([
            {"label": "approve", "meaning": "confirmed"},
            {"label": "reject", "meaning": "declined"},
        ]),
        other => panic!("no need kind {other}"),
    };
    let mut options = options;
    for o in options.as_array_mut().unwrap() {
        o["reason"] = json!("r");
    }
    json!({"need_kind": kind, "context": "c", "problem": "p", "options": options})
}

const OTHER_KINDS: [&str; 3] = ["action", "check", "review"];

impl Env {
    /// The `koto decisions record` arguments of a typed need raised in
    /// `name` to `recipient`, read from `need_file`.
    fn need_args(name: &str, question: &str, recipient: &str, need_file: &str) -> Vec<String> {
        [
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &format!("question={question}"),
            "--subject",
            &format!("text=what about {question}?"),
            "--subject",
            &format!("recipient={recipient}"),
            "--need-file",
            need_file,
            "--by",
            "session",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    /// Raise a typed need of `kind` in `name` to `recipient`.
    fn raise_kind_run(&self, name: &str, question: &str, kind: &str, recipient: &str) -> Out {
        // A typed ask, check or review reaching a person cites the raiser's
        // own undecided attempt; an action needs none.
        let attempt = (recipient.starts_with("person:") && kind != "action")
            .then(|| self.attempt(name, question, None));
        self.raise_kind_citing(name, question, kind, recipient, attempt.as_deref())
    }

    /// [`Env::raise_kind_run`] citing `name`'s attempt `attempt`, when given.
    fn raise_kind_citing(
        &self,
        name: &str,
        question: &str,
        kind: &str,
        recipient: &str,
        attempt: Option<&str>,
    ) -> Out {
        let file = self.root.join(format!("need-{name}-{question}.json"));
        std::fs::write(&file, serde_json::to_vec(&need_of_kind(kind)).unwrap()).unwrap();
        let mut args = Self::need_args(name, question, recipient, file.to_str().unwrap());
        if let Some(id) = attempt {
            let at = args.len() - 2;
            args.splice(at..at, ["--basis".to_string(), format!("{name}:{id}")]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run(&args);
        std::fs::remove_file(&file).unwrap();
        out
    }

    fn raise_kind(&self, name: &str, question: &str, kind: &str, recipient: &str) -> Rec {
        let out = self.raise_kind_run(name, question, kind, recipient);
        assert_eq!(out.code, 0, "{kind}: {}\n{}", out.stdout, out.stderr);
        let v = out.json();
        Rec {
            session: name.to_string(),
            id: v["id"].as_str().unwrap().to_string(),
            session_id: v["decision"]["session"]["id"].as_str().unwrap().to_string(),
        }
    }

    /// The owner gate over the tree at `position`: its exit code and verdict.
    fn owner_gate(&self, position: &str) -> (i32, Value) {
        let out = self.run(&[
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            position,
            "--gate",
        ]);
        (out.code, out.json())
    }

    /// The owner's scoped read of the tree at `position`.
    fn scoped(&self, position: &str) -> Vec<Value> {
        self.ok(&["decisions", "open", "--person", "owner", "--at", position])
            .json()["items"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Where `name` stores its own decision `id`.
    fn own_decision_path(&self, name: &str, id: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join("ctx/koto/decisions")
            .join(id)
    }

    /// Rewrite the stored subject field `field` of `q` to `value`: a record
    /// no current koto writes.
    fn plant_subject(&self, q: &Rec, field: &str, value: &str) {
        let path = self.own_decision_path(&q.session, &q.id);
        let mut body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        body["subject"][field] = json!(value);
        std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    }

    /// `person:owner` settles typed need `q` by picking `option`, in a reply
    /// typed at turn `turn` of the harness record (the caller holds a
    /// [`fx::Records`]), recorded in `in_session`.
    fn settle_by_option(&self, q: &Rec, in_session: &str, option: &str, turn: u64) {
        let shown = self.show(&q.session, &q.id);
        let header = shown["prompt_header"].as_str().unwrap().to_string();
        let labels: Vec<&str> = shown["decision"]["subject"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["label"].as_str().unwrap())
            .collect();
        let harness = fx::harness();
        let ask = format!("A{turn}");
        let reply = format!("R{turn}");
        let text = format!(
            "{}\n{}\n{}\n",
            typed_turn(&ask, 2 * turn, "the brief"),
            typed_said(&format!(
                "Waiting on you: {header}. Which option: {}?",
                labels.join(" or ")
            )),
            typed_turn(&reply, 2 * turn + 1, option),
        );
        fx::install(&harness, &text);
        let typed = format!("{harness}/{reply}");
        let digest = fx::packet(option.as_bytes());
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
                "--typed",
                &typed,
                "--digest",
                &digest,
                "--option",
                option,
            ],
        );
        assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    }
}

fn typed_turn(pid: &str, index: u64, text: &str) -> Value {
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

fn typed_said(text: &str) -> Value {
    json!({
        "type": "assistant",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "timestamp": fx::now(),
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    })
}

/// The gate's fields an `action`, `check` or `review` need must leave as
/// they are.
fn gate_counts(v: &Value) -> Value {
    json!({
        "pass": v["pass"],
        "open": v["open"],
        "closed": v["closed"],
        "unknown": v["unknown"],
    })
}

#[test]
fn action_check_and_review_needs_leave_the_terminal_tick_as_no_needs_do() {
    let env = Env::new();
    env.init("none", &[]);
    let none = env.finish("none")["retention"].clone();
    assert_eq!(none, json!({"retained": false}));

    env.init("others", &[]);
    for kind in OTHER_KINDS {
        env.raise_kind("others", kind, kind, "person:owner");
    }
    assert_eq!(env.finish("others")["retention"], none);

    // One ask beside them holds the raiser for the ask alone.
    env.init("with-ask", &[]);
    let others: Vec<String> = OTHER_KINDS
        .iter()
        .map(|k| env.raise_kind("with-ask", k, k, "person:owner").identity())
        .collect();
    let ask = env.raise_kind("with-ask", "ask", "ask", "person:owner");
    let end = env.finish("with-ask");
    assert_eq!(
        end["retention"],
        json!({
            "retained": true,
            "reason": "open_question",
            "open_questions": [ask.identity()],
        })
    );
    for id in &others {
        assert!(!end["retention"].to_string().contains(id.as_str()), "{end}");
    }

    // A question raised before typed needs still holds its raiser.
    env.init("untyped", &[]);
    let q = env.escalate("untyped", "q1", "person:owner");
    assert_eq!(
        env.finish("untyped")["retention"],
        json!({
            "retained": true,
            "reason": "open_question",
            "open_questions": [q.identity()],
        })
    );
}

#[test]
fn the_owner_gate_counts_only_asks_and_names_the_other_needs() {
    let env = Env::new();
    env.init("empty", &[]);
    env.init("raiser", &[]);
    let (code, empty) = env.owner_gate("empty");
    assert_eq!(code, 0, "{empty}");
    assert_eq!(empty["other_needs"], json!([]), "{empty}");

    let others: Vec<Rec> = OTHER_KINDS
        .iter()
        .map(|k| env.raise_kind("raiser", k, k, "person:owner"))
        .collect();
    let named: Vec<Value> = others
        .iter()
        .zip(OTHER_KINDS)
        .map(|(q, k)| json!({"identity": q.identity(), "need_kind": k}))
        .collect();
    let (code, v) = env.owner_gate("raiser");
    assert_eq!(code, 0, "{v}");
    assert_eq!(gate_counts(&v), gate_counts(&empty), "{v}");
    assert_eq!(v["pass"], true);
    assert_eq!(v["open"], json!([]));
    assert_eq!(v["other_needs"], Value::Array(named.clone()), "{v}");

    // The reads still list every one of them.
    let scoped: Vec<String> = env
        .scoped("raiser")
        .iter()
        .map(|i| i["identity"].as_str().unwrap().to_string())
        .collect();
    let at: Vec<String> = identities(&env.at("raiser"));
    for q in &others {
        assert!(scoped.contains(&q.identity()), "{scoped:?}");
        assert!(at.contains(&q.identity()), "{at:?}");
    }

    // An ask turns the gate, alone in `open`; the others stay named.
    let ask = env.raise_kind("raiser", "ask", "ask", "person:owner");
    let (code, v) = env.owner_gate("raiser");
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["pass"], false);
    let open: Vec<&str> = v["open"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["identity"].as_str().unwrap())
        .collect();
    assert_eq!(open, vec![ask.identity().as_str()], "{v}");
    assert_eq!(v["other_needs"], Value::Array(named), "{v}");
}

#[test]
fn an_action_settled_on_intent_never_enters_the_gates_closed_list() {
    let env = Env::new();
    env.init("raiser", &[]);
    let ask = env.raise_kind("raiser", "ask", "ask", "person:owner");
    let action = env.raise_kind("raiser", "action", "action", "person:owner");
    for q in [&ask, &action] {
        env.ok(&[
            "decisions",
            "settle-on-intent",
            &q.session,
            &q.id,
            "--in",
            "raiser",
            "--by",
            "session",
            "--words",
            "go ahead",
            "--source-link",
            "https://example.invalid/m/1",
        ]);
    }
    let (code, v) = env.owner_gate("raiser");
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["open"], json!([]), "{v}");
    assert_eq!(
        v["closed"],
        json!([{"identity": ask.identity(), "kind": "settled-on-intent"}]),
        "{v}"
    );
    assert_eq!(v["other_needs"], json!([]), "{v}");
}

#[test]
fn cleanup_refuses_a_raiser_holding_only_an_open_action() {
    let env = Env::new();
    env.init("a", &[]);
    let q = env.raise_kind("a", "act", "action", "person:owner");
    let before = env.snapshot_all();
    let out = env.cleanup("a", &[]);
    assert_holds_refusal(&out, "a", &[(&q.identity(), "raised")]);
    assert_eq!(env.snapshot_all(), before);
    assert_eq!(identities(&env.open("owner")), vec![q.identity()]);
}

/// A raise or pass-up refused at the limit of twenty, on `field`, saying
/// "open needs", with nothing written in the session store.
fn assert_needs_limit(env: &Env, out: &Out, before: &BTreeMap<PathBuf, Vec<u8>>, field: &str) {
    assert_eq!(out.code, 2, "{}\n{}", out.stdout, out.stderr);
    let v = out.json();
    assert_eq!(v["field"], field, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(error.contains("open needs"), "{error}");
    assert!(!error.contains("open questions"), "{error}");
    assert!(error.contains("twenty"), "{error}");
    let after = snapshot_dir(&env.sessions());
    let changed: Vec<&PathBuf> = after
        .keys()
        .chain(before.keys())
        .filter(|k| after.get(*k) != before.get(*k))
        .collect();
    assert!(changed.is_empty(), "the refusal changed {changed:?}");
}

#[test]
fn twenty_open_needs_of_every_kind_refuse_the_next_until_one_is_settled() {
    let env = Env::new();
    let _records = fx::Records::new();
    env.init("full", &[]);
    env.init("b", &[]);
    env.init("answerer", &[]);
    let up = env.escalate("full", "up", "session:b");
    let mut raised: Vec<(String, Rec)> = Vec::new();
    for kind in ["ask", "action", "check", "review"] {
        for i in 0..5 {
            let q = env.raise_kind("full", &format!("{kind}-{i}"), kind, "person:owner");
            raised.push((kind.to_string(), q));
        }
    }

    // The attempts the refused raise and pass-up cite are recorded first,
    // so the refusals alone must leave the store as it was.
    let attempt = env.attempt("full", "one-more", None);
    let tied = format!("full:{}", up.id);
    let passer = format!("full:{}", env.attempt("full", "up", Some(&tied)));
    let before = snapshot_dir(&env.sessions());
    let out = env.raise_kind_citing("full", "one-more", "ask", "person:owner", Some(&attempt));
    assert_needs_limit(&env, &out, &before, "subject.recipient");
    let out = env.run(&[
        "decisions",
        "readdress",
        "full",
        &up.id,
        "--in",
        "full",
        "--to",
        "person:owner",
        "--basis",
        &passer,
        "--by",
        "session",
    ]);
    assert_needs_limit(&env, &out, &before, "to");

    // Settling an action by option frees a place for the next raise.
    let action = &raised.iter().find(|(k, _)| k == "action").unwrap().1;
    env.settle_by_option(action, "answerer", "done", 1);
    env.raise_kind("full", "twentieth", "check", "person:owner");
    let attempt = env.attempt("full", "one-more", None);
    let before = snapshot_dir(&env.sessions());
    let out = env.raise_kind_citing("full", "one-more", "ask", "person:owner", Some(&attempt));
    assert_needs_limit(&env, &out, &before, "subject.recipient");

    // Settling an ask by option frees one for the next pass-up.
    let ask = &raised.iter().find(|(k, _)| k == "ask").unwrap().1;
    env.settle_by_option(ask, "answerer", "yes", 2);
    env.readdress(&up, "full", "person:owner");
}

#[test]
fn a_stored_need_of_unknown_kind_reads_as_an_ask_and_counts() {
    let env = Env::new();
    env.init("raiser", &[]);
    let q = env.raise_kind("raiser", "odd", "action", "person:owner");
    env.plant_subject(&q, "need_kind", "bogus");

    let items = env.scoped("raiser");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["need_kind"], "ask");
    let anomalies = items[0]["anomalies"].as_array().unwrap();
    assert!(
        anomalies
            .iter()
            .any(|a| a["reason"] == "need_kind_unknown" && a["need_kind"] == "bogus"),
        "{anomalies:?}"
    );
    let listed = env.open("owner");
    assert_eq!(listed[0]["need_kind"], "ask");
    assert_eq!(listed[0]["anomalies"][0]["reason"], "need_kind_unknown");

    let (code, v) = env.owner_gate("raiser");
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["open"][0]["identity"], q.identity().as_str(), "{v}");
    assert_eq!(v["other_needs"], json!([]), "{v}");

    assert_eq!(
        env.finish("raiser")["retention"],
        json!({
            "retained": true,
            "reason": "open_question",
            "open_questions": [q.identity()],
        })
    );
}

#[test]
fn a_stored_kind_on_a_question_to_a_session_reads_as_an_ask_and_counts() {
    let env = Env::new();
    env.init("lead", &[]);
    env.init("worker", &["--dispatched-by", "lead"]);
    let q = env.escalate("worker", "q1", "session:lead");
    env.plant_subject(&q, "need_kind", "action");

    let items = env.scoped("lead");
    let item = items
        .iter()
        .find(|i| i["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("not listed: {items:?}"));
    assert_eq!(item["need_kind"], "ask");
    assert!(
        item["anomalies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["reason"] == "need_kind_not_person" && a["need_kind"] == "action"),
        "{item}"
    );

    let (code, v) = env.owner_gate("lead");
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["open"][0]["identity"], q.identity().as_str(), "{v}");
    assert_eq!(v["other_needs"], json!([]), "{v}");

    assert_eq!(env.finish("worker")["retention"]["reason"], "open_question");
}

// ===== A batch parent replacing a running child =====
//
// B waits on A and is running when A is run again and fails: the parent then
// puts a skip marker in B's place. A child that holds something isn't
// removed for that. C waits on B, so it shows what the tasks behind a kept
// child do.

const BATCH_PARENT: &str = r#"---
name: batch
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: failed_batch
        when:
          gates.done.all_complete: true
          gates.done.needs_attention: true
      - target: summarize
        when:
          gates.done.all_complete: true
          gates.done.needs_attention: false
  summarize:
    terminal: true
  failed_batch:
    terminal: true
---

## plan

Plan.

## summarize

Summarize.

## failed_batch

Some tasks failed.
"#;

const BATCH_CHILD: &str = r#"---
name: child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      marker:
        type: enum
        required: true
        values: [done, fail]
    transitions:
      - target: done
        when:
          marker: done
      - target: failed
        when:
          marker: fail
  done:
    terminal: true
  failed:
    terminal: true
    failure: true
  skipped:
    terminal: true
    skipped_marker: true
---

## work

Work.

## done

Done.

## failed

Failed.

## skipped

Skipped.
"#;

/// A batch parent `p` with tasks A, B (waits on A) and C (waits on B), over
/// whichever store `run` uses; `base` is that store's folder on this host.
struct Batch<'a> {
    run: &'a dyn Fn(&[&str]) -> Out,
    base: PathBuf,
}

impl Batch<'_> {
    /// Write the templates into `dir`, the directory `run` works in, and
    /// drive the batch until B runs.
    fn with_b_running<'a>(run: &'a dyn Fn(&[&str]) -> Out, base: PathBuf, dir: &Path) -> Batch<'a> {
        std::fs::write(dir.join("batch.md"), BATCH_PARENT).unwrap();
        std::fs::write(dir.join("child.md"), BATCH_CHILD).unwrap();
        let batch = Batch { run, base };
        batch.ok(&["init", "p", "--template", "batch.md"]);
        let tasks = json!({"tasks": [
            {"name": "A", "waits_on": [], "vars": {}},
            {"name": "B", "waits_on": ["A"], "vars": {}},
            {"name": "C", "waits_on": ["B"], "vars": {}},
        ]});
        batch.ok(&["next", "p", "--with-data", &tasks.to_string()]);
        batch.drive("A", "done");
        let v = batch.tick();
        assert_eq!(batch.entry(&v, "B")["outcome"], "running", "{v:#}");
        batch
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = (self.run)(args);
        assert_eq!(out.code, 0, "{args:?}\n{}\n{}", out.stdout, out.stderr);
        out.last_json()
    }

    fn tick(&self) -> Value {
        self.ok(&["next", "p", "--no-cleanup"])
    }

    /// End task `task`'s child with `marker`, keeping its session.
    fn drive(&self, task: &str, marker: &str) {
        let data = json!({ "marker": marker }).to_string();
        let child = format!("p.{task}");
        self.ok(&["next", &child, "--no-cleanup", "--with-data", &data]);
    }

    /// Run A again and let it fail: rewound in place and registered again
    /// under the id it has, which is what `retry_failed` does.
    fn fail_a_again(&self) {
        use koto::session::SessionBackend;
        self.ok(&["rewind", "p.A"]);
        let store = koto::session::local::LocalBackend::with_base_dir(self.base.clone());
        let id = store.read_header("p.A").unwrap().session_id;
        let (_, events) = store.read_events("p").unwrap();
        koto::cli::child_list::register_child(
            &store,
            "p",
            koto::cli::child_list::current_epoch(&events),
            "p.A",
            "A",
            &id,
        )
        .unwrap();
        self.drive("A", "fail");
    }

    /// `task`'s entry in a parent tick's `materialized_children`.
    fn entry<'v>(&self, tick: &'v Value, task: &str) -> &'v Value {
        tick["scheduler"]["materialized_children"]
            .as_array()
            .unwrap_or_else(|| panic!("no children listed: {tick:#}"))
            .iter()
            .find(|c| c["task"] == task)
            .unwrap_or_else(|| panic!("{task} isn't listed: {tick:#}"))
    }

    /// B's files, without the two in which the cloud backend notes when this
    /// host last looked at the bucket: every tick of the parent writes them.
    fn files_of_b(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = snapshot_dir(&self.base.join("p.B"));
        files.remove(Path::new("cloud-sync.json"));
        files.remove(Path::new("cloud-check.json"));
        files
    }

    /// Tick the parent and assert that it left B as it was, that B's entry
    /// says why, that C still waits, and that the batch isn't complete.
    /// Returns what B's entry says it is kept for.
    fn assert_b_kept(&self) -> Value {
        let before = self.files_of_b();
        let v = self.tick();
        let after = self.files_of_b();
        let changed: BTreeSet<&PathBuf> = before
            .keys()
            .chain(after.keys())
            .filter(|f| before.get(*f) != after.get(*f))
            .collect();
        assert!(
            changed.is_empty(),
            "a parent doesn't remove a child that holds an open question or anything else \
             a person waits on, but this one changed B's {changed:?}: {v:#}"
        );
        assert_eq!(v["state"], "plan", "{v:#}");
        assert_eq!(v["scheduler"]["spawned_this_tick"], json!([]), "{v:#}");
        assert_eq!(v["scheduler"]["reclassified_this_tick"], false, "{v:#}");
        assert_eq!(v["scheduler"]["errored"], json!([]), "{v:#}");
        let b = self.entry(&v, "B");
        assert_eq!(b["outcome"], "running", "{b:#}");
        assert_eq!(b["state"], "work", "{b:#}");
        assert_eq!(self.entry(&v, "C")["outcome"], "blocked", "{v:#}");
        let gate = &v["blocking_conditions"][0];
        assert_eq!(gate["output"]["all_complete"], false, "{v:#}");

        let kept = b["kept"].clone();
        assert_eq!(kept["code"], "holds_question", "{b:#}");
        let message = kept["message"].as_str().unwrap();
        assert!(message.contains("'p.B'"), "{message}");
        assert!(!message.contains("--force"), "{message}");
        assert!(kept.get("force_command").is_none(), "{kept:#}");
        kept
    }

    /// Tick the parent and assert that B went as it does without a hold,
    /// and that the batch ends by itself on the tick after, with C skipped.
    fn assert_b_replaced(&self) {
        let v = self.tick();
        let b = self.entry(&v, "B");
        assert_eq!(b["outcome"], "skipped", "{b:#}");
        assert!(b.get("kept").is_none(), "{b:#}");
        assert_eq!(v["scheduler"]["reclassified_this_tick"], true, "{v:#}");
        let v = self.tick();
        assert_eq!(v["state"], "failed_batch", "{v:#}");
        let c = &v["batch_final_view"]["children"][2];
        assert_eq!(
            (&c["name"], &c["outcome"]),
            (&json!("p.C"), &json!("skipped")),
            "{v:#}"
        );
    }

    /// Cancel B, tick the parent without `--no-cleanup`, and assert that it
    /// ends with B failed and C skipped, that it keeps its children as any
    /// parent does, and that B's files are as the cancel left them.
    fn assert_ends_with_b_cancelled(&self) {
        self.ok(&["cancel", "p.B"]);
        let before = self.files_of_b();
        let v = self.ok(&["next", "p"]);
        assert_eq!(v["state"], "failed_batch", "{v:#}");
        let children = &v["batch_final_view"]["children"];
        let b = &children[1];
        assert_eq!(b["name"], "p.B", "{v:#}");
        assert_eq!(b["outcome"], "failure", "{v:#}");
        assert_eq!(b["reason"], "cancelled", "{v:#}");
        assert_eq!(children[2]["outcome"], "skipped", "{v:#}");
        assert_eq!(v["retention"]["reason"], "hierarchy", "{v:#}");
        assert_eq!(self.files_of_b(), before, "the parent changed B");
    }

    /// End B well and assert that the parent didn't replace it, and that C
    /// runs after it.
    fn assert_b_finishes(&self) {
        self.drive("B", "done");
        let v = self.tick();
        let b = self.entry(&v, "B");
        assert_eq!(b["outcome"], "success", "{b:#}");
        assert!(b.get("kept").is_none(), "{b:#}");
        assert_eq!(self.entry(&v, "C")["outcome"], "running", "{v:#}");
    }
}

/// What a kept child's message says of anything that closes a question.
const KEEPS_IN_TURN: &str = "What closes a question can keep the child too when it's recorded \
                             in the child itself: a person's answer then does so until the child \
                             finishes";

/// `kept`'s message names the question and says what ends the hold.
fn assert_message_names(kept: &Value, identity: &str, way_out: &str) {
    let message = kept["message"].as_str().unwrap();
    assert!(message.contains(identity), "{message}");
    assert!(message.contains(way_out), "{message}");
}

#[test]
fn a_running_batch_child_with_an_open_question_stays_until_its_answered_elsewhere() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    let (q, header) = env.raise_for_person("p.B", "q1", "person:owner");
    batch.fail_a_again();

    // Each tick looks again, and says the same while the question is open.
    for _ in 0..2 {
        let kept = batch.assert_b_kept();
        assert_eq!(
            kept["questions"],
            json!([{"question": q.identity(), "held": "raised"}])
        );
        assert!(kept.get("decisions_unreadable").is_none(), "{kept:#}");
        assert_message_names(&kept, &q.identity(), "answered or withdrawn");
        assert_eq!(identities(&env.open("owner")), vec![q.identity()]);
    }

    env.init("desk", &[]);
    env.person_answer(&q, &header, "desk");
    batch.assert_b_replaced();
}

#[test]
fn a_running_batch_child_holding_the_persons_answer_stays_until_it_finishes() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    // The person answered another session's question in B, and that session
    // is gone since.
    env.init("asker", &[]);
    let (q, header) = env.raise_for_person("asker", "q1", "person:owner");
    let answer = env.person_answer(&q, &header, "p.B");
    let out = env.cleanup("asker", &[]);
    assert_eq!(out.code, 0, "{}\n{}", out.stdout, out.stderr);
    batch.fail_a_again();

    let kept = batch.assert_b_kept();
    let answer = answer_identity(&env, "p.B", &answer);
    assert_eq!(kept["questions"], json!([person_hold(&q, &answer)]));
    assert_message_names(&kept, &q.identity(), "until the child finishes");
    batch.assert_b_finishes();
}

/// An answer entered through a program is recorded in the session that asked,
/// so answering B's question that way doesn't free B, as its message says
/// before.
#[test]
fn a_running_batch_child_answered_through_a_program_stays_until_it_finishes() {
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    let (q, _) = env.raise_for_person("p.B", "q1", "person:owner");
    batch.fail_a_again();
    let kept = batch.assert_b_kept();
    assert_eq!(kept["questions"][0]["held"], "raised", "{kept:#}");
    assert_message_names(&kept, &q.identity(), KEEPS_IN_TURN);

    let answer = env.program_answer(&q);
    assert_eq!(identities(&env.open("owner")), Vec::<String>::new());
    let kept = batch.assert_b_kept();
    let answer = answer_identity(&env, "p.B", &answer);
    assert_eq!(kept["questions"], json!([person_hold(&q, &answer)]));
    assert_message_names(&kept, &q.identity(), "It stays until the child finishes");
    batch.assert_b_finishes();
}

/// Another session's question, passed up in B to the person and answered in B:
/// B then holds the person's answer in place of the pass-up, as its message
/// says before.
#[test]
fn a_running_batch_child_answered_in_after_a_pass_up_stays_until_it_finishes() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    env.init("asker", &[]);
    let (q, header) = env.raise_for_person("asker", "q1", "session:p.B");
    env.readdress(&q, "p.B", "person:owner");
    batch.fail_a_again();
    let kept = batch.assert_b_kept();
    assert_eq!(
        kept["questions"],
        json!([{"question": q.identity(), "held": "pass_up"}])
    );
    assert_message_names(&kept, &q.identity(), "answered or withdrawn");
    assert_message_names(&kept, &q.identity(), KEEPS_IN_TURN);

    let answer = env.person_answer(&q, &header, "p.B");
    assert_eq!(identities(&env.open("owner")), Vec::<String>::new());
    let kept = batch.assert_b_kept();
    let answer = answer_identity(&env, "p.B", &answer);
    assert_eq!(kept["questions"], json!([person_hold(&q, &answer)]));
    assert_message_names(&kept, &q.identity(), "It stays until the child finishes");
    batch.assert_b_finishes();
}

/// koto reverses a question and never an answer, so the message names the
/// question as what is reversed, and doing that frees B.
#[test]
fn a_running_batch_child_holding_an_answer_stays_until_the_question_is_reversed() {
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    env.init("asker", &[]);
    let q = env.escalate("asker", "q1", "session:p.B");
    let answer = env.answer(&q, "p.B", "yes");
    batch.fail_a_again();
    let kept = batch.assert_b_kept();
    assert_eq!(
        kept["questions"],
        json!([{"question": q.identity(), "held": "answer"}])
    );
    assert_message_names(
        &kept,
        &q.identity(),
        &format!(
            "once the question {} is reversed or the session that asked is removed",
            q.identity()
        ),
    );

    let out = env.run(&[
        "decisions",
        "reverse",
        "p.B",
        &answer,
        "--in",
        "p.B",
        "--by",
        "session",
    ]);
    assert_ne!(out.code, 0, "{}", out.stdout);
    assert!(
        format!("{}{}", out.stdout, out.stderr).contains("an answer isn't reversed"),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    batch.assert_b_kept();

    env.reverse(&q, "asker");
    batch.assert_b_replaced();
}

#[test]
fn a_running_batch_child_whose_decisions_cant_be_read_stays() {
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    let q = env.escalate("p.B", "q1", "person:owner");
    batch.fail_a_again();
    let Some(locked) = env.lock_decisions("p.B") else {
        return;
    };
    let v = batch.tick();
    drop(locked);

    assert!(
        env.exists("p.B") && env.decisions_dir("p.B").is_dir(),
        "the parent removes B without having read what it holds: {v:#}"
    );
    let b = batch.entry(&v, "B");
    assert_eq!(
        b["outcome"], "running",
        "the parent tried to remove B without having read what it holds: {b:#}"
    );
    let unreadable = b["kept"]["decisions_unreadable"][0].as_str().unwrap();
    assert!(unreadable.contains("'p.B'"), "{unreadable}");
    assert_eq!(b["kept"]["questions"], json!([]), "{b:#}");
    assert_message_names(&b["kept"], unreadable, "can be read");
    assert_eq!(batch.entry(&v, "C")["outcome"], "blocked", "{v:#}");

    // Readable again, the question itself keeps B.
    let kept = batch.assert_b_kept();
    assert_eq!(kept["questions"][0]["question"], q.identity().as_str());
}

#[test]
fn a_running_batch_child_holding_nothing_is_replaced_as_before() {
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    let q = env.escalate("p.B", "q1", "person:owner");
    env.withdraw(&q, "p.B", "no longer needed");
    batch.fail_a_again();
    batch.assert_b_replaced();
}

/// A cancelled child no longer holds up its batch (Issue #1380). The question
/// it raised stays open, in the child, once the parent has ended, and can
/// still be answered.
#[test]
fn a_cancelled_batch_childs_open_question_outlives_the_batch() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    let (q, header) = env.raise_for_person("p.B", "q1", "person:owner");
    batch.assert_ends_with_b_cancelled();

    assert_eq!(identities(&env.open("owner")), vec![q.identity()]);
    env.init("desk", &[]);
    env.person_answer(&q, &header, "desk");
    assert_eq!(identities(&env.open("owner")), Vec::<String>::new());
}

/// A person's answer given in a child that is cancelled afterwards stays
/// there too, readable, and the question stays answered.
#[test]
fn a_persons_answer_in_a_cancelled_batch_child_outlives_the_batch() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    env.init("asker", &[]);
    let (q, header) = env.raise_for_person("asker", "q1", "person:owner");
    let answer = env.person_answer(&q, &header, "p.B");
    let before = env.show("p.B", &answer);
    batch.assert_ends_with_b_cancelled();

    assert_eq!(env.show("p.B", &answer), before);
    assert_eq!(identities(&env.open("owner")), Vec::<String>::new());
    assert!(!env.listed_as_raised(&q));
}

/// What a running child is kept for doesn't hold up the batch once the child
/// is cancelled: its upstream failed, the parent leaves it alone all the same,
/// and the batch ends.
#[test]
fn a_kept_batch_child_that_is_cancelled_no_longer_holds_up_the_batch() {
    let _records = fx::Records::new();
    let env = Env::new();
    let run = |args: &[&str]| env.run(args);
    let batch = Batch::with_b_running(&run, env.sessions(), &env.root.join("ws"));
    env.init("asker", &[]);
    let (q, header) = env.raise_for_person("asker", "q1", "person:owner");
    let answer = env.person_answer(&q, &header, "p.B");
    let before = env.show("p.B", &answer);
    batch.fail_a_again();
    batch.assert_b_kept();
    batch.assert_ends_with_b_cancelled();
    assert_eq!(env.show("p.B", &answer), before);
}

#[test]
fn a_running_batch_child_with_an_open_question_stays_under_the_cloud_backend() {
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let host = CloudHost::new(&s3);
    let run = |args: &[&str]| host.run(args);
    let batch = Batch::with_b_running(&run, host.home.join(".koto/sessions"), &host.ws);
    let identity = host.raise_to_owner("p.B");
    batch.fail_a_again();

    let of_b = || -> Vec<String> {
        let mut keys = s3.keys();
        keys.retain(|k| k.contains("/p.B/"));
        keys
    };
    let keys = of_b();
    assert!(!keys.is_empty(), "{:?}", s3.keys());
    let kept = batch.assert_b_kept();
    assert_eq!(
        kept["questions"],
        json!([{"question": identity, "held": "raised"}])
    );
    assert_message_names(&kept, &identity, "answered or withdrawn");
    assert_eq!(of_b(), keys);
    let open = batch.ok(&["decisions", "open", "--person", "owner"]);
    assert_eq!(open["questions"][0]["identity"], identity.as_str());

    let id = identity.split('/').nth(1).unwrap();
    batch.ok(&[
        "decisions",
        "answer",
        "p.B",
        id,
        "--in",
        "p.B",
        "--outcome",
        "withdrawn",
        "--reason",
        "no longer needed",
        "--by",
        "session",
    ]);
    batch.assert_b_replaced();
}

/// A host whose koto uses the cloud backend against the in-process endpoint.
struct CloudHost {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    endpoint: String,
}

impl CloudHost {
    fn new(s3: &fake_s3::FakeS3) -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (home, cache, ws) = (root.join("home"), root.join("cache"), root.join("ws"));
        for dir in [&home, &cache, &ws] {
            std::fs::create_dir_all(dir).unwrap();
        }
        CloudHost {
            _tmp: tmp,
            home,
            cache,
            ws,
            endpoint: s3.endpoint().to_string(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
        let o = koto_command::koto_std()
            .env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{}", koto_dir.display(), SYSTEM_PATH))
            .env("HOME", &self.home)
            .env(
                koto_command::TEST_ACCOUNT_HOME,
                koto_command::test_account_home(),
            )
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args)
            .output()
            .unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    /// Raise a question to `person:owner` in `name`; its identity.
    fn raise_to_owner(&self, name: &str) -> String {
        let record = |kind: &str, outcome: &str, more: &[&str]| -> Value {
            let mut args = vec!["decisions", "record", name, "--kind", kind];
            args.extend_from_slice(&["--outcome", outcome, "--by", "session"]);
            args.extend_from_slice(more);
            let out = self.run(&args);
            assert_eq!(out.code, 0, "{args:?}\n{}\n{}", out.stdout, out.stderr);
            out.json()
        };
        let attempt = record(
            "judgment",
            "settled",
            &[
                "--subject",
                "what=could not decide q1",
                "--subject",
                "result=undecided",
            ],
        );
        let basis = format!("{name}:{}", attempt["id"].as_str().unwrap());
        let (shown, labels) = fx::shown(&fx::lines("accepted"), 1);
        let packet = format!("packet={}", fx::packet(&fx::content(&shown, &labels)));
        let raised = record(
            "escalate",
            "escalated",
            &[
                "--subject",
                "question=q1",
                "--subject",
                "text=which?",
                "--subject",
                "recipient=person:owner",
                "--subject",
                &packet,
                "--basis",
                &basis,
            ],
        );
        format!(
            "{}/{}",
            raised["decision"]["session"]["id"].as_str().unwrap(),
            raised["id"].as_str().unwrap()
        )
    }
}
