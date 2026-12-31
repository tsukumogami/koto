//! Drive `koto next` against the `std::net` decider stub.
//!
//! Include it next to the stub:
//!
//! ```ignore
//! #[path = "support/decider_stub.rs"]
//! mod decider_stub;
//! #[path = "support/decider_session.rs"]
//! mod decider_session;
//! ```
//!
//! A [`Harness`] owns a temp directory with its own `HOME` (so no real
//! `~/.koto/config.toml` is read), a sessions base, a template file, and a
//! running [`DeciderStub`]. Every command it builds strips the
//! `KOTO_DECIDER*` variables first; a test opts in by naming the mode, and
//! the key and endpoint always point at the stub. No test reaches a real
//! provider.
//!
//! [`produce_applied_session_log`] is the fixture later compatibility
//! checks read: a session log holding a `decider_consulted` event and a
//! `source: "decider"` evidence event, written by a real `koto next`.

#![allow(dead_code)]

#[path = "project_trust.rs"]
mod project_trust;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};

use crate::decider_stub::{DeciderStub, Reply};

/// The key every opted-in command sends. Distinctive, so a test can assert
/// it appears nowhere in a log.
pub const KEY: &str = "sk-koto-consult-SECRET-4a7c91";

/// Content seeded under `outline.md`. Distinctive, for the same reason.
pub const OUTLINE: &str = "OUTLINE-7f3a: add a --dry-run flag to the sync command";

/// Default of the `PLAN_DOC` variable.
pub const PLAN_DOC: &str = "docs/plan-7c1e.md";

/// The provider's longest limit, for a test that needs its answer however
/// slow the machine is.
pub const LONGEST_TIMEOUT: &str = "[decider]\ntimeout_ms = 10000\n";

/// Session name every harness uses.
pub const WF: &str = "wf";

/// The standard template. `review` declares the stable question `verdict`
/// with an outline input from the context store and the `PLAN_DOC` variable;
/// `gather` gates on the outline and auto-advances into `review` once it
/// exists. [`standard`] fills in which of the two answers may act.
pub const STANDARD: &str = r#"---
name: consult
version: "1.0"
initial_state: gather
variables:
  PLAN_DOC:
    description: Plan path
    default: docs/plan-7c1e.md
states:
  gather:
    gates:
      outline:
        type: context-exists
        key: outline.md
    transitions:
      - target: review
        when:
          gates.outline.exists: true
  review:
    accepts:
      verdict:
        type: enum
        values: [proceed, exit]
        required: true
        description: Is the outline item clear enough to implement?
        decider:
          stability: stable
          answers:
            proceed: {description: "Names a concrete change with checkable criteria."PMODE}
            exit: {description: "Vague, contradictory, or needs design first."EMODE}
          escape: {value: unclear, description: "Missing, truncated, or unjudgeable."}
          inputs:
            - {context: outline.md, label: outline_item}
            - {var: PLAN_DOC, label: plan_path}
    transitions:
      - target: work
        when:
          verdict: proceed
      - target: rethink
        when:
          verdict: exit
  work:
    accepts:
      done:
        type: boolean
        required: true
        description: Is the work done?
    transitions:
      - target: finished
        when:
          done: true
      - target: review
        when:
          done: false
  rethink:
    accepts:
      again:
        type: boolean
        required: true
        description: Try again?
    transitions:
      - target: review
        when:
          again: true
      - target: finished
        when:
          again: false
  finished:
    terminal: true
---

## gather

Gather the outline item.

## review

Review the outline item for {{PLAN_DOC}} and decide whether it is clear.

## work

Do the work.

## rethink

Rethink the item.

## finished

Finished.
"#;

/// [`STANDARD`], each answer in the mode it's evaluated in when the question
/// is asked: `auto` for one that acts, `never` for one that is only recorded.
pub fn standard(proceed_mode: &str, exit_mode: &str) -> String {
    let declared = |mode: &str| match mode {
        "auto" => "",
        "never" => ", mode: never",
        other => panic!("an answer of a stable question is never in {other}"),
    };
    STANDARD
        .replace("PMODE", declared(proceed_mode))
        .replace("EMODE", declared(exit_mode))
}

/// A Jev answer to the `verdict` question.
pub fn verdict(proceed: f64, exit: f64, unclear: f64) -> Reply {
    answers(json!({
        "verdict": {
            "type": "choice",
            "choice": "proceed",
            "probabilities": {"proceed": proceed, "exit": exit, "unclear": unclear},
            "confidence": proceed
        }
    }))
}

