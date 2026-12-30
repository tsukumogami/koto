//! Integration tests for the program route: `koto decisions answer <raiser>
//! <id> --by person:<handle> --program <name> --option <label>`, a person's
//! choice of one of a need's options, entered for them by a program with no
//! agent signal, recorded in the raiser (or its newest successor) as an
//! `answered` answer by a person decider with surface `program`; and the
//! raiser's own settle by option, `--outcome settled --option <label>`,
//! which shares the route's option check and its one-settlement guard.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory, and no agent
//! variable set unless the test sets one. The fresh-home case also runs
//! under the cloud backend against the in-process S3 endpoint.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/held_marker.rs"]
mod held_marker;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use assert_fs::TempDir;
use serde_json::{json, Value};

const CLEARED_ENV: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "KOTO_ANCHOR",
    "KOTO_DISPATCHER_ANCHOR",
    "KOTO_AGENT_ID",
    "KOTO_RUN_MODE",
    "KOTO_AUTHORITY",
    "KOTO_SESSION_BACKEND",
    "KOTO_TEST_DECISIONS_FAULT",
];

/// The `NIWA_` variables a niwa-dispatched worker carries.
const NIWA_ENV: [(&str, &str); 3] = [
    ("NIWA_DISPATCH_ID", "dispatch-7"),
    ("NIWA_WORKSPACE", "workspace-a"),
    ("NIWA_INSTANCE", "instance-3"),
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
const PROGRAM: &str = "owner-app";
const OWNER: &str = "person:owner";

/// An id-shaped harness session identifier: an agent signal.
const HARNESS_ID: &str = "6c4b5d2f-3e0a-4b88-94e5-f60718293a64";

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

    /// The refusal object, from stdout or stderr.
    fn refusal(&self) -> Value {
        for text in [&self.stdout, &self.stderr] {
            if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
                return v;
            }
        }
        panic!("no refusal JSON: {}", self.all());
    }
}

/// A raised need: its session, id and the session's id.
#[derive(Clone, Debug)]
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

/// The options a need of `kind` offers: two meanings that kind takes.
fn options_for(kind: &str) -> Value {
    let (a, b) = match kind {
        "action" => ("done", "declined"),
        "check" => ("confirmed", "overturned"),
        _ => ("confirmed", "declined"),
    };
    json!([
        {"label": "yes", "meaning": a, "reason": "r"},
        {"label": "no", "meaning": b, "reason": "r"},
    ])
}

/// Every file under `dir`, by path relative to it, with its bytes.
fn snapshot_dir(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd {
            let p = e.unwrap().path();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                out.insert(
                    p.strip_prefix(dir).unwrap().to_path_buf(),
                    std::fs::read(&p).unwrap_or_default(),
                );
            }
        }
    }
    out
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
        env
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn command(&self, envs: &[(&str, &str)], args: &[&str]) -> Command {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        for (k, _) in NIWA_ENV {
            cmd.env_remove(k);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.home());
        cmd.env("KOTO_HOME", self.home());
        cmd.env("KOTO_SESSIONS_BASE", self.sessions());
        cmd.envs(envs.iter().copied());
        cmd.args(args);
        cmd
    }

    fn run_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let output = self.command(envs, args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    fn ok_env(&self, envs: &[(&str, &str)], args: &[&str]) -> Out {
        let out = self.run_env(envs, args);
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    fn ok(&self, args: &[&str]) -> Out {
        self.ok_env(&[], args)
    }

    fn init(&self, name: &str) {
        self.init_env(name, &[], &[]);
    }

    fn init_env(&self, name: &str, envs: &[(&str, &str)], extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok_env(envs, &args);
    }

    /// Record an undecided attempt in `name`; its id.
    fn attempt(&self, name: &str) -> String {
        self.attempt_env(name, &[])
    }

    fn attempt_env(&self, name: &str, envs: &[(&str, &str)]) -> String {
        let out = self.ok_env(
            envs,
            &[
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
            ],
        );
        out.json()["id"].as_str().unwrap().to_string()
    }

    /// Raise in `name`, citing `attempt`, a need of `kind` with options to
    /// `recipient`, labelled `label`, with `need` when given; the raw run.
    #[allow(clippy::too_many_arguments)]
    fn raise_run(
        &self,
        envs: &[(&str, &str)],
        name: &str,
        question: &str,
        kind: &str,
        need: Option<&str>,
        recipient: &str,
        label: &str,
        attempt: &str,
    ) -> Out {
        let body = json!({
            "need_kind": kind, "context": "c", "problem": "p",
            "options": options_for(kind),
        });
        let file = self.root.join(format!(
            "need-{name}-{}.json",
            question.replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ));
        std::fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
        let q = format!("question={question}");
        let l = format!("label={label}");
        let r = format!("recipient={recipient}");
        let basis = format!("{name}:{attempt}");
        let n = need.map(|n| format!("need={n}"));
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
            "--subject",
            &l,
            "--need-file",
            file.to_str().unwrap(),
            "--by",
            "session",
            "--basis",
            &basis,
        ];
        if let Some(n) = &n {
            args.extend_from_slice(&["--subject", n]);
        }
        let out = self.run_env(envs, &args);
        std::fs::remove_file(&file).unwrap();
        out
    }

    /// Raise an `ask` need to `person:owner` in `name`, labelled `label`.
    fn raise(&self, name: &str, question: &str, label: &str, attempt: &str) -> Rec {
        self.raise_kind(name, question, "ask", None, OWNER, label, attempt)
    }

    #[allow(clippy::too_many_arguments)]
    fn raise_kind(
        &self,
        name: &str,
        question: &str,
        kind: &str,
        need: Option<&str>,
        recipient: &str,
        label: &str,
        attempt: &str,
    ) -> Rec {
        let out = self.raise_run(&[], name, question, kind, need, recipient, label, attempt);
        assert_eq!(out.code, 0, "{}", out.all());
        Self::rec(name, &out.json())
    }

    /// A plain question (no options) `name` raises to session `to`.
    fn raise_plain(&self, name: &str, question: &str, to: &str) -> Rec {
        let q = format!("question={question}");
        let r = format!("recipient=session:{to}");
        let out = self.ok(&[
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
            "text=a plain question",
            "--subject",
            &r,
            "--by",
            "session",
        ]);
        Self::rec(name, &out.json())
    }

    /// A plain ask (no options) `name` raises to `person:owner`, citing
    /// `attempt`, with its content written.
    fn raise_plain_person(&self, name: &str, attempt: &str) -> Rec {
        use sha2::{Digest, Sha256};
        let content = serde_json::to_vec(&json!({
            "context": "The cache sits in front of the build store.",
            "problem": "Two stores fit and neither is clearly better.",
            "question": "Which store backs the cache?",
            "options": [
                {"label": "SQLite", "reason": "One file, no server."},
                {"label": "Postgres", "reason": "Already run for the API."}
            ]
        }))
        .unwrap();
        let packet = format!("packet=sha256:{}", hex::encode(Sha256::digest(&content)));
        let basis = format!("{name}:{attempt}");
        let out = self.ok(&[
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Which store backs the cache?",
            "--subject",
            "text=which store?",
            "--subject",
            "recipient=person:owner",
            "--subject",
            &packet,
            "--by",
            "session",
            "--basis",
            &basis,
        ]);
        let q = Self::rec(name, &out.json());
        let file = self.root.join("content.json");
        std::fs::write(&file, &content).unwrap();
        self.ok(&[
            "decisions",
            "content",
            "write",
            name,
            &q.id,
            "--file",
            file.to_str().unwrap(),
        ]);
        q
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

    fn program_args<'a>(q: &'a Rec, by: &'a str, name: &'a str, option: &'a str) -> Vec<&'a str> {
        vec![
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--by",
            by,
            "--program",
            name,
            "--option",
            option,
        ]
    }

    /// The program route, by `person:owner` through [`PROGRAM`].
    fn program(&self, q: &Rec, option: &str) -> Out {
        self.run(&Self::program_args(q, OWNER, PROGRAM, option))
    }

    fn program_env(&self, envs: &[(&str, &str)], q: &Rec, name: &str, option: &str) -> Out {
        self.run_env(envs, &Self::program_args(q, OWNER, name, option))
    }

    /// The raiser's settle of `q` in free text, as a need without options
    /// takes it, citing `basis` as `<raiser>:<id>`.
    fn settle_args(q: &Rec, basis: &str) -> Vec<String> {
        [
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
            "--basis",
            &format!("{}:{basis}", q.session),
            "--by",
            "session",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn settle(&self, q: &Rec, basis: &str) -> Out {
        self.run_strings(&Self::settle_args(q, basis))
    }

    /// The raiser's settle of `q` by `option`, citing `basis` as
    /// `<raiser>:<id>`.
    fn settle_option_args(q: &Rec, basis: &str, option: &str) -> Vec<String> {
        [
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "settled",
            "--option",
            option,
            "--basis",
            &format!("{}:{basis}", q.session),
            "--by",
            "session",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn settle_option(&self, q: &Rec, basis: &str, option: &str) -> Out {
        self.run_strings(&Self::settle_option_args(q, basis, option))
    }

    /// The raiser's withdrawal of `q`.
    fn withdraw_args(q: &Rec) -> Vec<String> {
        [
            "decisions",
            "answer",
            &q.session,
            &q.id,
            "--in",
            &q.session,
            "--outcome",
            "withdrawn",
            "--reason",
            "not needed",
            "--by",
            "session",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn run_strings(&self, args: &[String]) -> Out {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args)
    }

    /// The program route's answer to `q`, by `person:owner` through
    /// [`PROGRAM`], picking `option`.
    fn program_strings(q: &Rec, option: &str) -> Vec<String> {
        Self::program_args(q, OWNER, PROGRAM, option)
            .into_iter()
            .map(str::to_string)
            .collect()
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

    fn history(&self, q: &Rec) -> Value {
        self.ok(&["decisions", "history", &q.identity()]).json()
    }

    /// Every file in the store and the koto root.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        snapshot_dir(&self.root)
    }

    /// The stored entries in `holder`'s aimed area for `q`'s raiser that
    /// answer `q`.
    fn entries_for(&self, holder: &str, q: &Rec) -> Vec<Value> {
        let dir = self
            .sessions()
            .join(holder)
            .join("ctx/koto/aimed")
            .join(&q.session_id);
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        rd.filter_map(|e| {
            let p = e.unwrap().path();
            let v: Value = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
            (v["target"]["decision"] == q.id.as_str()).then_some(v)
        })
        .collect()
    }

    fn stored(&self, holder: &str, q: &Rec, id: &str) -> Value {
        let p = self
            .sessions()
            .join(holder)
            .join("ctx/koto/aimed")
            .join(&q.session_id)
            .join(id);
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    fn wake_lines(&self, name: &str) -> usize {
        std::fs::read_to_string(self.home().join("wakes").join(name))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    /// Open a fresh anchor; its name.
    fn anchor(&self, harness: &str) -> String {
        let out = self.ok(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            harness,
            "--source",
            "startup",
        ]);
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap()
            .to_string()
    }
}

fn need<'a>(needs: &'a [Value], q: &Rec) -> &'a Value {
    needs
        .iter()
        .find(|e| e["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{} not listed in {needs:?}", q.identity()))
}

/// Exit 2 on `field`, with the store unchanged.
fn assert_refused(
    env: &Env,
    before: &BTreeMap<PathBuf, Vec<u8>>,
    out: &Out,
    field: &str,
    case: &str,
) {
    assert_eq!(out.code, 2, "{case}: {}", out.all());
    assert_eq!(out.refusal()["field"], field, "{case}: {}", out.all());
    assert_eq!(&env.snapshot(), before, "{case}: the store changed");
}

// ===== Settling =====

#[test]
fn a_program_answers_an_ask_raised_by_a_session_with_a_workflow() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let start = koto_session_reader::engine::types::now_iso8601();

    let out = env.program(&q, "no");
    assert_eq!(out.code, 0, "{}", out.all());
    // The success shape Issues 5 and 6 build on.
    let v = out.json();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "decision",
            "id",
            "meaning",
            "option",
            "program",
            "question",
            "reading",
            "session",
            "settled_by",
            "status",
            "v"
        ],
        "{v}"
    );
    assert_eq!(v["session"], RAISER);
    assert_eq!(v["question"], q.identity().as_str());
    assert_eq!(v["option"], "no");
    assert_eq!(v["meaning"], "declined");
    assert_eq!(v["settled_by"], "person-program");
    assert_eq!(v["reading"], "program");
    assert_eq!(v["program"], PROGRAM);
    assert_eq!(v["status"], "in-effect");
    let aid = v["id"].as_str().unwrap().to_string();

    // koto decisions show: the settlement, counted.
    let shown = env.show(RAISER, &aid);
    assert_eq!(shown["counted"], true, "{shown}");
    assert_eq!(shown["governs"], true, "{shown}");
    assert_eq!(shown["settled_by"], "person-program", "{shown}");
    assert_eq!(shown["program"], PROGRAM, "{shown}");
    assert_eq!(shown["option"], "no", "{shown}");
    assert_eq!(shown["meaning"], "declined", "{shown}");
    let d = &shown["decision"];
    assert_eq!(d["decider"]["handle"]["value"], "owner", "{shown}");
    assert_eq!(d["decider"]["surface"], "program", "{shown}");
    assert_eq!(d["decider"]["program"], PROGRAM, "{shown}");
    assert!(d["time"].as_str().unwrap() >= start.as_str(), "{shown}");
    // The need: closed by it.
    let h = env.history(&q);
    assert_eq!(h["open"], false, "{h}");
    assert_eq!(h["answer"]["id"], aid.as_str(), "{h}");
    assert_eq!(h["answer"]["settled_by"], "person-program", "{h}");
}

/// Other programs read both outputs of this form, so each is pinned whole.
#[test]
fn the_whole_output_and_the_whole_refusal_of_a_program_answer() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let note = env.sessions().join(RAISER).join("koto-verified-here");
    std::fs::create_dir(&note).unwrap();
    let before = snapshot_dir(&env.sessions());
    let out = env.program(&q, "no");
    assert_eq!(out.code, 3, "{}", out.all());
    let reason = std::io::Error::from_raw_os_error(libc::EISDIR);
    let expected = json!({
        "code": "decision_write_failed",
        "command": "decisions answer",
        "error": format!(
            "this host couldn't note the program's answer, so nothing was written: {reason}"
        ),
    });
    assert_eq!(out.json(), expected);
    let after = snapshot_dir(&env.sessions());
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|p| before.get(*p) != after.get(*p))
        .collect();
    assert!(changed.is_empty(), "{changed:?}");

    std::fs::remove_dir(&note).unwrap();
    let out = env.program(&q, "no");
    assert_eq!((out.code, out.stderr.as_str()), (0, ""), "{}", out.stdout);
    let out = out.json();
    let id = out["id"].as_str().unwrap();
    let mut decision = env.show(RAISER, id)["decision"].clone();
    // A read adds how the answer reads here; the output has it beside.
    if let Some(d) = decision.as_object_mut() {
        d.remove("reading");
    }
    let expected = json!({
        "decision": decision,
        "id": id,
        "meaning": "declined",
        "option": "no",
        "program": PROGRAM,
        "question": q.identity(),
        "reading": "program",
        "session": RAISER,
        "settled_by": "person-program",
        "status": "in-effect",
        "v": 1,
    });
    assert_eq!(out, expected);
}

/// koto reads the note before it adds to it, so one it may only write is
/// refused as one it can't write is.
#[test]
fn a_program_answer_is_refused_when_koto_may_write_the_note_but_not_read_it() {
    use std::os::unix::fs::PermissionsExt;
    // Root reads it all the same.
    // SAFETY: a plain syscall with no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let note = env.sessions().join(RAISER).join("koto-verified-here");
    std::fs::write(&note, "").unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&note, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let before = snapshot_dir(&env.sessions());
    mode(0o200);
    let out = env.program(&q, "no");
    mode(0o600);
    assert_eq!(out.code, 3, "{}", out.all());
    let reason = std::io::Error::from_raw_os_error(libc::EACCES);
    let expected = json!({
        "code": "decision_write_failed",
        "command": "decisions answer",
        "error": format!(
            "this host couldn't note the program's answer, so nothing was written: {reason}"
        ),
    });
    assert_eq!(out.json(), expected);
    assert_eq!(snapshot_dir(&env.sessions()), before);

    let out = env.program(&q, "no");
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.json()["reading"], "program");
}