/// A Jev response with `answers` and a fixed model.
pub fn answers(answers: Value) -> Reply {
    Reply::json(&json!({"model": "jev-test-1.2.3", "answers": answers, "usage": {}}))
}

pub struct Harness {
    _tmp: Option<tempfile::TempDir>,
    pub dir: PathBuf,
    pub stub: DeciderStub,
}

impl Harness {
    /// A harness in a fresh temp directory with `template` written to
    /// `template.md`.
    pub fn new(template: &str) -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().to_path_buf();
        let mut h = Self::in_dir(&dir, template);
        h._tmp = Some(tmp);
        h
    }

    /// A harness rooted at an existing directory the caller owns.
    pub fn in_dir(dir: &Path, template: &str) -> Self {
        std::fs::create_dir_all(dir.join("home")).expect("home");
        std::fs::create_dir_all(dir.join("sessions")).expect("sessions");
        std::fs::write(dir.join("template.md"), template).expect("template");
        Harness {
            _tmp: None,
            dir: dir.to_path_buf(),
            stub: DeciderStub::start(),
        }
    }

    pub fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    pub fn session_dir(&self) -> PathBuf {
        self.dir.join("sessions").join(WF)
    }

    pub fn state_path(&self) -> PathBuf {
        self.session_dir().join(format!("koto-{}.state.jsonl", WF))
    }

    pub fn lock_path(&self) -> PathBuf {
        self.session_dir().join("decider.lock")
    }

    /// The lock that only uses on trial take.
    pub fn trial_lock_path(&self) -> PathBuf {
        self.session_dir().join("classifier-trial.lock")
    }

    /// Write `~/.koto/config.toml` for this harness's HOME.
    pub fn user_config(&self, body: &str) {
        let d = self.home().join(".koto");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("config.toml"), body).unwrap();
    }

    /// Write `.koto/config.toml` in the working directory, trusted as its
    /// owner would trust it.
    pub fn project_config(&self, body: &str) {
        let d = self.dir.join(".koto");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("config.toml"), body).unwrap();
        project_trust::trust(&self.home().join(".koto"), &self.dir);
    }

    /// A `koto` command with no decider env set at all. A debug build keeps
    /// the records of a trial, which no session store can do yet; a test
    /// about their absence removes the variable. It also gives the trials a
    /// minute, so that none goes unasked because the machine is slow; a test
    /// about their limit sets another or removes it.
    pub fn koto(&self) -> Command {
        let mut cmd = crate::koto_command::koto_std();
        cmd.env("KOTO_TEST_HELD_RECORDS", "append");
        cmd.env("KOTO_TEST_TRIAL_LIMIT_MS", "60000");
        cmd.env_remove("CLAUDE_CODE_SESSION_ID");
        cmd.current_dir(&self.dir);
        cmd.env("HOME", self.home());
        cmd.env("KOTO_SESSIONS_BASE", self.dir.join("sessions"));
        cmd.env_remove("AWS_ACCESS_KEY_ID");
        cmd.env_remove("AWS_SECRET_ACCESS_KEY");
        cmd.env_remove("KOTO_DECIDER");
        cmd.env_remove("KOTO_CLASSIFIER_STABILITY");
        cmd.env_remove("KOTO_DECIDER_API_KEY");
        cmd.env_remove("KOTO_DECIDER_ENDPOINT");
        // Template commands that call `koto` reach this build.
        let koto_bin = crate::koto_command::koto_bin();
        let bin_dir = koto_bin.parent().unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{}", bin_dir.display(), path));
        cmd
    }

    /// A `koto` command with only the key and the endpoint, pointed at the
    /// stub: no setting says how far the classifier may go.
    pub fn koto_key(&self) -> Command {
        let mut cmd = self.koto();
        cmd.env("KOTO_DECIDER_API_KEY", KEY);
        cmd.env("KOTO_DECIDER_ENDPOINT", self.stub.url());
        cmd
    }

    /// A `koto` command with `KOTO_DECIDER=mode` and the key and endpoint
    /// from the environment, pointed at the stub.
    pub fn koto_mode(&self, mode: &str) -> Command {
        let mut cmd = self.koto();
        cmd.env("KOTO_DECIDER", mode);
        cmd.env("KOTO_DECIDER_API_KEY", KEY);
        cmd.env("KOTO_DECIDER_ENDPOINT", self.stub.url());
        cmd
    }

    /// A `koto` command with the key and endpoint, pointed at the stub, and
    /// `KOTO_CLASSIFIER_STABILITY=setting`.
    pub fn koto_setting(&self, setting: &str) -> Command {
        let mut cmd = self.koto_key();
        cmd.env("KOTO_CLASSIFIER_STABILITY", setting);
        cmd
    }

    pub fn init(&self) {
        self.init_with(&[]);
    }

    pub fn init_with(&self, extra: &[&str]) {
        let mut cmd = self.koto();
        cmd.args(["init", WF, "--template", "template.md"]);
        cmd.args(extra);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "init: {}", describe(&out));
    }

    pub fn context_add(&self, key: &str, content: &str) {
        use std::io::Write as _;
        let mut child = self
            .koto()
            .args(["context", "add", WF, key])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(content.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "context add: {}", describe(&out));
    }

    /// `init` and seed the outline, so the first `koto next` advances into
    /// `review`.
    pub fn ready(&self) {
        self.init();
        self.context_add("outline.md", OUTLINE);
    }

    /// Run `koto next wf` with `cmd`'s environment.
    pub fn next(&self, mut cmd: Command) -> Output {
        cmd.args(["next", WF]).output().unwrap()
    }

    pub fn next_mode(&self, mode: &str) -> Output {
        self.next(self.koto_mode(mode))
    }

    pub fn next_with(&self, mode: &str, data: &str) -> Output {
        let mut cmd = self.koto_mode(mode);
        cmd.args(["next", WF, "--with-data", data]);
        cmd.output().unwrap()
    }

    /// Every event line of the state log, header excluded.
    pub fn events(&self) -> Vec<Value> {
        let body = std::fs::read_to_string(self.state_path()).unwrap();
        body.lines()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    pub fn events_of(&self, ty: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["type"] == ty)
            .collect()
    }

    pub fn consultations(&self) -> Vec<Value> {
        self.events_of("decider_consulted")
            .into_iter()
            .map(|e| e["payload"].clone())
            .collect()
    }

    pub fn raw_log(&self) -> String {
        std::fs::read_to_string(self.state_path()).unwrap()
    }
}