#[test]
fn a_program_answers_an_action_need_of_a_session_with_no_workflow() {
    let env = Env::new();
    // A child awaiting dispatch: it has a header but no workflow.
    env.ok(&[
        "session",
        "start",
        "bare",
        "--parent",
        RAISER,
        "--needs-agent",
        "--role",
        "worker",
        "--template",
        "work-on",
        "--inputs",
        "{}",
    ]);
    let attempt = env.attempt("bare");
    let q = env.raise_kind(
        "bare",
        "Rotate the key?",
        "action",
        None,
        OWNER,
        "rotate",
        &attempt,
    );

    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let needs = env.raised("bare");
    let e = need(&needs, &q);
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["option"], "yes", "{e}");
    assert_eq!(e["meaning"], "done", "{e}");
    assert_eq!(e["settled_by"], "person-program", "{e}");
    assert_eq!(e["program"], PROGRAM, "{e}");
}

/// A stored program answer with everything that names its raiser, its need
/// or a time taken out.
fn normalized(mut v: Value) -> Value {
    let o = v.as_object_mut().unwrap();
    for k in ["id", "session", "time", "target", "written_by"] {
        o.remove(k);
    }
    let s = o.get_mut("subject").unwrap().as_object_mut().unwrap();
    s.remove("id");
    s.remove("session");
    v
}

#[test]
fn a_dispatched_and_a_hand_started_raiser_get_the_same_record() {
    let env = Env::new();
    let lead = env.anchor(HARNESS_ID);
    let mut worker: Vec<(&str, &str)> = NIWA_ENV.to_vec();
    worker.push(("KOTO_DISPATCHER_ANCHOR", lead.as_str()));
    worker.push(("KOTO_RUN_MODE", "unattended"));
    env.init_env("worker", &worker, &[]);
    let attempt = env.attempt_env("worker", &worker);
    let out = env.raise_run(
        &worker, "worker", "Ship it?", "ask", None, OWNER, "ship", &attempt,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let dispatched = Env::rec("worker", &out.json());

    let attempt = env.attempt(RAISER);
    let by_hand = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let again = env.raise(RAISER, "Ship it again?", "ship", &attempt);

    let a = env.program(&dispatched, "yes");
    assert_eq!(a.code, 0, "{}", a.all());
    let b = env.program(&by_hand, "yes");
    assert_eq!(b.code, 0, "{}", b.all());
    // Every NIWA_ variable set on the program's own process.
    let c = env.program_env(&NIWA_ENV, &again, PROGRAM, "yes");
    assert_eq!(c.code, 0, "{}", c.all());

    let stored = |holder: &str, q: &Rec, out: &Out| {
        env.stored(holder, q, out.json()["id"].as_str().unwrap())
    };
    let sa = stored("worker", &dispatched, &a);
    let sb = stored(RAISER, &by_hand, &b);
    let sc = stored(RAISER, &again, &c);
    assert_eq!(sa["decider"], sb["decider"]);
    assert_eq!(sa["authority"], sb["authority"]);
    assert_eq!(sa["authority"]["dispatcher"], "none");
    assert_eq!(sa["authority"]["run_mode"]["value"], "unknown");
    assert_eq!(normalized(sa), normalized(sb.clone()));
    assert_eq!(normalized(sb), normalized(sc));

    // What the reads report is the same too.
    let strip = |mut v: Value| {
        let o = v.as_object_mut().unwrap();
        for k in ["closed_at", "id", "identity", "session", "question"] {
            o.remove(k);
        }
        v
    };
    let ra = need(&env.raised("worker"), &dispatched).clone();
    let rb = need(&env.raised(RAISER), &by_hand).clone();
    assert_eq!(strip(ra), strip(rb));
}

// ===== Refusals =====

#[test]
fn missing_label_unknown_raiser_unknown_id_exit_2_store_unchanged() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let before = env.snapshot();

    // No --option: a usage error.
    let out = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &q.id,
        "--by",
        OWNER,
        "--program",
        PROGRAM,
    ]);
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.snapshot(), before);

    let ghost = Rec {
        session: "ghost".to_string(),
        ..q.clone()
    };
    let out = env.program(&ghost, "yes");
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.snapshot(), before);

    let missing = Rec {
        id: "000000000099".to_string(),
        ..q.clone()
    };
    let out = env.program(&missing, "yes");
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(out.refusal()["code"], "decision_not_found", "{}", out.all());
    assert_eq!(env.snapshot(), before);
}

#[test]
fn each_bad_need_or_label_is_refused_on_its_field() {
    let env = Env::new();
    env.init(ANSWERER);
    let attempt = env.attempt(RAISER);
    let open = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let no_options = env.raise_plain_person(RAISER, &attempt);
    let on_session = env.raise_plain(RAISER, "Which one?", ANSWERER);
    let closed = env.raise(RAISER, "Ship it again?", "ship", &attempt);
    assert_eq!(env.program(&closed, "yes").code, 0);
    let withdrawn = env.raise(RAISER, "Ship it later?", "ship", &attempt);
    env.ok(&[
        "decisions",
        "answer",
        RAISER,
        &withdrawn.id,
        "--in",
        RAISER,
        "--outcome",
        "withdrawn",
        "--reason",
        "not needed",
        "--by",
        "session",
    ]);
    let other_person = env.raise_kind(
        RAISER,
        "Ship it for someone else?",
        "ask",
        None,
        "person:someone",
        "other",
        &attempt,
    );
    let before = env.snapshot();

    let cases: [(&str, &Rec, &str, &str, &str); 9] = [
        ("an unoffered label", &open, OWNER, "maybe", "option"),
        ("the label in another case", &open, OWNER, "Yes", "option"),
        (
            "the label with a trailing space",
            &open,
            OWNER,
            "yes ",
            "option",
        ),
        (
            "a label neither the need nor its content offers",
            &no_options,
            OWNER,
            "yes",
            "option",
        ),
        ("a closed need", &closed, OWNER, "yes", "id"),
        ("a withdrawn need", &withdrawn, OWNER, "yes", "id"),
        (
            "a need waiting on a session",
            &on_session,
            OWNER,
            "yes",
            "by",
        ),
        (
            "a need waiting on another person",
            &other_person,
            OWNER,
            "yes",
            "by",
        ),
        (
            "a handle differing only in case",
            &open,
            "person:Owner",
            "yes",
            "by",
        ),
    ];
    for (case, q, by, option, field) in cases {
        let out = env.run(&Env::program_args(q, by, PROGRAM, option));
        assert_refused(&env, &before, &out, field, case);
    }
    assert_eq!(need(&env.raised(RAISER), &open)["state"], "open");
}

#[test]
fn flag_conflicts_and_meaning_are_usage_errors() {
    let env = Env::new();
    env.init(ANSWERER);
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let before = env.snapshot();
    let base = Env::program_args(&q, OWNER, PROGRAM, "yes");
    let with = |extra: &[&str]| {
        let mut args = base.clone();
        args.extend_from_slice(extra);
        env.run(&args)
    };
    for extra in [
        &["--meaning", "declined"][..],
        &["--prompt", "h-1/toolu_1/1"],
        &["--typed", "h-1/turn-1"],
        &["--in", ANSWERER],
        &["--text", "yes"],
        &["--outcome", "answered"],
        &["--basis", "raiser:000000000001"],
        &["--evidence", "event:raiser:1"],
        &["--reason", "why"],
        &["--tool-call", "toolu_1"],
    ] {
        let out = with(extra);
        assert_eq!(out.code, 2, "{extra:?}: {}", out.all());
        assert_eq!(env.snapshot(), before, "{extra:?}");
    }
    // --option alone (neither --typed nor --program) is a usage error.
    let out = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &q.id,
        "--in",
        ANSWERER,
        "--by",
        OWNER,
        "--option",
        "yes",
    ]);
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(out.stderr.contains("--program"), "{}", out.all());
    assert_eq!(env.snapshot(), before);
    // --option with --program is taken.
    assert_eq!(env.program(&q, "yes").code, 0);
}

#[test]
fn every_kind_and_need_value_is_answered() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    for kind in ["ask", "action", "check", "review"] {
        for need_value in ["decision", "credential", "reserved-step"] {
            let question = format!("{kind} {need_value}?");
            let out = env.raise_run(
                &[],
                RAISER,
                &question,
                kind,
                Some(need_value),
                OWNER,
                &format!("{kind}-{need_value}"),
                &attempt,
            );
            assert_eq!(out.code, 0, "{kind} {need_value}: {}", out.all());
            let q = Env::rec(RAISER, &out.json());
            let out = env.program(&q, "yes");
            assert_eq!(out.code, 0, "{kind} {need_value}: {}", out.all());
            let e = need(&env.raised(RAISER), &q).clone();
            assert_eq!(e["state"], "settled", "{kind} {need_value}: {e}");
            assert_eq!(e["settled_by"], "person-program", "{e}");
            assert_eq!(e["meaning"], options_for(kind)[0]["meaning"], "{e}");
        }
    }
}

#[test]
fn bad_program_names_are_refused_on_program() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let lead = env.anchor(HARNESS_ID);
    let before = env.snapshot();
    let long = "a".repeat(129);
    for bad in [
        long.as_str(),
        "",
        "a\nb",
        "a\u{7F}b",
        "a\u{202E}b",
        "a\u{2066}b",
        "a\u{200B}b",
        "a\u{200E}b",
        "a\u{2060}b",
        "a\u{FEFF}b",
        "a\u{2028}b",
        "a\u{E0041}b",
        "   ",
    ] {
        let out = env.program_env(&[], &q, bad, "yes");
        assert_refused(&env, &before, &out, "program", &format!("{bad:?}"));
        // The agent check runs first.
        let out = env.program_env(&[("CLAUDE_CODE_SESSION_ID", HARNESS_ID)], &q, bad, "yes");
        assert_refused(&env, &before, &out, "harness", &format!("{bad:?} harness"));
        let out = env.program_env(&[("KOTO_ANCHOR", lead.as_str())], &q, bad, "yes");
        assert_refused(&env, &before, &out, "anchor", &format!("{bad:?} anchor"));
    }
    // 128 bytes, multibyte, read back byte for byte.
    let name = format!("{}{}", "\u{e9}".repeat(60), "owner-ap");
    assert_eq!(name.len(), 128);
    let out = env.program_env(&[], &q, &name, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let aid = out.json()["id"].as_str().unwrap().to_string();
    assert_eq!(env.show(RAISER, &aid)["program"], name.as_str());
    assert_eq!(
        env.stored(RAISER, &q, &aid)["decider"]["program"],
        name.as_str()
    );
}

#[test]
fn an_agent_caller_is_refused_on_harness_or_anchor() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let lead = env.anchor(HARNESS_ID);
    let before = env.snapshot();
    for (envs, field) in [
        (vec![("CLAUDE_CODE_SESSION_ID", HARNESS_ID)], "harness"),
        (
            vec![
                ("CLAUDE_CODE_SESSION_ID", HARNESS_ID),
                ("KOTO_ANCHOR", lead.as_str()),
            ],
            "harness",
        ),
        (vec![("KOTO_ANCHOR", lead.as_str())], "anchor"),
    ] {
        let out = env.program_env(&envs, &q, PROGRAM, "yes");
        assert_refused(&env, &before, &out, field, field);
        let message = out.refusal()["error"].as_str().unwrap().to_string();
        assert!(message.contains("--prompt or --typed"), "{message}");
        assert!(message.contains("--outcome settled"), "{message}");
        for banned in ["CLAUDE_", "KOTO_", "$"] {
            assert!(!message.contains(banned), "{message}");
        }
        assert_eq!(need(&env.raised(RAISER), &q)["state"], "open");
    }
    // No agent signal: an empty or ill-shaped harness identifier, and an
    // anchor this store doesn't hold.
    for (i, envs) in [
        vec![("CLAUDE_CODE_SESSION_ID", "")],
        vec![("CLAUDE_CODE_SESSION_ID", "abc def")],
        vec![("KOTO_ANCHOR", "no-such-anchor")],
    ]
    .into_iter()
    .enumerate()
    {
        let q = env.raise(RAISER, &format!("Ship it, case {i}?"), "ship", &attempt);
        let out = env.program_env(&envs, &q, PROGRAM, "yes");
        assert_eq!(out.code, 0, "{envs:?}: {}", out.all());
        assert_eq!(need(&env.raised(RAISER), &q)["state"], "settled");
    }
}

// ===== After the settle =====

#[test]
fn after_the_program_answer_the_need_no_longer_holds_or_counts() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    // Nineteen more: the raiser is at the limit of twenty.
    for i in 0..19 {
        env.raise(
            RAISER,
            &format!("Ship number {i}?"),
            &format!("l{i}"),
            &attempt,
        );
    }
    let out = env.raise_run(
        &[],
        RAISER,
        "One too many?",
        "ask",
        None,
        OWNER,
        "x",
        &attempt,
    );
    assert_eq!(out.code, 2, "{}", out.all());

    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let aid = out.json()["id"].as_str().unwrap().to_string();

    // The owner gate doesn't list it. The gate still fails on the
    // nineteen others, which stay open.
    let gate = env.run(&[
        "decisions",
        "open",
        "--person",
        "owner",
        "--at",
        RAISER,
        "--gate",
    ]);
    assert_eq!(gate.code, 1, "{}", gate.all());
    let listed = gate.json()["open"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 19, "{}", gate.stdout);
    assert!(!gate.stdout.contains(&q.identity()), "{}", gate.stdout);
    // At the limit no longer: one more is raised.
    let extra = env.raise(RAISER, "One more?", "ship", &attempt);
    // A settle citing it as basis is taken.
    let out = env.settle_option(&extra, &aid, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(need(&env.raised(RAISER), &extra)["state"], "settled");
}

#[test]
fn the_raisers_terminal_tick_is_not_held_by_the_answered_need() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    assert_eq!(env.program(&q, "yes").code, 0);
    let end = env
        .ok(&["next", RAISER, "--with-data", r#"{"go":"go"}"#])
        .json();
    let retention = &end["retention"];
    assert_ne!(retention["reason"], "open_question", "{end}");
    assert!(retention.get("open_questions").is_none(), "{end}");
    // Kept, but for the person's answer it holds.
    assert_eq!(retention["reason"], "person_answer", "{end}");
}

#[test]
fn the_raiser_and_its_successor_are_rung_and_the_successor_holds_the_answer() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    env.init_env("succ", &[], &["--continues", RAISER, "--supersede"]);
    let (r0, s0) = (env.wake_lines(RAISER), env.wake_lines("succ"));

    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let v = out.json();
    assert_eq!(v["session"], "succ", "{v}");
    let aid = v["id"].as_str().unwrap().to_string();
    assert_eq!(env.wake_lines(RAISER), r0 + 1);
    assert_eq!(env.wake_lines("succ"), s0 + 1);
    // Written into the successor, noted there, nothing in the raiser.
    assert_eq!(env.stored("succ", &q, &aid)["decider"]["program"], PROGRAM);
    assert!(env.entries_for(RAISER, &q).is_empty());
    assert!(env.sessions().join("succ/koto-verified-here").is_file());
    assert_eq!(env.history(&q)["open"], false);
}

#[test]
fn a_raiser_with_no_wake_reads_it_and_cleanup_keeps_it() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship the default?", "ship", &attempt);
    let _ = std::fs::remove_dir_all(env.home().join("wakes"));
    assert_eq!(env.program(&q, "yes").code, 0);
    let e = need(&env.raised(RAISER), &q).clone();
    assert_eq!(e["state"], "settled", "{e}");

    let out = env.run(&["cancel", RAISER, "--cleanup"]);
    assert_eq!(out.code, 2, "{}", out.all());
    let v = out.refusal();
    let holds = v["error"]["questions"].as_array().unwrap();
    assert!(
        holds
            .iter()
            .any(|h| h["held"] == "person_answer" && h["question"] == q.identity().as_str()),
        "{v}"
    );
    assert!(env.sessions().join(RAISER).is_dir());
}

// ===== One settlement per need =====