/// stdout parsed as JSON.
pub fn json_out(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({}): {}", e, describe(out)))
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

pub fn describe(out: &Output) -> String {
    format!(
        "status={:?} stdout={} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Produce a session log holding one `decider_consulted` event (outcome
/// `applied`) and one `evidence_submitted` event with `source: "decider"`,
/// by running a real `koto next` in auto mode against a stub that answers
/// `proceed` at 0.95. Everything is written under `dir`; the returned path
/// is the session's state file.
///
/// The on-disk shape is what an older koto (v0.12.2) must read as an
/// `Unknown` event followed by ordinary evidence.
pub fn produce_applied_session_log(dir: &Path) -> PathBuf {
    let h = Harness::in_dir(dir, &standard("auto", "never"));
    h.ready();
    h.stub.push(verdict(0.95, 0.03, 0.02));
    let out = h.next_mode("auto");
    assert!(out.status.success(), "next: {}", describe(&out));
    assert_eq!(h.stub.request_count(), 1);
    let types: Vec<String> = h
        .events()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert!(
        types.iter().any(|t| t == "decider_consulted"),
        "{:?}",
        types
    );
    assert!(
        h.events_of("evidence_submitted")
            .iter()
            .any(|e| e["payload"]["source"] == "decider"),
        "{:?}",
        types
    );
    h.state_path()
}

// ---------------------------------------------------------------------------
// templates whose uses may name a stability level
// ---------------------------------------------------------------------------

/// A template: `states` is the YAML of its states before the terminal
/// `finished`, and every name in `names` gets a directive.
pub fn template(initial: &str, states: &str, names: &[&str]) -> String {
    let mut out = format!(
        "---\nname: stability\nversion: \"1.0\"\ninitial_state: {initial}\nvariables:\n  \
         PLAN_DOC:\n    description: Plan path\n    default: docs/plan-7c1e.md\nstates:\n\
         {states}  finished:\n    terminal: true\n---\n"
    );
    for name in names.iter().chain(&["finished"]) {
        out.push_str(&format!("\n## {name}\n\nDirective of {name}.\n"));
    }
    out
}

/// A `level` line at `indent`, or nothing for a use that names none.
pub fn level(indent: &str, level: Option<&str>) -> String {
    level.map_or(String::new(), |l| format!("{indent}stability: {l}\n"))
}

/// The field `verdict`; `proceed` carries `proceed_mode` when given.
pub fn verdict_field(stability: Option<&str>, proceed_mode: &str) -> String {
    format!(
        r#"      verdict:
        type: enum
        values: [proceed, stop]
        required: true
        description: Is the change ready?
        decider:
{}          answers:
            proceed: {{description: "The change is ready."{proceed_mode}}}
            stop: {{description: "The change isn't ready.", mode: never}}
          escape: {{value: unclear, description: "Can't tell."}}
          inputs:
            - {{var: PLAN_DOC, label: plan_path}}
"#,
        level("          ", stability)
    )
}

/// The field `size`, with `mode` on both answers when given.
pub fn size_field(stability: Option<&str>, mode: &str) -> String {
    format!(
        r#"      size:
        type: enum
        values: [small, large]
        required: true
        description: How big is the change?
        decider:
{}          answers:
            small: {{description: "One file, one idea."{mode}}}
            large: {{description: "Several parts that need a plan."{mode}}}
          escape: {{value: unclear, description: "Can't tell."}}
          inputs:
            - {{var: PLAN_DOC, label: plan_path}}
"#,
        level("          ", stability)
    )
}

pub fn criterion(id: &str, stability: Option<&str>) -> String {
    format!(
        r#"          {id}:
            rule_ref: "https://example.org/rules/{id}"
            question: "Is the text good on {id}?"
            pass: "It is."
            fail: "It isn't."
            escape: "Can't tell."
{}"#,
        level("            ", stability)
    )
}

/// The state `name`, with a check over `slice.txt` that marks each
/// extraction in `extracted.txt`, moving on to `finished`. `gates` holds the
/// YAML of any gate beside the check, and `when` what the transition tests.
pub fn check_state(name: &str, (gates, when): (&str, &str), criteria: &str) -> String {
    format!(
        r#"  {name}:
    gates:
{gates}      comments:
        type: decider-check
        command: "echo x >> extracted.txt; cat slice.txt"
        label: comments
        criteria:
{criteria}    transitions:
      - target: finished
{when}"#
    )
}

/// A template whose one state holds `fields`; `verdict: proceed` moves on.
pub fn one_state(fields: &str) -> String {
    let states = format!(
        r#"  review:
    accepts:
{fields}    transitions:
      - target: work
        when: {{verdict: proceed}}
      - target: rework
        when: {{verdict: stop}}
{OTHER_STATES}"#
    );
    template("review", &states, &["review", "work", "rework"])
}

/// Two states that wait for the agent, for a question to route to.
pub const OTHER_STATES: &str = r#"  work:
    accepts:
      done: {type: boolean, required: true, description: Done?}
    transitions:
      - target: finished
        when: {done: true}
  rework:
    accepts:
      again: {type: boolean, required: true, description: Again?}
    transitions:
      - target: review
        when: {again: true}
"#;

/// The stand-in's answer to a two-value question: `first` at `p`.
pub fn choice(field: &str, first: (&str, f64), second: &str) -> Value {
    json!({field: {"type": "choice", "choice": first.0,
        "probabilities": {first.0: first.1, second: 0.99 - first.1, "unclear": 0.01}}})
}

/// A confident `verdict` on one criterion.
pub fn graded(verdict: &str) -> Value {
    let mut p = json!({"pass": 0.02, "fail": 0.02, "unclear": 0.02});
    p[verdict] = json!(0.96);
    json!({"type": "choice", "choice": verdict, "probabilities": p})
}

pub fn write_slice(h: &Harness) {
    std::fs::write(h.dir.join("slice.txt"), "// add a and b\n").unwrap();
}

/// Whether the check's command ran.
pub fn extracted(h: &Harness) -> bool {
    h.dir.join("extracted.txt").exists()
}

pub fn state(out: &Value) -> &str {
    out["state"].as_str().unwrap_or_default()
}

/// The names of the questions each request asked.
pub fn asked(h: &Harness) -> Vec<Vec<String>> {
    h.stub
        .requests()
        .iter()
        .map(|r| {
            r.json()["questions"]
                .as_object()
                .unwrap_or_else(|| panic!("no questions: {}", r.body_str()))
                .keys()
                .cloned()
                .collect()
        })
        .collect()
}