/// Start `args` as a child of `env`, not waiting for it.
fn spawn(env: &Env, args: &[String]) -> std::process::Child {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    env.command(&[], &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// [`spawn`] with `envs` set.
fn spawn_env(env: &Env, envs: &[(&str, &str)], args: &[String]) -> std::process::Child {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    env.command(envs, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Run `a` and `b` against need `q` with the interleave the re-check under
/// the marker guards forced (`support/held_marker.rs`): the test holds
/// `q`'s marker, starts both, and releases it only once both have reached
/// it, so both are past every check made before the marker and read the
/// need open. The loser can then be refused only by the re-check made under
/// the marker and its holder's lock: with that re-check gone, both write and
/// [`one_winner`] fails.
fn race_at_marker(env: &Env, q: &Rec, a: &[String], b: &[String], round: usize) -> (Out, Out) {
    let arrived = held_marker::arrival_dir(&env.root, &q.identity());
    let held = held_marker::hold(&env.home(), &q.identity());
    let seam = [(held_marker::ARRIVED_ENV, arrived.to_str().unwrap())];
    let (mut ca, mut cb) = (spawn_env(env, &seam, a), spawn_env(env, &seam, b));
    let reached = held_marker::await_both(&arrived, &mut ca, &mut cb);
    drop(held);
    let (a, b) = (finish(ca), finish(cb));
    assert_eq!(
        reached,
        2,
        "round {round}: both writers reach the marker before it is released\n{}\n{}",
        a.all(),
        b.all()
    );
    (a, b)
}

fn finish(child: std::process::Child) -> Out {
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// Of `a` and `b`, one succeeded and the other was refused as closed on
/// field `id`; and `q` holds exactly one settlement.
fn one_winner(env: &Env, q: &Rec, a: Out, b: Out, round: usize) {
    let (won, lost) = match (a.code, b.code) {
        (0, _) => (a, b),
        (_, 0) => (b, a),
        _ => panic!("round {round}: neither won\n{}\n{}", a.all(), b.all()),
    };
    assert_eq!(won.code, 0, "round {round}");
    assert_eq!(lost.code, 2, "round {round}: {}", lost.all());
    let r = lost.refusal();
    assert_eq!(r["field"], "id", "round {round}: {r}");
    assert!(
        r["error"].as_str().unwrap().contains("already closed"),
        "round {round}: {r}"
    );
    let settlements = env.entries_for(&q.session, q);
    assert_eq!(settlements.len(), 1, "round {round}: {settlements:?}");
}

#[test]
fn two_program_answers_race_20_times() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    for round in 0..20 {
        let q = env.raise(RAISER, &format!("Race {round}?"), "race", &attempt);
        let args: Vec<String> = Env::program_args(&q, OWNER, PROGRAM, "yes")
            .into_iter()
            .map(str::to_string)
            .collect();
        let (a, b) = (spawn(&env, &args), spawn(&env, &args));
        one_winner(&env, &q, finish(a), finish(b), round);
    }
}

#[test]
fn a_program_answer_races_the_raisers_settle_20_times() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    // A counted person answer under the same label: the raiser's settle
    // basis.
    let first = env.raise(RAISER, "Race basis?", "race", &attempt);
    let out = env.program(&first, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let basis = out.json()["id"].as_str().unwrap().to_string();
    for round in 0..20 {
        let q = env.raise(RAISER, &format!("Race {round}?"), "race", &attempt);
        let program = Env::program_strings(&q, "yes");
        let settle = Env::settle_option_args(&q, &basis, "no");
        let (a, b) = race_at_marker(&env, &q, &program, &settle, round);
        one_winner(&env, &q, a, b, round);
    }
}

#[test]
fn a_repeat_program_answer_and_a_later_raiser_settle_are_refused_closed() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let first = env.raise(RAISER, "Basis?", "ship", &attempt);
    let out = env.program(&first, "yes");
    let basis = out.json()["id"].as_str().unwrap().to_string();
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    assert_eq!(env.program(&q, "no").code, 0);
    let before = env.snapshot();

    let out = env.program(&q, "no");
    assert_refused(&env, &before, &out, "id", "a repeat");
    let out = env.settle_option(&q, &basis, "no");
    assert_refused(&env, &before, &out, "id", "the raiser's settle");
}

#[test]
fn a_later_prompt_or_typed_answer_after_a_program_answer_is_refused_closed() {
    let env = Env::new();
    env.init(ANSWERER);
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    assert_eq!(env.program(&q, "yes").code, 0);
    let before = env.snapshot();

    // The closed refusal comes before any evidence is read, so a pointer of
    // the right shape is enough to reach it.
    let out = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &q.id,
        "--in",
        ANSWERER,
        "--by",
        OWNER,
        "--prompt",
        "6c4b5d2f-3e0a-4b88-94e5-f60718293a64/toolu_01/1",
    ]);
    assert_refused(&env, &before, &out, "id", "a prompt answer");
    assert!(out.refusal()["error"]
        .as_str()
        .unwrap()
        .contains("already closed"));

    let digest = format!("sha256:{}", "a".repeat(64));
    let out = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &q.id,
        "--in",
        ANSWERER,
        "--by",
        OWNER,
        "--typed",
        "6c4b5d2f-3e0a-4b88-94e5-f60718293a64/turn-1",
        "--digest",
        &digest,
        "--option",
        "no",
    ]);
    assert_refused(&env, &before, &out, "id", "a typed answer");
    assert!(out.refusal()["error"]
        .as_str()
        .unwrap()
        .contains("already closed"));
}

// ===== The sites that assumed an answer never sits in its asker =====

#[test]
fn the_handler_writes_only_a_program_answer_into_the_raiser() {
    let env = Env::new();
    let plain = env.raise_plain(RAISER, "Which one?", RAISER);
    let before = env.snapshot();
    // The refusal at the top of the handler still stands for every other
    // answer recorded --in the raiser.
    let out = env.run(&[
        "decisions",
        "answer",
        RAISER,
        &plain.id,
        "--in",
        RAISER,
        "--text",
        "x",
        "--by",
        "session",
    ]);
    assert_refused(
        &env,
        &before,
        &out,
        "in",
        "a session's answer in the raiser",
    );

    // The program route writes into the raiser itself.
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let settled = env.entries_for(RAISER, &q);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["session"]["id"], q.session_id.as_str());
}

#[test]
fn holds_of_keeps_the_raiser_for_its_own_program_answer() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let aid = env.program(&q, "yes").json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let out = env.run(&["cancel", RAISER, "--cleanup"]);
    assert_eq!(out.code, 2, "{}", out.all());
    let v = out.refusal();
    let holds = v["error"]["questions"].as_array().unwrap();
    assert_eq!(
        holds,
        &vec![json!({
            "question": q.identity(),
            "held": "person_answer",
            "answer": format!("{}/{aid}", q.session_id),
        })],
        "{v}"
    );
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("to its own question"), "{message}");
    assert!(!message.contains("its raiser"), "{message}");
}

#[test]
fn a_successors_program_answer_stands_for_its_gone_raisers_need() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    env.init_env("succ", &[], &["--continues", RAISER, "--supersede"]);
    let aid = env.program(&q, "yes").json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The raiser removed: the answer the successor holds still stands for
    // the gone need, so the precedent read finds it.
    let out = env.run(&["session", "cleanup", RAISER, "--force"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(!env.sessions().join(RAISER).exists());
    let p = env
        .ok(&[
            "decisions",
            "precedent",
            "--person",
            "owner",
            "--chain",
            "succ",
        ])
        .json();
    let found = p["answers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == aid.as_str());
    assert!(found, "{p}");
}

// ===== A fresh home, and the previous release =====

/// The previous release's decider shape: no `program` field and no
/// `deny_unknown_fields`, as that reader parses a body.
#[allow(dead_code)]
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum OldDecider {
    Session {
        session: koto_session_reader::decisions::decider::Sourced,
    },
    Person {
        handle: koto_session_reader::decisions::decider::Sourced,
        surface: String,
        #[serde(default)]
        link: Option<String>,
        entering: koto_session_reader::decisions::decider::Entering,
    },
    Check {
        name: koto_session_reader::decisions::decider::Sourced,
    },
}

/// A host whose note lists every answer: the most generous reading.
struct NotesEverything;

impl koto_session_reader::decisions::questions::QuestionHost for NotesEverything {
    fn run_predecessors(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn verified_in(&self, _: &str, _: &koto_session_reader::decisions::body::DecisionBody) -> bool {
        true
    }
}

struct Maps(koto_session_reader::decisions::index::Maps);

impl koto_session_reader::decisions::index::QuestionIndex for Maps {
    fn maps(&self) -> &koto_session_reader::decisions::index::Maps {
        &self.0
    }
    fn need_session(&self, _: &str) -> bool {
        true
    }
    fn need_target(&self, _: &str) -> bool {
        true
    }
    fn need_all(&self) {}
}

/// How the previous release reads a stored program answer: the body
/// parses (only the decider gained a field, which it ignores), so the
/// session lists with no unreadable entry, and its counting rule (a
/// verified person answer needs a prompt) never counts it, so the need
/// reads open there.
fn previous_release_reads_open(stored: &[u8]) {
    use koto_session_reader::decisions::{body::DecisionBody, entry::Entry};
    let v: Value = serde_json::from_slice(stored).unwrap();
    let old: OldDecider = serde_json::from_value(v["decider"].clone()).unwrap();
    assert!(matches!(old, OldDecider::Person { ref surface, .. } if surface == "program"));
    let body = DecisionBody::parse(stored).unwrap();
    let mut sessions = BTreeMap::new();
    sessions.insert(
        body.session.name.clone(),
        vec![Entry::Decision(Box::new(body.clone()))],
    );
    let index = Maps(koto_session_reader::decisions::index::Maps::new(
        sessions,
        BTreeMap::new(),
    ));
    assert!(!koto_session_reader::decisions::questions::verified_person(
        &index,
        &NotesEverything,
        &body
    ));
}

#[test]
fn a_fresh_home_answers_and_reads_under_the_local_backend() {
    let env = Env::new();
    assert!(!env.home().join("config.toml").exists());
    let attempt = env.attempt(RAISER);
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    let aid = out.json()["id"].as_str().unwrap().to_string();
    let e = need(&env.raised(RAISER), &q).clone();
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["settled_by"], "person-program", "{e}");

    let path = env
        .sessions()
        .join(RAISER)
        .join("ctx/koto/aimed")
        .join(&q.session_id)
        .join(&aid);
    previous_release_reads_open(&std::fs::read(path).unwrap());
}

#[test]
fn a_fresh_home_answers_and_reads_under_the_cloud_test_double() {
    const BUCKET: &str = "koto-program";
    let s3 = fake_s3::FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let mk = |p: PathBuf| {
        std::fs::create_dir_all(&p).unwrap();
        std::fs::canonicalize(p).unwrap()
    };
    let home = mk(root.path().join("home"));
    let cache = mk(root.path().join("cache"));
    let ws = mk(root.path().join("ws"));
    std::fs::write(ws.join("work.md"), TEMPLATE).unwrap();
    let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
    let endpoint = s3.endpoint();
    let run = |args: &[&str]| -> Out {
        let o = koto_command::koto_std()
            .env_clear()
            .current_dir(&ws)
            .env(
                "PATH",
                format!("{}:/usr/local/bin:/usr/bin:/bin", koto_dir.display()),
            )
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &endpoint)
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
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out.json()
    };
    ok(&["init", RAISER, "--template", "work.md"]);
    let attempt = ok(&[
        "decisions",
        "record",
        RAISER,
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
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let need_file = ws.join("need.json");
    std::fs::write(
        &need_file,
        serde_json::to_vec(&json!({
            "need_kind": "ask", "context": "c", "problem": "p",
            "options": options_for("ask"),
        }))
        .unwrap(),
    )
    .unwrap();
    let basis = format!("{RAISER}:{attempt}");
    let raised = ok(&[
        "decisions",
        "record",
        RAISER,
        "--kind",
        "escalate",
        "--outcome",
        "escalated",
        "--subject",
        "question=Ship it?",
        "--subject",
        "text=what about it?",
        "--subject",
        "recipient=person:owner",
        "--subject",
        "label=ship",
        "--need-file",
        need_file.to_str().unwrap(),
        "--by",
        "session",
        "--basis",
        &basis,
    ]);
    let q = Env::rec(RAISER, &raised);
    let out = run(&Env::program_args(&q, OWNER, PROGRAM, "yes"));
    assert_eq!(out.code, 0, "{}", out.all());
    let aid = out.json()["id"].as_str().unwrap().to_string();
    let needs = ok(&["decisions", "raised", RAISER, "--format", "v1"]);
    let e = needs["needs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{needs}"))
        .clone();
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["settled_by"], "person-program", "{e}");
    // The answer went up to the bucket.
    let key_tail = format!("{RAISER}/ctx/koto/aimed/{}/{aid}", q.session_id);
    let stored = s3
        .keys_under("")
        .into_iter()
        .find(|k| k.ends_with(&key_tail))
        .and_then(|k| s3.object(&k))
        .unwrap_or_else(|| panic!("no bucket object ending {key_tail}"));
    previous_release_reads_open(&stored);
}

// ===== The raiser's settle, otherwise unchanged =====

#[test]
fn the_raisers_settle_on_a_need_without_options_is_otherwise_unchanged() {
    let env = Env::new();
    env.init(ANSWERER);
    let attempt = env.attempt(RAISER);
    let q = env.raise_plain(RAISER, "Which one?", ANSWERER);
    let out = env.settle(&q, &attempt);
    assert_eq!(out.code, 0, "{}", out.all());
    let v = out.json();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["decision", "id", "question", "session", "status", "v"],
        "{v}"
    );
    assert_eq!(v["session"], RAISER);
    assert_eq!(v["status"], "in-effect");
    assert_eq!(v["question"], q.identity().as_str());
    let d = &v["decision"];
    assert_eq!(d["kind"], "answer");
    assert_eq!(d["outcome"], "settled");
    assert_eq!(d["decider"]["kind"], "session");
    assert_eq!(d["subject"]["text"], "settled");
    assert_eq!(d["basis"], json!([{"session": RAISER, "id": attempt}]));
    assert!(
        out.stderr.trim().is_empty() || !out.stderr.contains("error"),
        "{}",
        out.stderr
    );
}

// ===== The raiser's settle by option =====

/// A counted program answer to another need labelled `label`, by
/// `person:owner`: a settle basis for the raiser's needs under that label.
fn program_basis(env: &Env, attempt: &str, label: &str) -> String {
    let first = env.raise(RAISER, &format!("Basis for {label}?"), label, attempt);
    let out = env.program(&first, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    out.json()["id"].as_str().unwrap().to_string()
}

#[test]
fn the_raiser_settles_by_option_citing_a_program_answer_and_reads_session() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    // A counted program answer to another need with the same label is the
    // basis.
    let basis = program_basis(&env, &attempt, "ship");
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);

    let out = env.settle_option(&q, &basis, "no");
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.stdout.trim().lines().count(), 1, "{}", out.stdout);
    let v = out.json();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["decision", "id", "meaning", "option", "question", "session", "status", "v"],
        "{v}"
    );
    assert_eq!(v["session"], RAISER);
    assert_eq!(v["status"], "in-effect");
    assert_eq!(v["question"], q.identity().as_str());
    assert_eq!(v["option"], "no");
    assert_eq!(v["meaning"], "declined");
    let aid = v["id"].as_str().unwrap().to_string();

    let shown = env.show(RAISER, &aid);
    assert_eq!(shown["settled_by"], "session", "{shown}");
    assert_eq!(shown["option"], "no", "{shown}");
    assert_eq!(shown["meaning"], "declined", "{shown}");
    let d = &shown["decision"];
    assert_eq!(d["outcome"], "settled", "{shown}");
    assert_eq!(d["decider"]["kind"], "session", "{shown}");
    assert_eq!(d["subject"]["text"], "no", "{shown}");
    assert_eq!(
        d["basis"],
        json!([{"session": RAISER, "id": basis}]),
        "{shown}"
    );

    let e = need(&env.raised(RAISER), &q).clone();
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["option"], "no", "{e}");
    assert_eq!(e["meaning"], "declined", "{e}");
    assert_eq!(e["settled_by"], "session", "{e}");
    assert_eq!(env.history(&q)["open"], false);
}

#[test]
fn each_bad_settle_by_option_is_refused_on_its_field() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let basis = program_basis(&env, &attempt, "ship");
    let open = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let credential = env.raise_kind(
        RAISER,
        "The deploy key?",
        "ask",
        Some("credential"),
        OWNER,
        "ship",
        &attempt,
    );
    let reserved = env.raise_kind(
        RAISER,
        "The release step?",
        "ask",
        Some("reserved-step"),
        OWNER,
        "ship",
        &attempt,
    );
    let no_options = env.raise_plain_person(RAISER, &attempt);
    let closed = env.raise(RAISER, "Ship it again?", "ship", &attempt);
    assert_eq!(env.program(&closed, "yes").code, 0);
    // A counted answer of another person, under the same label.
    let theirs = env.raise_kind(
        RAISER,
        "Ship it for someone?",
        "ask",
        None,
        "person:someone",
        "ship",
        &attempt,
    );
    let out = env.run(&Env::program_args(
        &theirs,
        "person:someone",
        PROGRAM,
        "yes",
    ));
    assert_eq!(out.code, 0, "{}", out.all());
    let someones = out.json()["id"].as_str().unwrap().to_string();
    let before = env.snapshot();

    let cases: [(&str, Out, &str); 10] = [
        (
            "an unoffered label",
            env.settle_option(&open, &basis, "maybe"),
            "option",
        ),
        (
            "the label in another case",
            env.settle_option(&open, &basis, "Yes"),
            "option",
        ),
        (
            "the label with a trailing space",
            env.settle_option(&open, &basis, "yes "),
            "option",
        ),
        (
            "free text on a need with options",
            env.settle(&open, &basis),
            "option",
        ),
        (
            "--option on a need with no options",
            env.settle_option(&no_options, &attempt, "yes"),
            "option",
        ),
        (
            "a need waiting on a credential",
            env.settle_option(&credential, &basis, "yes"),
            "outcome",
        ),
        (
            "a need waiting on a reserved step",
            env.settle_option(&reserved, &basis, "yes"),
            "outcome",
        ),
        (
            "a basis answered by another person",
            env.settle_option(&open, &someones, "yes"),
            "basis",
        ),
        (
            "a basis the existing rule rejects",
            env.settle_option(&open, &attempt, "yes"),
            "basis",
        ),
        (
            "a closed need",
            env.settle_option(&closed, &basis, "no"),
            "id",
        ),
    ];
    for (case, out, field) in cases {
        assert_refused(&env, &before, &out, field, case);
    }
    assert_eq!(need(&env.raised(RAISER), &open)["state"], "open");
}

#[test]
fn option_goes_only_with_typed_program_or_a_settle() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let basis = program_basis(&env, &attempt, "ship");
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    let before = env.snapshot();

    // With a withdrawal: a usage error naming the routes.
    let mut withdraw = Env::withdraw_args(&q);
    withdraw.extend(["--option".to_string(), "yes".to_string()]);
    let out = env.run_strings(&withdraw);
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(out.stderr.contains("--outcome settled"), "{}", out.all());
    assert_eq!(env.snapshot(), before);

    // With --text on a settle: a conflict.
    let mut both = Env::settle_option_args(&q, &basis, "yes");
    both.extend(["--text".to_string(), "yes".to_string()]);
    let out = env.run_strings(&both);
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.snapshot(), before);
}

#[test]
fn two_raiser_settles_by_option_race_20_times() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let basis = program_basis(&env, &attempt, "race");
    for round in 0..20 {
        let q = env.raise(RAISER, &format!("Race {round}?"), "race", &attempt);
        let yes = Env::settle_option_args(&q, &basis, "yes");
        let no = Env::settle_option_args(&q, &basis, "no");
        let (a, b) = race_at_marker(&env, &q, &yes, &no, round);
        one_winner(&env, &q, a, b, round);
    }
}

#[test]
fn a_withdrawal_races_a_program_answer_20_times() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    for round in 0..20 {
        let q = env.raise(RAISER, &format!("Race {round}?"), "race", &attempt);
        let program = Env::program_strings(&q, "yes");
        let withdraw = Env::withdraw_args(&q);
        let (a, b) = race_at_marker(&env, &q, &program, &withdraw, round);
        one_winner(&env, &q, a, b, round);
    }
}

// ===== Options only in the stored content =====

/// The content of a question that offers `labels`.
fn content_of(labels: &[&str]) -> Vec<u8> {
    let options: Vec<Value> = labels
        .iter()
        .map(|l| json!({"label": l, "reason": "r"}))
        .collect();
    serde_json::to_vec(&json!({
        "context": "The cache sits in front of the build store.",
        "problem": "Two stores fit and neither is clearly better.",
        "question": "Which store backs the cache?",
        "options": options,
    }))
    .unwrap()
}

fn digest_of(content: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(content)))
}

impl Env {
    /// Raise in `name` to `person:owner` a question whose record has no
    /// options, carrying `content`'s digest; nothing is stored as its
    /// content yet.
    fn raise_with_digest(&self, name: &str, attempt: &str, content: &[u8]) -> Rec {
        let packet = format!("packet={}", digest_of(content));
        let basis = format!("{name}:{attempt}");
        let args = [
            "decisions",
            "record",
            name,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=Which store backs the cache?",
            "--subject",
            "text=which store?",
            "--subject",
            "recipient=person:owner",
            "--by",
            "session",
            "--basis",
            &basis,
            "--subject",
            &packet,
        ];
        Self::rec(name, &self.ok(&args).json())
    }

    /// Where `q`'s content sits in its raiser.
    fn content_path(&self, q: &Rec) -> PathBuf {
        self.sessions()
            .join(&q.session)
            .join("ctx/koto/packets")
            .join(&q.id)
    }

    /// Raise a question with `content`, stored through `decisions content
    /// write`.
    fn raise_content(&self, name: &str, attempt: &str, content: &[u8]) -> Rec {
        let q = self.raise_with_digest(name, attempt, content);
        let file = self.root.join("question-content.json");
        std::fs::write(&file, content).unwrap();
        self.ok(&[
            "decisions",
            "content",
            "write",
            name,
            &q.id,
            "--file",
            file.to_str().unwrap(),
        ]);
        std::fs::remove_file(&file).unwrap();
        q
    }

    /// Rewrite `q`'s stored record with `change` applied to its subject.
    fn edit_record(&self, q: &Rec, change: impl FnOnce(&mut Value)) {
        let p = self
            .sessions()
            .join(&q.session)
            .join("ctx/koto/decisions")
            .join(&q.id);
        let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        change(&mut v["subject"]);
        std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    }
}

/// Refused on field `option` with the store unchanged; the message.
fn refused_option(env: &Env, q: &Rec, label: &str, case: &str) -> String {
    let before = env.snapshot();
    let out = env.program(q, label);
    assert_refused(env, &before, &out, "option", case);
    out.refusal()["error"].as_str().unwrap().to_string()
}

#[test]
fn a_program_answers_by_a_label_only_the_stored_content_offers() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise_content(RAISER, &attempt, &content_of(&["SQLite", "Postgres"]));

    let out = env.program(&q, "SQLite");
    assert_eq!(out.code, 0, "{}", out.all());
    let v = out.json();
    assert_eq!(v["option"], "SQLite", "{v}");
    assert!(v.get("meaning").is_none(), "{v}");
    assert_eq!(v["settled_by"], "person-program", "{v}");
    assert_eq!(v["reading"], "program", "{v}");
    assert_eq!(v["program"], PROGRAM, "{v}");
    let aid = v["id"].as_str().unwrap().to_string();

    // The stored answer: the label as its text and option, no meaning, by
    // the person through the program, with no evidence of a prompt.
    let stored = env.stored(RAISER, &q, &aid);
    assert_eq!(stored["subject"]["option"], "SQLite", "{stored}");
    assert_eq!(stored["subject"]["text"], "SQLite", "{stored}");
    assert!(stored["subject"].get("meaning").is_none(), "{stored}");
    assert_eq!(stored["decider"]["kind"], "person", "{stored}");
    assert_eq!(stored["decider"]["handle"]["value"], "owner", "{stored}");
    assert_eq!(stored["decider"]["surface"], "program", "{stored}");
    assert_eq!(stored["decider"]["program"], PROGRAM, "{stored}");
    assert!(stored.get("prompt").is_none(), "{stored}");
    assert!(stored.get("attestation").is_none(), "{stored}");

    // Every read says a program's answer, never a verified one, and closes
    // the question.
    let shown = env.show(RAISER, &aid);
    assert_eq!(shown["counted"], true, "{shown}");
    assert_eq!(shown["settled_by"], "person-program", "{shown}");
    assert_eq!(shown["reading"], "program", "{shown}");
    assert_eq!(shown["option"], "SQLite", "{shown}");
    assert!(shown.get("meaning").is_none(), "{shown}");
    let h = env.history(&q);
    assert_eq!(h["open"], false, "{h}");
    assert_eq!(h["answer"]["id"], aid.as_str(), "{h}");
    let raised = env.raised(RAISER);
    let e = need(&raised, &q);
    assert_eq!(e["state"], "settled", "{e}");
    assert_eq!(e["settled_by"], "person-program", "{e}");
    let next = env.ok(&["next", RAISER]).json();
    let reported = next["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["identity"] == q.identity().as_str())
        .unwrap_or_else(|| panic!("{next}"))
        .clone();
    assert_eq!(reported["answer"]["text"], "SQLite", "{reported}");
    assert_eq!(
        reported["answer"]["settled_by"], "person-program",
        "{reported}"
    );

    // A release without this route reads the answer as it reads any
    // program's: it parses and never counts as verified.
    previous_release_reads_open(&serde_json::to_vec(&stored).unwrap());

    // Closed: a second program answer is refused.
    let before = env.snapshot();
    let again = env.program(&q, "Postgres");
    assert_refused(&env, &before, &again, "id", "a second answer");
}

#[test]
fn a_label_the_content_does_not_offer_is_refused_naming_the_labels() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise_content(
        RAISER,
        &attempt,
        &content_of(&["SQLite", "Postgres", "zero\u{200b}width"]),
    );
    for label in ["MySQL", "sqlite", "SQLite ", "zerowidth", ""] {
        let message = refused_option(&env, &q, label, label);
        assert!(
            message.contains("it offers 'SQLite', 'Postgres', 'zero\\u{200b}width'"),
            "{label:?}: {message}"
        );
    }
    assert_eq!(need(&env.raised(RAISER), &q)["state"], "open");
}

#[test]
fn content_that_gives_no_options_is_refused_saying_why() {
    const MISSING: &str = "no content is stored for it on this host";
    const UNREADABLE: &str = "its stored content can't be read";
    const MISMATCH: &str = "its stored content doesn't match the digest";
    const NO_OPTIONS: &str = "its stored content offers no options";

    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let good = content_of(&["SQLite", "Postgres"]);
    // koto refuses to raise a person's question without a digest today; a
    // record that has none is made by hand.
    let bare = env.raise_with_digest(RAISER, &attempt, &good);
    env.edit_record(&bare, |s| {
        s.as_object_mut().unwrap().remove("packet").unwrap();
    });
    let mut cases: Vec<(&str, Rec, &str)> = vec![
        ("raised without content", bare, MISSING),
        (
            "content never written",
            env.raise_with_digest(RAISER, &attempt, &good),
            MISSING,
        ),
    ];

    let folder = env.raise_with_digest(RAISER, &attempt, &good);
    std::fs::create_dir_all(env.content_path(&folder)).unwrap();
    cases.push(("a folder in the content's place", folder, UNREADABLE));

    // The label asked for is offered by the bytes that don't match.
    let swapped = env.raise_content(RAISER, &attempt, &content_of(&["Postgres", "MySQL"]));
    std::fs::write(env.content_path(&swapped), &good).unwrap();
    cases.push(("other content than it was raised with", swapped, MISMATCH));

    // Content whose bytes match the digest and don't read as options.
    for (case, content, why) in [
        ("not JSON", b"SQLite".to_vec(), UNREADABLE),
        (
            "an option with no label",
            serde_json::to_vec(&json!({
                "question": "q", "options": [{"label": "SQLite"}, {"reason": "r"}],
            }))
            .unwrap(),
            UNREADABLE,
        ),
        (
            "options that aren't a list",
            serde_json::to_vec(&json!({"question": "q", "options": "SQLite"})).unwrap(),
            UNREADABLE,
        ),
        (
            "no question",
            serde_json::to_vec(&json!({"options": [{"label": "SQLite"}]})).unwrap(),
            UNREADABLE,
        ),
        (
            "no options",
            serde_json::to_vec(&json!({"question": "q"})).unwrap(),
            NO_OPTIONS,
        ),
        ("an empty list of options", content_of(&[]), NO_OPTIONS),
    ] {
        let q = env.raise_with_digest(RAISER, &attempt, &content);
        let path = env.content_path(&q);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &content).unwrap();
        cases.push((case, q, why));
    }

    for (case, q, why) in cases {
        let message = refused_option(&env, &q, "SQLite", case);
        assert!(message.contains(why), "{case}: {message}");
        for other in [MISSING, UNREADABLE, MISMATCH, NO_OPTIONS] {
            assert_eq!(message.contains(other), other == why, "{case}: {message}");
        }
        assert_eq!(need(&env.raised(RAISER), &q)["state"], "open", "{case}");
    }
}

#[test]
fn a_blank_or_oversized_label_the_content_offers_is_refused() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let long = "x".repeat(4 * 1024 + 1);
    let q = env.raise_content(RAISER, &attempt, &content_of(&["SQLite", " ", &long]));
    for label in [" ", long.as_str()] {
        let message = refused_option(&env, &q, label, "a blank or oversized label");
        assert!(message.contains("blank or larger than"), "{message}");
    }
    assert_eq!(env.program(&q, "SQLite").code, 0);
}

#[test]
fn options_in_the_record_are_the_only_ones_a_program_answers_by() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let other = content_of(&["SQLite", "yes"]);

    // The record's options win over content that matches its digest and
    // offers another label.
    let q = env.raise(RAISER, "Ship it?", "ship", &attempt);
    env.edit_record(&q, |s| s["packet"] = json!(digest_of(&other)));
    std::fs::write(env.content_path(&q), &other).unwrap();
    let message = refused_option(&env, &q, "SQLite", "a label only the content offers");
    assert!(message.contains("it offers 'yes', 'no'"), "{message}");
    let out = env.program(&q, "yes");
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.json()["meaning"], "confirmed", "{}", out.all());

    // Options in the record that this koto can't read don't fall back to
    // the content.
    let q = env.raise_content(RAISER, &attempt, &other);
    env.edit_record(&q, |s| s["options"] = json!([{"label": "SQLite"}]));
    let message = refused_option(&env, &q, "SQLite", "unreadable options in the record");
    assert!(
        message.contains("options this version of koto can't read"),
        "{message}"
    );
}

#[test]
fn the_other_checks_hold_for_a_question_with_options_only_in_its_content() {
    let env = Env::new();
    env.init(ANSWERER);
    let attempt = env.attempt(RAISER);
    let content = content_of(&["SQLite", "Postgres"]);
    let q = env.raise_content(RAISER, &attempt, &content);
    let withdrawn = env.raise_content(RAISER, &attempt, &content);
    env.run_strings(&Env::withdraw_args(&withdrawn));
    let lead = env.anchor(HARNESS_ID);
    let before = env.snapshot();

    // An agent session is refused before anything is read: a question that
    // doesn't exist gets the same refusal.
    let nowhere = Rec {
        session: "no-such-session".to_string(),
        ..q.clone()
    };
    for (envs, field) in [
        ([("CLAUDE_CODE_SESSION_ID", HARNESS_ID)], "harness"),
        ([("KOTO_ANCHOR", lead.as_str())], "anchor"),
    ] {
        for target in [&q, &nowhere] {
            let out = env.program_env(&envs, target, PROGRAM, "SQLite");
            assert_refused(&env, &before, &out, field, field);
        }
    }
    let out = env.program(&withdrawn, "SQLite");
    assert_refused(&env, &before, &out, "id", "a withdrawn question");
    let out = env.run(&Env::program_args(&q, "person:someone", PROGRAM, "SQLite"));
    assert_refused(&env, &before, &out, "by", "another person");
    assert_eq!(need(&env.raised(RAISER), &q)["state"], "open");
}

#[test]
fn a_successor_holds_the_answer_to_a_question_whose_content_its_raiser_holds() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    let q = env.raise_content(RAISER, &attempt, &content_of(&["SQLite", "Postgres"]));
    env.init_env("succ", &[], &["--continues", RAISER, "--supersede"]);

    let out = env.program(&q, "Postgres");
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.json()["session"], "succ", "{}", out.all());
    assert_eq!(env.history(&q)["open"], false);
}

#[test]
fn two_program_answers_by_content_options_race() {
    let env = Env::new();
    let attempt = env.attempt(RAISER);
    for round in 0..5 {
        let q = env.raise_content(RAISER, &attempt, &content_of(&["SQLite", "Postgres"]));
        let (a, b) = race_at_marker(
            &env,
            &q,
            &Env::program_strings(&q, "SQLite"),
            &Env::program_strings(&q, "Postgres"),
            round,
        );
        one_winner(&env, &q, a, b, round);
    }
}
