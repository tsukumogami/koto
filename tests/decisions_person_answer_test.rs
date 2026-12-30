//! Integration tests for a person's `answer`, checked against the
//! harness's record of the question-prompt call (PRD R62 to R68).
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory, installs a fixture
//! from `tests/fixtures/prompt/` as the record of a harness session under
//! the stand-in account home's `.claude/projects/` (a temporary directory
//! the debug build reads through `KOTO_TEST_ACCOUNT_HOME`; koto never reads
//! `$HOME` for it; see `support/prompt_fixture.rs`), and runs the answer with
//! `CLAUDE_CODE_SESSION_ID` naming that harness session. No live prompt is
//! involved. Each refusal asserts the exit code, that the answering
//! session holds no new entry, the check named, and that the fixture's
//! marker string appears nowhere in koto's output.

#![cfg(unix)]

#[path = "support/held_marker.rs"]
mod held_marker;
#[path = "support/host_session.rs"]
mod host_session;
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

/// A raised question with stored content.
#[derive(Clone)]
struct Q {
    id: String,
    header: String,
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

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn command(&self, harness: Option<&str>, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        if let Some(h) = harness {
            cmd.env("CLAUDE_CODE_SESSION_ID", h);
        }
        cmd.current_dir(self.root.join("ws"));
        cmd.env("HOME", self.home());
        cmd.env("KOTO_HOME", self.home());
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        cmd.args(args);
        cmd
    }

    fn run_h(&self, harness: Option<&str>, args: &[&str]) -> Out {
        let output = self.command(harness, args).output().unwrap();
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

    /// Raise a question to `person:owner` in the raiser with `content`
    /// stored for it.
    fn raise(&self, content: &[u8]) -> Q {
        self.raise_to(content, "person:owner")
    }

    /// Raise a question to `recipient` in the raiser with `content` stored
    /// for it.
    fn raise_to(&self, content: &[u8], recipient: &str) -> Q {
        let to_person = recipient.starts_with("person:");
        let recipient = format!("recipient={recipient}");
        let packet = format!("packet={}", fx::packet(content));
        let mut args = vec![
            "decisions",
            "record",
            RAISER,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which-way",
            "--subject",
            "text=which way?",
            "--subject",
            &recipient,
            "--subject",
            &packet,
            "--by",
            "session",
        ];
        // An ask reaching a person cites the raiser's own undecided attempt
        // (DESIGN-typed-needs.md, Decision 6).
        let basis;
        if to_person {
            basis = format!("{RAISER}:{}", self.attempt(RAISER, &[]));
            args.extend_from_slice(&["--basis", &basis]);
        }
        let out = self.ok(&args).json();
        let id = out["id"].as_str().unwrap().to_string();
        let file = self.root.join(format!("content-{id}"));
        std::fs::write(&file, content).unwrap();
        let written = self
            .ok(&[
                "decisions",
                "content",
                "write",
                RAISER,
                &id,
                "--file",
                file.to_str().unwrap(),
            ])
            .json();
        Q {
            id,
            header: written["prompt_header"].as_str().unwrap().to_string(),
        }
    }

    /// Record an undecided attempt in `name` citing `basis`; its id.
    fn attempt(&self, name: &str, basis: &[&str]) -> String {
        let mut args = vec![
            "decisions",
            "record",
            name,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide which-way",
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ];
        for b in basis {
            args.extend_from_slice(&["--basis", b]);
        }
        self.ok(&args).json()["id"].as_str().unwrap().to_string()
    }

    /// Raise a question whose content is what `lines` shows at `position`.
    fn raise_shown(&self, lines: &[Value], position: usize) -> Q {
        self.raise_shown_to(lines, position, "person:owner")
    }

    /// [`raise_shown`](Self::raise_shown) to `recipient`.
    fn raise_shown_to(&self, lines: &[Value], position: usize, recipient: &str) -> Q {
        let (question, labels) = fx::shown(lines, position);
        self.raise_to(&fx::content(&question, &labels), recipient)
    }

    fn answer(
        &self,
        q: &Q,
        harness: Option<&str>,
        by: &str,
        pointer: Option<&str>,
        text: Option<&str>,
    ) -> Out {
        let mut args = vec!["decisions", "answer", RAISER, &q.id, "--in", ANSWERER];
        args.extend_from_slice(&["--by", by]);
        if let Some(p) = pointer {
            args.extend_from_slice(&["--prompt", p]);
        }
        if let Some(t) = text {
            args.extend_from_slice(&["--text", t]);
        }
        self.run_h(harness, &args)
    }

    /// The answering session's decision files.
    fn entries(&self) -> usize {
        self.entries_of(ANSWERER)
    }

    /// Session `name`'s decision files.
    fn entries_of(&self, name: &str) -> usize {
        fn count(p: &Path) -> usize {
            match std::fs::read_dir(p) {
                Ok(rd) => rd
                    .flatten()
                    .map(|e| {
                        let p = e.path();
                        if p.is_dir() {
                            count(&p)
                        } else {
                            1
                        }
                    })
                    .sum(),
                Err(_) => 0,
            }
        }
        let ctx = self.root.join("sessions").join(name).join("ctx/koto");
        count(&ctx.join("aimed")) + count(&ctx.join("decisions"))
    }
}

fn pointer(harness: &str, call: &str, position: usize) -> String {
    format!("{harness}/{call}/{position}")
}

/// Assert `out` is a refusal naming `check`, that left `before` entries
/// and printed no fixture text.
fn refused(env: &Env, out: &Out, before: usize, check: &str) {
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), before, "a refusal wrote an entry");
    let json = out.json();
    let message = json["error"].as_str().unwrap();
    assert!(
        message.contains(&format!("'{check}' check")),
        "expected the {check} check: {message}"
    );
    assert!(
        !out.all().contains(fx::MARKER),
        "record text leaked: {}",
        out.all()
    );
}

/// Install `lines` (one question at position 1, header `q`'s) for this
/// thread's harness session, raise nothing, and answer `q` with the
/// fixture pointer.
fn answer_with(env: &Env, q: &Q, lines: &[Value]) -> Out {
    fx::install(
        &fx::harness(),
        &fx::render(lines, &fx::harness(), &[&q.header]),
    );
    env.answer(
        q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    )
}

#[test]
fn a_matching_call_is_accepted_and_the_entry_shows_the_pointer() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let out = answer_with(&env, &q, &lines);
    assert_eq!(out.code, 0, "{}", out.all());
    let d = &out.json()["decision"];
    assert_eq!(d["prompt"]["harness"], fx::harness().as_str());
    assert_eq!(d["prompt"]["call"], fx::CALL);
    assert_eq!(d["prompt"]["position"], 1);
    assert_eq!(d["prompt"]["mark"]["value"], "verified");
    assert_eq!(d["prompt"]["mark"]["source"], "observed");
    assert_eq!(d["decider"]["handle"]["value"], "owner");
    assert_eq!(d["decider"]["handle"]["source"], "handed");
    assert_eq!(d["subject"]["text"], fx::answer_of(&lines, 1));
    assert_eq!(env.entries(), 1);

    let id = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    assert_eq!(shown["reading"], "verified");
    assert_eq!(shown["decision"]["prompt"]["mark"]["source"], "observed");
    assert_eq!(shown["decision"]["decider"]["handle"]["source"], "handed");
    let listed = env
        .ok(&["decisions", "list", ANSWERER, "--format", "v1"])
        .json();
    let entry = &listed["decisions"][0];
    assert_eq!(entry["reading"], "verified");
    assert_eq!(entry["decision"]["prompt"]["mark"]["value"], "verified");
}

/// A question with no options in its record keeps the replacement rule
/// after a program answered it by a label of its content: the person's
/// later prompt answer is taken, cites the program's and is the one in
/// effect.
#[test]
fn a_prompt_answer_replaces_a_programs_answer_by_the_contents_option() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let (_, labels) = fx::shown(&lines, 1);
    let program = env
        .ok(&[
            "decisions",
            "answer",
            RAISER,
            &q.id,
            "--by",
            "person:owner",
            "--program",
            "owner-app",
            "--option",
            &labels[0],
        ])
        .json();
    assert_eq!(program["settled_by"], "person-program", "{program}");

    let out = answer_with(&env, &q, &lines);
    assert_eq!(out.code, 0, "{}", out.all());
    let later = out.json();
    assert_eq!(
        later["decision"]["basis"],
        json!([{"session": RAISER, "id": program["id"]}]),
        "{later}"
    );
    let question = program["question"].as_str().unwrap();
    let history = env.ok(&["decisions", "history", question]).json();
    assert_eq!(history["open"], false, "{history}");
    assert_eq!(history["answer"]["id"], later["id"], "{history}");
    assert_eq!(history["answer"]["settled_by"], "person", "{history}");
}

/// Send `signal` to `child`, and for `SIGSTOP` wait until it has stopped.
fn signal(child: &std::process::Child, signal: libc::c_int) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` is a child this test started and hasn't reaped.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    if signal == libc::SIGSTOP {
        let mut status = 0;
        // SAFETY: as above; WUNTRACED reports the stop without reaping.
        let stopped = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
        assert_eq!(stopped, pid);
        assert!(libc::WIFSTOPPED(status), "the writer exited: {status}");
    }
}

/// A prompt answer and a program's answer to one question with no recorded
/// options, written in a forced order ([`prompt_and_rival_in_order`]).
fn prompt_and_program_in_order(prompt_first: bool) -> (Out, Out, Value) {
    prompt_and_rival_in_order(prompt_first, |labels| {
        let args = ["--by", "person:owner", "--program", "owner-app", "--option"];
        args.into_iter()
            .chain([labels[0].as_str()])
            .map(String::from)
            .collect()
    })
}

/// A prompt answer and a `rival` entry (its `decisions answer` arguments,
/// from the option labels) to one question with no recorded options, both
/// past every check made before the question's marker, then written in a
/// forced order: the test holds the marker until both have reached it, stops
/// the one to come second, frees the marker, lets the first finish and
/// resumes the second. Returns the prompt's outcome, the rival's and the
/// question's history. A prompt answer that doesn't wait for the marker never
/// reaches it, and fails here.
fn prompt_and_rival_in_order(
    prompt_first: bool,
    rival: impl Fn(&[String]) -> Vec<String>,
) -> (Out, Out, Value) {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let (_, labels) = fx::shown(&lines, 1);
    let harness = fx::harness();
    fx::install(&harness, &fx::render(&lines, &harness, &[&q.header]));
    let raised = env.ok(&["decisions", "show", RAISER, &q.id]).json();
    let raiser_id = raised["decision"]["session"]["id"].as_str().unwrap();
    let identity = format!("{raiser_id}/{}", q.id);

    let arrived = held_marker::arrival_dir(&env.root, &identity);
    let held = held_marker::hold(&env.home(), &identity);
    let spawn = |harness: Option<&str>, args: &[&str]| {
        env.command(harness, args)
            .env(held_marker::ARRIVED_ENV, &arrived)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let answer = ["decisions", "answer", RAISER, &q.id];
    let at = pointer(&harness, fx::CALL, 1);
    let prompted = ["--by", "person:owner", "--in", ANSWERER, "--prompt", &at];
    let by_prompt = [&answer[..], &prompted].concat();
    let rival = rival(&labels);
    let rival: Vec<&str> = rival.iter().map(String::as_str).collect();
    let by_rival = [&answer[..], &rival].concat();
    let mut prompt = spawn(Some(harness.as_str()), &by_prompt);
    let mut rival = spawn(None, &by_rival);
    let reached = held_marker::await_both(&arrived, &mut prompt, &mut rival);
    let finish = |child: std::process::Child| {
        let o = child.wait_with_output().unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    };
    if reached != 2 {
        drop(held);
        let (prompt, rival) = (finish(prompt), finish(rival));
        panic!(
            "{reached} of the two writers waited for the marker\n{}\n{}",
            prompt.all(),
            rival.all()
        );
    }
    let (first, second) = if prompt_first {
        (prompt, rival)
    } else {
        (rival, prompt)
    };
    signal(&second, libc::SIGSTOP);
    drop(held);
    let first = finish(first);
    signal(&second, libc::SIGCONT);
    let second = finish(second);
    let history = env.ok(&["decisions", "history", &identity]).json();
    let (prompt, rival) = if prompt_first {
        (first, second)
    } else {
        (second, first)
    };
    (prompt, rival, history)
}

/// A prompt answer recorded while a program's answer waits to be written
/// closes the question first: the program is refused, and the person's own
/// answer is the one in effect.
#[test]
fn a_program_is_refused_when_a_prompt_answer_lands_before_its_write() {
    let (prompt, program, history) = prompt_and_program_in_order(true);
    assert_eq!(prompt.code, 0, "{}", prompt.all());
    assert_eq!(program.code, 2, "{}", program.all());
    let refusal = program.json();
    assert!(
        refusal["error"]
            .as_str()
            .unwrap()
            .contains("already closed"),
        "{refusal}"
    );
    assert_eq!(history["answer"]["id"], prompt.json()["id"], "{history}");
    assert_eq!(history["answer"]["settled_by"], "person", "{history}");
}

/// A program's answer recorded while a prompt answer waits to be written is
/// the earlier of the two: the prompt answer is taken, not refused as closed,
/// and is the one in effect.
#[test]
fn a_prompt_answer_stands_when_a_programs_lands_before_its_write() {
    let (prompt, program, history) = prompt_and_program_in_order(false);
    assert_eq!(program.code, 0, "{}", program.all());
    assert_eq!(prompt.code, 0, "{}", prompt.all());
    assert_eq!(history["answer"]["id"], prompt.json()["id"], "{history}");
    assert_eq!(history["answer"]["settled_by"], "person", "{history}");
}

#[test]
fn a_passed_up_question_takes_a_verified_answer_by_its_identity() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    // Passing it to a person cites an undecided attempt tied to it.
    let tied = format!(
        "{RAISER}:{}",
        env.attempt(RAISER, &[&format!("{RAISER}:{}", q.id)])
    );
    env.ok(&[
        "decisions",
        "readdress",
        RAISER,
        &q.id,
        "--in",
        RAISER,
        "--to",
        "person:dana",
        "--basis",
        &tied,
        "--by",
        "session",
    ]);
    let open = env.ok(&["decisions", "open", "--person", "dana"]).json();
    assert_eq!(open["questions"].as_array().unwrap().len(), 1, "{open}");

    // The prompt still names the question by the identity it was raised
    // with: passing it up changes who it waits on, not what it is.
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:dana",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let d = &out.json()["decision"];
    assert_eq!(d["prompt"]["mark"]["value"], "verified");
    assert_eq!(d["subject"]["text"], fx::answer_of(&lines, 1));
    let open = env.ok(&["decisions", "open", "--person", "dana"]).json();
    assert!(open["questions"].as_array().unwrap().is_empty(), "{open}");
}

#[test]
fn answer_text_is_taken_from_the_result_when_the_caller_passed_other_text() {
    let env = Env::new();
    let mut lines = fx::lines("accepted");
    // A free-text reply, stored verbatim.
    let (question, _) = fx::shown(&lines, 1);
    let reply = format!(
        "{} free text  with  spacing\nand a second line ",
        fx::MARKER
    );
    lines[1]["toolUseResult"]["answers"][question.as_str()] = Value::String(reply.clone());
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        Some("something else"),
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(out.json()["decision"]["subject"]["text"], reply.as_str());
}

#[test]
fn three_positions_of_one_call_are_each_accepted_once() {
    let env = Env::new();
    let lines = fx::lines("accepted-three");
    let qs: Vec<Q> = (1..=3).map(|p| env.raise_shown(&lines, p)).collect();
    let headers: Vec<&str> = qs.iter().map(|q| q.header.as_str()).collect();
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &headers),
    );
    for (i, q) in qs.iter().enumerate() {
        let out = env.answer(
            q,
            Some(fx::harness().as_str()),
            "person:owner",
            Some(&pointer(&fx::harness(), fx::CALL, i + 1)),
            None,
        );
        assert_eq!(out.code, 0, "position {}: {}", i + 1, out.all());
        let d = &out.json()["decision"];
        assert_eq!(d["subject"]["text"], fx::answer_of(&lines, i + 1));
        assert_eq!(d["prompt"]["position"], i + 1);
    }
    assert_eq!(env.entries(), 3);
}

#[test]
fn a_reused_call_position_is_refused_and_the_first_entry_is_unchanged() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let first = answer_with(&env, &q, &lines);
    assert_eq!(first.code, 0, "{}", first.all());
    let id = first.json()["id"].as_str().unwrap().to_string();
    let before_show = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 1, "call-position-reused");
    let after_show = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    assert_eq!(before_show["decision"], after_show["decision"]);
}

#[test]
fn a_missing_call_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), "toolu_absent", 1)),
        None,
    );
    refused(&env, &out, 0, "call");
}

#[test]
fn a_call_that_is_not_the_question_tool_is_refused() {
    let env = Env::new();
    let mut lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    lines[0]["message"]["content"][0]["name"] = Value::String("Bash".into());
    refused(&env, &answer_with(&env, &q, &lines), 0, "tool");
}

#[test]
fn a_call_for_another_question_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    // Two options: content a person answers from offers at least two.
    let other = env.raise(&fx::content(
        "another question",
        &["x".to_string(), "y".to_string()],
    ));
    let wrong = Q {
        id: q.id.clone(),
        header: other.header.clone(),
    };
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&wrong.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "identity");
}

#[test]
fn a_position_outside_the_call_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 2)),
        None,
    );
    refused(&env, &out, 0, "position");
}

/// One byte-comparison case: the call shows `edit` applied to what the
/// stored content holds.
fn byte_case(content_question: &str, labels: &[&str], edit: impl Fn(&mut Value), check: &str) {
    let env = Env::new();
    let labels: Vec<String> = labels.iter().map(|s| s.to_string()).collect();
    let mut lines = fx::lines("accepted");
    {
        let qs = fx::questions_mut(&mut lines);
        qs[0]["question"] = Value::String(content_question.to_string());
        qs[0]["options"] = Value::Array(
            labels
                .iter()
                .map(|l| serde_json::json!({"label": l, "description": fx::MARKER}))
                .collect(),
        );
    }
    let answers = serde_json::json!({ content_question: format!("{} reply", fx::MARKER) });
    lines[1]["toolUseResult"]["answers"] = answers;
    let q = env.raise(&fx::content(content_question, &labels));
    // The untouched copy is accepted in its own environment.
    if check == "none" {
        assert_eq!(answer_with(&env, &q, &lines).code, 0);
        return;
    }
    edit(&mut fx::questions_mut(&mut lines)[0]);
    let shown_q = lines[0]["message"]["content"][0]["input"]["questions"][0]["question"].clone();
    lines[1]["toolUseResult"]["answers"] =
        serde_json::json!({ shown_q.as_str().unwrap(): format!("{} reply", fx::MARKER) });
    refused(&env, &answer_with(&env, &q, &lines), 0, check);
}

const Q1: &str = "ZQX-MARKER caf\u{e9} question: which way?";
const LABELS: [&str; 3] = ["ZQX-MARKER alpha", "ZQX-MARKER beta", "ZQX-MARKER gamma"];

#[test]
fn the_unchanged_byte_fixture_is_accepted() {
    byte_case(Q1, &LABELS, |_| {}, "none");
}

#[test]
fn a_question_text_with_one_byte_changed_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["question"] = Value::String(Q1.replace("way?", "way!")),
        "question-text",
    );
}

#[test]
fn a_question_text_with_trailing_whitespace_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["question"] = Value::String(format!("{Q1} ")),
        "question-text",
    );
}

#[test]
fn a_question_text_differing_only_in_unicode_normalization_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["question"] = Value::String(Q1.replace('\u{e9}', "e\u{301}")),
        "question-text",
    );
}

#[test]
fn an_option_label_with_one_byte_changed_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["options"][1]["label"] = Value::String("ZQX-MARKER betb".into()),
        "options",
    );
}

#[test]
fn an_option_label_differing_only_in_case_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["options"][1]["label"] = Value::String("ZQX-MARKER Beta".into()),
        "options",
    );
}

#[test]
fn a_dropped_option_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| {
            q["options"].as_array_mut().unwrap().pop();
        },
        "options",
    );
}

#[test]
fn an_added_option_is_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| {
            q["options"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"label": "ZQX-MARKER delta", "description": "x"}));
        },
        "options",
    );
}

#[test]
fn two_swapped_options_are_refused() {
    byte_case(
        Q1,
        &LABELS,
        |q| q["options"].as_array_mut().unwrap().swap(0, 1),
        "options",
    );
}

#[test]
fn a_call_in_another_harness_sessions_record_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    // The matching call exists only in harness B's record; the answer runs
    // in harness A.
    fx::install(
        &fx::other_harness(),
        &fx::render(&lines, &fx::other_harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::other_harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "session");
    // Naming its own harness session with B's call id finds no record.
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "record");
    // With a record of its own that lacks the call, the call isn't found.
    fx::install(
        &fx::harness(),
        &fx::render(
            &fx::with_call(&lines, "toolu_mine"),
            &fx::harness(),
            &[&q.header],
        ),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "call");
    // No harness session at all.
    let out = env.answer(
        &q,
        None,
        "person:owner",
        Some(&pointer(&fx::other_harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "session");
}

#[test]
fn a_session_decider_handing_in_a_pointer_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "session",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        Some("x"),
    );
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), 0);
    assert!(out.json()["error"].as_str().unwrap().contains("--prompt"));
    assert!(!out.all().contains(fx::MARKER));
}

#[test]
fn a_handle_other_than_owner_reads_as_that_handles_answer() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:dana",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    assert_eq!(out.code, 0, "{}", out.all());
    let d = &out.json()["decision"];
    assert_eq!(d["decider"]["handle"]["value"], "dana");
    assert_eq!(d["decider"]["handle"]["source"], "handed");
}

#[test]
fn two_answers_racing_on_one_call_position_leave_one_entry() {
    let env = Env::new();
    let base = fx::lines("accepted");
    for i in 0..20 {
        let call = format!("toolu_ZQXMARKERrace{i:04}");
        let lines = fx::with_call(&base, &call);
        let q = env.raise_shown(&lines, 1);
        fx::install(
            &fx::harness(),
            &fx::render(&lines, &fx::harness(), &[&q.header]),
        );
        let before = env.entries();
        let p = pointer(&fx::harness(), &call, 1);
        let args = [
            "decisions",
            "answer",
            RAISER,
            &q.id,
            "--in",
            ANSWERER,
            "--by",
            "person:owner",
            "--prompt",
            &p,
        ];
        let a = env
            .command(Some(fx::harness().as_str()), &args)
            .output_spawned();
        let b = env
            .command(Some(fx::harness().as_str()), &args)
            .output_spawned();
        let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
        let codes = [a.status.code(), b.status.code()];
        assert!(
            codes.contains(&Some(0)) && codes.contains(&Some(2)),
            "round {i}: {codes:?}\n{}\n{}",
            String::from_utf8_lossy(&a.stdout),
            String::from_utf8_lossy(&b.stdout)
        );
        let loser = if a.status.code() == Some(2) { &a } else { &b };
        let text = String::from_utf8_lossy(&loser.stdout);
        assert!(
            text.contains("'call-position-reused' check"),
            "round {i}: {text}"
        );
        assert!(!text.contains(fx::MARKER));
        assert_eq!(env.entries(), before + 1, "round {i}");
    }
}

type LineEdit = Box<dyn Fn(&mut Vec<Value>)>;

trait Spawn {
    fn output_spawned(&mut self) -> std::process::Child;
}

impl Spawn for std::process::Command {
    fn output_spawned(&mut self) -> std::process::Child {
        self.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }
}

#[test]
fn a_result_not_from_the_user_is_refused() {
    // A denied call: the captured denial's structure.
    let env = Env::new();
    let lines = fx::lines("denied");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header, "#x"]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "result");
    assert_eq!(out.json()["code"], "prompt_unverified");

    // An accepted shape whose permission came from something other than
    // the user's reply.
    let env = Env::new();
    let mut lines = fx::lines("accepted");
    lines[1]["permissionDecision"]["source"] = Value::String("hook".into());
    let q = env.raise_shown(&lines, 1);
    refused(&env, &answer_with(&env, &q, &lines), 0, "result");

    // An errored result.
    let env = Env::new();
    let mut lines = fx::lines("accepted");
    lines[1]["message"]["content"][0]["is_error"] = Value::Bool(true);
    let q = env.raise_shown(&lines, 1);
    refused(&env, &answer_with(&env, &q, &lines), 0, "result");
}

/// The answer the result holds for the question at `position`.
fn answer_mut(lines: &mut [Value], position: usize) -> &mut Value {
    let (question, _) = fx::shown(lines, position);
    &mut lines[1]["toolUseResult"]["answers"][question.as_str()]
}

/// Leave the question at `position` out of the result's answers.
fn drop_answer(lines: &mut [Value], position: usize) {
    let (question, _) = fx::shown(lines, position);
    lines[1]["toolUseResult"]["answers"]
        .as_object_mut()
        .unwrap()
        .remove(&question)
        .unwrap();
}

/// Put the harness's mark for an unanswered question under `key`.
fn mark_unanswered(lines: &mut [Value], key: &str) {
    lines[1]["toolUseResult"]["annotations"][key] = serde_json::json!({"unanswered": "skipped"});
}

/// Assert `out` refuses a card that ended without an answer, and left
/// `before` entries.
fn refused_as_unanswered(env: &Env, out: &Out, before: usize, what: &str) {
    assert_eq!(out.code, 2, "{what}: {}", out.all());
    assert_eq!(
        env.entries(),
        before,
        "{what}: a refusal wrote a file: {}",
        out.all()
    );
    let refusal = out.json();
    assert_eq!(refusal["code"], "prompt_unanswered", "{what}: {refusal}");
    assert_eq!(refusal["field"], "prompt", "{what}: {refusal}");
    let message = refusal["error"].as_str().unwrap();
    // A program that runs this command reads a failed check's name after
    // "fails the '", so the text must not hold those words.
    assert!(!message.contains("fails the '"), "{what}: {message}");
    assert!(
        message.contains("the question is still open"),
        "{what}: {message}"
    );
    assert!(
        !out.all().contains(fx::MARKER),
        "record text leaked: {}",
        out.all()
    );
}

/// Put notes on the result in a shape koto doesn't know.
fn unreadable_notes(lines: &mut [Value]) {
    lines[1]["toolUseResult"]["annotations"] = serde_json::json!(["a"]);
}

#[test]
fn a_card_that_ended_without_an_answer_is_refused() {
    let cases: Vec<(&str, LineEdit)> = vec![
        (
            "marked unanswered",
            Box::new(|l: &mut Vec<Value>| {
                let (question, _) = fx::shown(l, 1);
                mark_unanswered(l, &question);
            }),
        ),
        (
            "marked unanswered under a key the card doesn't show",
            Box::new(|l: &mut Vec<Value>| mark_unanswered(l, "another question")),
        ),
        (
            "closed after a wait",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]["afkTimeoutMs"] = 60_000.into();
            }),
        ),
        (
            "a pick of no preference the question didn't offer",
            Box::new(|l: &mut Vec<Value>| *answer_mut(l, 1) = "[No preference]".into()),
        ),
        (
            "an empty answers map",
            Box::new(|l: &mut Vec<Value>| drop_answer(l, 1)),
        ),
        (
            "an empty answer",
            Box::new(|l: &mut Vec<Value>| *answer_mut(l, 1) = "".into()),
        ),
        (
            "a null answer",
            Box::new(|l: &mut Vec<Value>| *answer_mut(l, 1) = Value::Null),
        ),
        // Notes koto can't read don't hide that there's no answer.
        (
            "an empty answers map beside annotations that aren't a map",
            Box::new(|l: &mut Vec<Value>| {
                unreadable_notes(l);
                drop_answer(l, 1);
            }),
        ),
        (
            "an empty answers map beside a note that isn't a map",
            Box::new(|l: &mut Vec<Value>| {
                let (question, _) = fx::shown(l, 1);
                l[1]["toolUseResult"]["annotations"][question.as_str()] = "n".into();
                drop_answer(l, 1);
            }),
        ),
        (
            "an empty answer beside annotations that aren't a map",
            Box::new(|l: &mut Vec<Value>| {
                unreadable_notes(l);
                *answer_mut(l, 1) = "".into();
            }),
        ),
        (
            "a pick of no preference beside annotations that aren't a map",
            Box::new(|l: &mut Vec<Value>| {
                unreadable_notes(l);
                *answer_mut(l, 1) = "[No preference]".into();
            }),
        ),
    ];
    for (what, edit) in cases {
        let env = Env::new();
        let mut lines = fx::lines("accepted");
        let q = env.raise_shown(&lines, 1);
        edit(&mut lines);
        refused_as_unanswered(&env, &answer_with(&env, &q, &lines), 0, what);
        // The question is as open as the message says: shown again and
        // answered, it's recorded.
        let again = "toolu_ZQXMARKERcall000000000002";
        fx::install(
            &fx::harness(),
            &fx::render(
                &fx::with_call(&fx::lines("accepted"), again),
                &fx::harness(),
                &[&q.header],
            ),
        );
        let out = env.answer(
            &q,
            Some(fx::harness().as_str()),
            "person:owner",
            Some(&pointer(&fx::harness(), again, 1)),
            None,
        );
        assert_eq!(out.code, 0, "{what}: {}", out.all());
    }
}

/// Fields that are there but say nothing leave a card's answer as it is.
#[test]
fn a_card_with_no_mark_is_recorded() {
    let cases: Vec<(&str, LineEdit)> = vec![
        (
            "no annotations",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]
                    .as_object_mut()
                    .unwrap()
                    .remove("annotations")
                    .unwrap();
            }),
        ),
        (
            "null annotations and a null wait",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]["annotations"] = Value::Null;
                l[1]["toolUseResult"]["afkTimeoutMs"] = Value::Null;
            }),
        ),
        (
            "a null mark beside a note",
            Box::new(|l: &mut Vec<Value>| {
                let (question, _) = fx::shown(l, 1);
                l[1]["toolUseResult"]["annotations"][question.as_str()] =
                    serde_json::json!({"unanswered": null, "notes": "n"});
            }),
        ),
        (
            "a note under a key the card doesn't show",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]["annotations"]["another question"] =
                    serde_json::json!({"notes": "n"});
            }),
        ),
        (
            "a pick of no preference the question offered",
            Box::new(|l: &mut Vec<Value>| {
                fx::questions_mut(l)[0]["options"][1]["label"] = "[No preference]".into();
                *answer_mut(l, 1) = "[No preference]".into();
            }),
        ),
    ];
    for (what, edit) in cases {
        let env = Env::new();
        let mut lines = fx::lines("accepted");
        edit(&mut lines);
        let q = env.raise_shown(&lines, 1);
        let out = answer_with(&env, &q, &lines);
        assert_eq!(out.code, 0, "{what}: {}", out.all());
        assert_eq!(
            out.json()["decision"]["subject"]["text"],
            fx::answer_of(&lines, 1),
            "{what}"
        );
    }
}

/// The question at position 2 of a card with three has no answer: the other
/// two are recorded.
#[test]
fn an_unanswered_question_leaves_its_neighbours_recorded() {
    let cases: Vec<(&str, LineEdit)> = vec![
        (
            "marked unanswered",
            Box::new(|l: &mut Vec<Value>| {
                let (question, _) = fx::shown(l, 2);
                mark_unanswered(l, &question);
            }),
        ),
        ("left out", Box::new(|l: &mut Vec<Value>| drop_answer(l, 2))),
        (
            "a pick of no preference only its neighbour offered",
            Box::new(|l: &mut Vec<Value>| {
                fx::questions_mut(l)[0]["options"][1]["label"] = "[No preference]".into();
                *answer_mut(l, 1) = "[No preference]".into();
                *answer_mut(l, 2) = "[No preference]".into();
            }),
        ),
    ];
    for (what, edit) in cases {
        let env = Env::new();
        let mut lines = fx::lines("accepted-three");
        edit(&mut lines);
        let qs: Vec<Q> = (1..=3).map(|p| env.raise_shown(&lines, p)).collect();
        let answers = card_answers(&env, &qs, &lines);
        refused_as_unanswered(&env, &answers[1], 2, what);
        for position in [1, 3] {
            let out = &answers[position - 1];
            assert_eq!(out.code, 0, "{what}, position {position}: {}", out.all());
            assert_eq!(
                out.json()["decision"]["subject"]["text"],
                fx::answer_of(&lines, position),
                "{what}"
            );
        }
    }
}

/// A mark that can't be matched to a question, or a card closed after a wait,
/// says nothing about which question was answered: none is recorded.
#[test]
fn a_mark_that_names_no_question_on_the_card_refuses_them_all() {
    let cases: Vec<(&str, LineEdit)> = vec![
        (
            "an unknown key",
            Box::new(|l: &mut Vec<Value>| mark_unanswered(l, "another question")),
        ),
        (
            "closed after a wait",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]["afkTimeoutMs"] = 60_000.into();
            }),
        ),
    ];
    for (what, edit) in cases {
        let env = Env::new();
        let mut lines = fx::lines("accepted-three");
        edit(&mut lines);
        let qs: Vec<Q> = (1..=3).map(|p| env.raise_shown(&lines, p)).collect();
        for out in card_answers(&env, &qs, &lines) {
            refused_as_unanswered(&env, &out, 0, what);
        }
    }
}

/// Install `lines` as one card showing `qs` in order, and answer each from
/// its position.
fn card_answers(env: &Env, qs: &[Q], lines: &[Value]) -> Vec<Out> {
    let headers: Vec<&str> = qs.iter().map(|q| q.header.as_str()).collect();
    fx::install(&fx::harness(), &fx::render(lines, &fx::harness(), &headers));
    qs.iter()
        .enumerate()
        .map(|(i, q)| {
            env.answer(
                q,
                Some(fx::harness().as_str()),
                "person:owner",
                Some(&pointer(&fx::harness(), fx::CALL, i + 1)),
                None,
            )
        })
        .collect()
}

#[test]
fn an_unrecognized_record_shape_is_refused() {
    let cases: Vec<(&str, LineEdit)> = vec![
        (
            "a renamed field in the call",
            Box::new(|l: &mut Vec<Value>| {
                let input = l[0]["message"]["content"][0]["input"]
                    .as_object_mut()
                    .unwrap();
                let qs = input.remove("questions").unwrap();
                input.insert("qs".into(), qs);
            }),
        ),
        (
            "a missing field in the result",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]
                    .as_object_mut()
                    .unwrap()
                    .remove("answers");
            }),
        ),
        (
            "an answers map that isn't one",
            Box::new(|l: &mut Vec<Value>| {
                l[1]["toolUseResult"]["answers"] = serde_json::json!(["a"]);
            }),
        ),
        (
            "an answer that isn't text",
            Box::new(|l: &mut Vec<Value>| *answer_mut(l, 1) = serde_json::json!(["a"])),
        ),
        (
            "annotations that aren't a map",
            Box::new(|l: &mut Vec<Value>| unreadable_notes(l)),
        ),
        (
            "a note that isn't a map",
            Box::new(|l: &mut Vec<Value>| {
                let (question, _) = fx::shown(l, 1);
                l[1]["toolUseResult"]["annotations"][question.as_str()] = "n".into();
            }),
        ),
        (
            "annotations that aren't a map, and no answers map",
            Box::new(|l: &mut Vec<Value>| {
                unreadable_notes(l);
                l[1]["toolUseResult"]
                    .as_object_mut()
                    .unwrap()
                    .remove("answers")
                    .unwrap();
            }),
        ),
        (
            "annotations and answers that aren't maps",
            Box::new(|l: &mut Vec<Value>| {
                unreadable_notes(l);
                l[1]["toolUseResult"]["answers"] = serde_json::json!(["a"]);
            }),
        ),
        (
            "a marked result with no answers map",
            Box::new(|l: &mut Vec<Value>| {
                let result = l[1]["toolUseResult"].as_object_mut().unwrap();
                result.remove("answers");
                result.insert("afkTimeoutMs".into(), 60_000.into());
            }),
        ),
        (
            "a missing header",
            Box::new(|l: &mut Vec<Value>| {
                fx::questions_mut(l)[0]
                    .as_object_mut()
                    .unwrap()
                    .remove("header");
            }),
        ),
    ];
    for (what, edit) in cases {
        let env = Env::new();
        let mut lines = fx::lines("accepted");
        let q = env.raise_shown(&lines, 1);
        edit(&mut lines);
        let out = answer_with(&env, &q, &lines);
        assert!(out.code == 2, "{what}: {}", out.all());
        refused(&env, &out, 0, "shape");
        assert_eq!(out.json()["code"], "prompt_unverified", "{what}");
    }

    // A line that is not valid JSON where the call should be.
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let text = fx::render(&lines, &fx::harness(), &[&q.header]);
    let mut broken: Vec<String> = text.lines().map(str::to_string).collect();
    broken[0] = format!(
        "{{\"type\":\"assistant\",\"id\":\"{}\", {} not json",
        fx::CALL,
        fx::MARKER
    );
    fx::install(&fx::harness(), &(broken.join("\n") + "\n"));
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "shape");
}

#[test]
fn a_person_answer_with_no_evidence_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown_to(&lines, 1, "session:answerer");
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        None,
        Some("yes"),
    );
    assert_eq!(out.code, 2, "{}", out.all());
    assert_eq!(env.entries(), 0);
    assert!(out.json()["error"]
        .as_str()
        .unwrap()
        .contains("a person's answer needs the question-prompt evidence"));
    // A session's answer with no pointer is still accepted.
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "session",
        None,
        Some("yes"),
    );
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn no_caller_input_produces_the_mark() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown_to(&lines, 1, "session:answerer");
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    // A claim of verification in the caller's text, with a pointer that
    // fails a check, is refused.
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 3)),
        Some("verified"),
    );
    refused(&env, &out, 0, "position");
    let out = env.run_h(
        Some(fx::harness().as_str()),
        &[
            "decisions",
            "answer",
            RAISER,
            &q.id,
            "--in",
            ANSWERER,
            "--by",
            "session",
            "--text",
            "verified",
            "--reason",
            "verified",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.json()["decision"].get("prompt").is_none());
}

#[test]
fn reading_a_verified_entry_does_not_open_the_record() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let out = answer_with(&env, &q, &lines);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    std::fs::remove_file(fx::record_path(&fx::harness())).unwrap();
    let shown = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    assert_eq!(shown["reading"], "verified");
}

#[test]
fn a_question_without_stored_content_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    // A question raised naming a packet whose content was never written
    // (an ask to a person can no longer be raised with no packet at all).
    let (shown, labels) = fx::shown(&lines, 1);
    let packet = format!("packet={}", fx::packet(&fx::content(&shown, &labels)));
    let basis = format!("{RAISER}:{}", env.attempt(RAISER, &[]));
    let out = env
        .ok(&[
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
            &packet,
            "--basis",
            &basis,
            "--by",
            "session",
        ])
        .json();
    let q = Q {
        id: out["id"].as_str().unwrap().to_string(),
        header: "#00000000000".to_string(),
    };
    refused(&env, &answer_with(&env, &q, &lines), 0, "content");
}

/// Answer `q` from session `answerer`, in harness session `harness`, citing
/// `pointer`.
fn answer_in(env: &Env, q: &Q, answerer: &str, harness: &str, pointer: &str) -> Out {
    env.run_h(
        Some(harness),
        &[
            "decisions",
            "answer",
            RAISER,
            &q.id,
            "--in",
            answerer,
            "--by",
            "person:owner",
            "--prompt",
            pointer,
        ],
    )
}

#[test]
fn a_record_under_a_redirected_home_is_not_read() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    // A record the caller wrote under the `HOME` the command runs with,
    // not under the account's home: koto never looks there.
    let forged = env
        .home()
        .join(".claude/projects/forged")
        .join(format!("{}.jsonl", fx::harness()));
    std::fs::create_dir_all(forged.parent().unwrap()).unwrap();
    std::fs::write(&forged, fx::render(&lines, &fx::harness(), &[&q.header])).unwrap();
    let out = env.answer(
        &q,
        Some(&fx::harness()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "record");
}

#[test]
fn a_harness_session_other_than_the_one_koto_recorded_is_refused() {
    let env = Env::new();
    // A session koto saw created by harness session A.
    let template = env.root.join("work.md");
    let created = env.run_h(
        Some(&fx::harness()),
        &["init", "bound", "--template", template.to_str().unwrap()],
    );
    assert_eq!(created.code, 0, "{}", created.all());
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    // A valid record for harness session B, and the answer run with B.
    fx::install(
        &fx::other_harness(),
        &fx::render(&lines, &fx::other_harness(), &[&q.header]),
    );
    let p = pointer(&fx::other_harness(), fx::CALL, 1);
    let out = answer_in(&env, &q, "bound", &fx::other_harness(), &p);
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(out.json()["error"]
        .as_str()
        .unwrap()
        .contains("'session' check"));
    assert_eq!(env.entries_of("bound"), 0);
    // The same answer from harness session A is accepted.
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let p = pointer(&fx::harness(), fx::CALL, 1);
    let out = answer_in(&env, &q, "bound", &fx::harness(), &p);
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn a_reply_source_outside_the_allow_list_is_refused() {
    for source in ["userSettings", "user_abort", "user", "user_temporaryx"] {
        let env = Env::new();
        let mut lines = fx::lines("accepted");
        lines[1]["permissionDecision"]["source"] = Value::String(source.into());
        let q = env.raise_shown(&lines, 1);
        refused(&env, &answer_with(&env, &q, &lines), 0, "result");
    }
}

#[test]
fn a_side_conversation_call_or_result_is_refused() {
    for line in [0, 1] {
        let env = Env::new();
        let mut lines = fx::lines("accepted");
        lines[line]["isSidechain"] = Value::Bool(true);
        let q = env.raise_shown(&lines, 1);
        refused(&env, &answer_with(&env, &q, &lines), 0, "sidechain");
    }
}

#[test]
fn a_result_before_its_call_or_a_repeated_call_id_is_refused() {
    // The result line first.
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let swapped = vec![lines[1].clone(), lines[0].clone()];
    refused(&env, &answer_with(&env, &q, &swapped), 0, "shape");

    // The call twice, then its result.
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let doubled = vec![lines[0].clone(), lines[0].clone(), lines[1].clone()];
    refused(&env, &answer_with(&env, &q, &doubled), 0, "shape");

    // The call, then its result twice.
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let doubled = vec![lines[0].clone(), lines[1].clone(), lines[1].clone()];
    refused(&env, &answer_with(&env, &q, &doubled), 0, "shape");
}

#[test]
fn a_call_made_before_the_question_was_raised_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render_at(
            &lines,
            &fx::harness(),
            &[&q.header],
            "2020-01-01T00:00:00.000Z",
        ),
    );
    let out = env.answer(
        &q,
        Some(&fx::harness()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "time");
}

#[test]
fn a_record_line_past_the_cap_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let mut text = "x".repeat(16 * 1024 * 1024 + 1);
    text.push('\n');
    text.push_str(&fx::render(&lines, &fx::harness(), &[&q.header]));
    fx::install(&fx::harness(), &text);
    let out = env.answer(
        &q,
        Some(&fx::harness()),
        "person:owner",
        Some(&pointer(&fx::harness(), fx::CALL, 1)),
        None,
    );
    refused(&env, &out, 0, "shape");
}

#[test]
fn answers_from_two_sessions_racing_on_one_call_position_leave_one_entry() {
    let env = Env::new();
    env.init("answerer2");
    let base = fx::lines("accepted");
    for i in 0..20 {
        let call = format!("toolu_ZQXMARKERpair{i:04}");
        let lines = fx::with_call(&base, &call);
        let q = env.raise_shown(&lines, 1);
        fx::install(
            &fx::harness(),
            &fx::render(&lines, &fx::harness(), &[&q.header]),
        );
        let before = env.entries_of(ANSWERER) + env.entries_of("answerer2");
        let p = pointer(&fx::harness(), &call, 1);
        let args = |answerer: &'static str| {
            vec![
                "decisions".to_string(),
                "answer".to_string(),
                RAISER.to_string(),
                q.id.clone(),
                "--in".to_string(),
                answerer.to_string(),
                "--by".to_string(),
                "person:owner".to_string(),
                "--prompt".to_string(),
                p.clone(),
            ]
        };
        let a_args = args(ANSWERER);
        let b_args = args("answerer2");
        let a_args: Vec<&str> = a_args.iter().map(String::as_str).collect();
        let b_args: Vec<&str> = b_args.iter().map(String::as_str).collect();
        let a = env.command(Some(&fx::harness()), &a_args).output_spawned();
        let b = env.command(Some(&fx::harness()), &b_args).output_spawned();
        let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
        let codes = [a.status.code(), b.status.code()];
        assert!(
            codes.contains(&Some(0)) && codes.contains(&Some(2)),
            "round {i}: {codes:?}\n{}\n{}",
            String::from_utf8_lossy(&a.stdout),
            String::from_utf8_lossy(&b.stdout)
        );
        let loser = if a.status.code() == Some(2) { &a } else { &b };
        let text = String::from_utf8_lossy(&loser.stdout);
        assert!(
            text.contains("'call-position-reused' check"),
            "round {i}: {text}"
        );
        assert_eq!(
            env.entries_of(ANSWERER) + env.entries_of("answerer2"),
            before + 1,
            "round {i}"
        );
    }
}

/// Record a verified answer to a fresh question; return the question and
/// the answer's id.
fn verified_answer(env: &Env) -> (Q, String) {
    verified_answer_to(env, "person:owner")
}

/// [`verified_answer`] on a question raised to `recipient`.
fn verified_answer_to(env: &Env, recipient: &str) -> (Q, String) {
    let lines = fx::lines("accepted");
    let q = env.raise_shown_to(&lines, 1, recipient);
    let out = answer_with(env, &q, &lines);
    assert_eq!(out.code, 0, "{}", out.all());
    let id = out.json()["id"].as_str().unwrap().to_string();
    (q, id)
}

/// The reading `koto next` gives the answer to `q` in its `questions`.
fn next_reading(env: &Env, extra: &[(&str, &Path)], q: &Q) -> Value {
    let mut cmd = env.command(None, &["next", RAISER]);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let json: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "not JSON: {e}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    json["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("no questions: {json}"))
        .iter()
        .find(|e| e["id"] == q.id.as_str())
        .unwrap_or_else(|| panic!("no entry for the question: {json}"))["answer"]["reading"]
        .clone()
}

#[test]
fn the_questions_on_next_carry_the_answers_reading() {
    let env = Env::new();
    let (q, _) = verified_answer_to(&env, "session:answerer");
    assert_eq!(next_reading(&env, &[], &q), "verified");
    // Without this host's note the same answer reads remote.
    std::fs::remove_file(
        env.root
            .join("sessions")
            .join(ANSWERER)
            .join("koto-verified-here"),
    )
    .unwrap();
    assert_eq!(next_reading(&env, &[], &q), "a remote session's answer");
}

#[test]
fn a_copied_session_directory_or_a_hand_written_note_reads_remote() {
    let env = Env::new();
    let (q, id) = verified_answer_to(&env, "session:answerer");
    let sessions = env.root.join("sessions");

    // The sessions directory copied to another koto root, note and all.
    let other = env.root.join("other-home");
    let copied = env.root.join("copied-sessions");
    std::fs::create_dir_all(&other).unwrap();
    let status = std::process::Command::new("cp")
        .args(["-a"])
        .arg(&sessions)
        .arg(&copied)
        .status()
        .unwrap();
    assert!(status.success());
    // With the session's own copy of its template, so `next` runs there.
    let log = copied
        .join(RAISER)
        .join(format!("koto-{RAISER}.state.jsonl"));
    let log = std::fs::read_to_string(log).unwrap();
    let first: Value = serde_json::from_str(log.lines().nth(1).unwrap()).unwrap();
    let cached = Path::new(first["payload"]["template_path"].as_str().unwrap());
    let own = copied.join(RAISER).join(cached.file_name().unwrap());
    std::fs::copy(cached, own).unwrap();
    let extra: [(&str, &Path); 2] = [("KOTO_HOME", &other), ("KOTO_SESSIONS_BASE", &copied)];
    let mut cmd = env.command(None, &["decisions", "show", ANSWERER, &id]);
    for (k, v) in &extra {
        cmd.env(k, v);
    }
    let shown: Value = serde_json::from_slice(&cmd.output().unwrap().stdout).unwrap();
    assert_eq!(shown["reading"], "a remote session's answer", "{shown}");
    assert_eq!(next_reading(&env, &extra, &q), "a remote session's answer");
    // The original still reads verified.
    let shown = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    assert_eq!(shown["reading"], "verified");

    // A body written by hand beside the real one, never prompted, with
    // note lines naming it: one bare, one carrying the real line's seal.
    let aimed = sessions.join(ANSWERER).join("ctx/koto/aimed");
    let dir = std::fs::read_dir(&aimed)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let real = std::fs::read_to_string(dir.join(&id)).unwrap();
    let forged_id = format!("{:012}", id.parse::<u64>().unwrap() + 1);
    let mut body: Value = serde_json::from_str(&real).unwrap();
    body["id"] = Value::String(forged_id.clone());
    body["subject"]["text"] = Value::String("forged".into());
    std::fs::write(dir.join(&forged_id), serde_json::to_vec(&body).unwrap()).unwrap();
    let note_path = sessions.join(ANSWERER).join("koto-verified-here");
    let note = std::fs::read_to_string(&note_path).unwrap();
    let real_line = note.lines().next().unwrap();
    let mut parts = real_line.split(' ');
    let (sid, _, seal) = (
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap(),
    );
    std::fs::write(
        &note_path,
        format!("{note}{sid} {forged_id}\n{sid} {forged_id} {seal}\n"),
    )
    .unwrap();
    let shown = env.ok(&["decisions", "show", ANSWERER, &forged_id]).json();
    assert_eq!(shown["reading"], "a remote session's answer", "{shown}");
    assert_eq!(shown["decision"]["prompt"]["mark"]["value"], "remote");
}

#[test]
fn an_answer_stopped_before_its_entry_is_published_frees_the_position() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let p = pointer(&fx::harness(), fx::CALL, 1);
    let args = [
        "decisions",
        "answer",
        RAISER,
        &q.id,
        "--in",
        ANSWERER,
        "--by",
        "person:owner",
        "--prompt",
        &p,
    ];
    // The debug build's existing fault point after the pre-publish step:
    // the process stops as a killed one would, with the marker taken and
    // the note line written, before the entry exists.
    let stopped = env
        .command(Some(&fx::harness()), &args)
        .env("KOTO_TEST_DECISION_FAULT", "after-event")
        .output()
        .unwrap();
    assert_eq!(stopped.status.code(), Some(86));
    assert_eq!(env.entries(), 0);
    assert!(std::fs::read_dir(env.home().join("prompt-uses"))
        .unwrap()
        .next()
        .is_some());
    let note = env
        .root
        .join("sessions")
        .join(ANSWERER)
        .join("koto-verified-here");
    assert_eq!(std::fs::read_to_string(&note).unwrap().lines().count(), 1);

    // The same answer again: the stale marker is taken over, the answer is
    // recorded once and reads verified.
    let out = env.run_h(Some(&fx::harness()), &args);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(env.entries(), 1);
    let id = out.json()["id"].as_str().unwrap().to_string();
    let shown = env.ok(&["decisions", "show", ANSWERER, &id]).json();
    assert_eq!(shown["reading"], "verified");
    // And another is refused: the position is used now.
    let again = env.run_h(Some(&fx::harness()), &args);
    refused(&env, &again, 1, "call-position-reused");
}

#[test]
fn a_host_identity_others_may_write_seals_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let (_, first) = verified_answer(&env);
    let host_id = env.home().join("host-id");
    std::fs::set_permissions(&host_id, std::fs::Permissions::from_mode(0o620)).unwrap();
    let shown = env.ok(&["decisions", "show", ANSWERER, &first]).json();
    assert_eq!(shown["reading"], "a remote session's answer");
    // A new answer would read remote too, so it isn't recorded.
    let call = "toolu_ZQXMARKERmode";
    let lines = fx::with_call(&fx::lines("accepted"), call);
    let q = env.raise_shown(&lines, 1);
    fx::install(
        &fx::harness(),
        &fx::render(&lines, &fx::harness(), &[&q.header]),
    );
    let out = env.answer(
        &q,
        Some(fx::harness().as_str()),
        "person:owner",
        Some(&pointer(&fx::harness(), call, 1)),
        None,
    );
    assert_eq!(out.code, 3, "{}", out.all());
    let refusal = out.json();
    assert_eq!(refusal["code"], "decision_write_failed", "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.ends_with("others may write it"), "{error}");
    assert_eq!(env.entries(), 1);
}

#[test]
fn a_verified_person_answer_rings_the_raiser_wake_as_a_session_answer_does() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let wake = env.home().join("wakes").join(RAISER);
    assert!(!wake.exists(), "no wake before the answer");
    let out = answer_with(&env, &q, &lines);
    assert_eq!(out.code, 0, "{}", out.all());
    let rung = std::fs::read_to_string(&wake).expect("the raiser's wake file is rung");
    assert_eq!(rung.lines().count(), 1, "one ring per answer: {rung:?}");
    assert!(
        !env.home().join("wakes").join(ANSWERER).exists(),
        "the answering session is not rung"
    );
}

/// On a question with no options on its record, a person's own answer at a
/// prompt replaces one given through a program.
#[test]
fn a_prompt_answer_replaces_one_given_through_a_program() {
    let (prompt, program, history) = prompt_and_program_in_order(false);
    assert_eq!(program.code, 0, "{}", program.all());
    assert_eq!(prompt.code, 0, "{}", prompt.all());
    let (prompt, program) = (prompt.json(), program.json());
    assert_eq!(
        prompt["decision"]["basis"],
        json!([{"session": program["decision"]["session"]["name"], "id": program["id"]}]),
        "a person's own answer at a prompt replaces one given through a program: {prompt}"
    );
    assert_eq!(history["answer"]["id"], prompt["id"], "{history}");
}

/// The arguments of the raiser's withdrawal, after `decisions answer <raiser>
/// <id>`.
const WITHDRAWAL: [&str; 8] = [
    "--in",
    RAISER,
    "--by",
    "session",
    "--outcome",
    "withdrawn",
    "--reason",
    "not needed",
];

/// Assert `out` refused an answer because `withdrawal` closed the question.
fn refused_as_withdrawn(out: &Out, withdrawal: &Value) {
    assert_eq!(out.code, 2, "{}", out.all());
    let refusal = out.json();
    assert_eq!(refusal["code"], "invalid_decision", "{refusal}");
    assert_eq!(refusal["field"], "id", "{refusal}");
    let entry = format!("{RAISER}:{}", withdrawal["id"].as_str().unwrap());
    let message = refusal["error"].as_str().unwrap();
    assert!(
        message.contains("already closed (withdrawn)") && message.contains(&entry),
        "{refusal}"
    );
}

/// A pick on a withdrawn question with no options on its record is refused,
/// and writes nothing.
#[test]
fn a_prompt_answer_to_a_withdrawn_question_is_refused() {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let withdraw = [&["decisions", "answer", RAISER, &q.id][..], &WITHDRAWAL].concat();
    let withdrawal = env.ok(&withdraw).json();
    let before = env.entries();
    let out = answer_with(&env, &q, &lines);
    refused_as_withdrawn(&out, &withdrawal);
    assert_eq!(env.entries(), before, "a refusal wrote an entry");
}

/// A withdrawal recorded while a prompt answer waits to be written closes
/// the question first: the prompt answer is refused.
#[test]
fn a_prompt_answer_is_refused_when_a_withdrawal_lands_before_its_write() {
    let withdrawal = |_: &[String]| WITHDRAWAL.map(String::from).to_vec();
    let (prompt, withdrawal, history) = prompt_and_rival_in_order(false, withdrawal);
    assert_eq!(withdrawal.code, 0, "{}", withdrawal.all());
    refused_as_withdrawn(&prompt, &withdrawal.json());
    assert_eq!(history["answer"]["outcome"], "withdrawn", "{history}");
}

/// A user entry of the harness session, with `labels` on it.
fn message(labels: Value) -> String {
    let mut entry = json!({
        "type": "user",
        "isSidechain": false,
        "sessionId": fx::harness(),
        "timestamp": fx::now(),
        "message": {"role": "user", "content": "go on"},
    });
    for (key, value) in labels.as_object().unwrap() {
        entry[key] = value.clone();
    }
    entry.to_string()
}

/// A message whose prompt source is `source`.
fn from(source: &str) -> String {
    message(json!({"promptSource": source}))
}

/// The surface stored for the accepted card's answer when its record holds
/// the lines `before` ahead of the call and `between` ahead of the result.
fn surface_of_card(before: &[String], between: &[String]) -> String {
    let env = Env::new();
    let lines = fx::lines("accepted");
    let q = env.raise_shown(&lines, 1);
    let card = fx::render(&lines, &fx::harness(), &[&q.header]);
    let (call, result) = card.trim_end().split_once('\n').unwrap();
    let rows = [before, &[call.to_string()], between, &[result.to_string()]];
    fx::install(&fx::harness(), &(rows.concat().join("\n") + "\n"));
    let pointer = pointer(&fx::harness(), fx::CALL, 1);
    let harness = fx::harness();
    let out = env.answer(&q, Some(&harness), "person:owner", Some(&pointer), None);
    assert_eq!(out.code, 0, "{before:?} {between:?}: {}", out.all());
    let answer = out.json();
    let surface = answer["decision"]["decider"]["surface"].clone();
    let id = answer["id"].as_str().unwrap();
    let shown = env.ok(&["decisions", "show", ANSWERER, id]).json();
    assert_eq!(shown["decision"]["decider"]["surface"], surface);
    surface.as_str().unwrap().to_string()
}

/// A card's own lines carry no label, so the last message before it with a
/// prompt source koto knows says whether a program hosts the session.
#[test]
fn a_cards_surface_follows_the_last_labelled_message_before_it() {
    let sdk = || from("sdk");
    let typed = || from("typed");
    for (what, before, surface) in [
        ("a hosted session", vec![sdk()], "hosted"),
        ("a host after a terminal", vec![typed(), sdk()], "hosted"),
        (
            "another session's message through the host",
            vec![
                typed(),
                message(json!({
                    "promptSource": "sdk",
                    "turnOrigin": "peer",
                    "origin": {"kind": "peer"},
                })),
            ],
            "hosted",
        ),
        ("typed", vec![sdk(), typed()], "terminal"),
        ("queued", vec![sdk(), from("queued")], "terminal"),
        (
            "an accepted suggestion",
            vec![sdk(), from("suggestion_accepted")],
            "terminal",
        ),
        ("no message", vec![], "terminal"),
        (
            "no known label",
            vec![from("system"), message(json!({}))],
            "terminal",
        ),
    ] {
        assert_eq!(surface_of_card(&before, &[]), surface, "{what}");
    }
}

/// Lines that say nothing about the host are passed over, and none of them
/// refuses the answer.
#[test]
fn a_cards_surface_passes_over_lines_that_show_no_host() {
    let passed_over = [
        ("no label", message(json!({}))),
        ("a null label", message(json!({"promptSource": null}))),
        (
            "a label of another type",
            message(json!({"promptSource": 7})),
        ),
        ("an unknown label", from("system")),
        (
            "a line that isn't JSON",
            "{\"promptSource\":\"typed\"".to_string(),
        ),
    ];
    for (what, line) in passed_over {
        let before = [from("sdk"), line];
        assert_eq!(surface_of_card(&before, &[]), "hosted", "{what}");
    }
    let subagent = |source: &str| message(json!({"promptSource": source, "isSidechain": true}));
    let before = [from("sdk"), subagent("typed")];
    assert_eq!(surface_of_card(&before, &[]), "hosted");
    let before = [from("typed"), subagent("sdk")];
    assert_eq!(surface_of_card(&before, &[]), "terminal");
    // Quoted in a message, or on a line that is no user entry, it's no label.
    let quoted = json!({"message": {"role": "user", "content": {"promptSource": "sdk"}}});
    let other = json!({"type": "attachment", "promptSource": "sdk"});
    let before = [from("typed"), message(quoted), message(other)];
    assert_eq!(surface_of_card(&before, &[]), "terminal");
}

/// "Before the card" is the order of the record's lines: a later line counts
/// for nothing, whatever its time.
#[test]
fn a_cards_surface_goes_by_the_order_of_the_lines() {
    let at = |source: &str, time: &str| message(json!({"promptSource": source, "timestamp": time}));
    let before = [
        at("typed", "2099-01-01T00:00:00.000Z"),
        at("sdk", "2001-01-01T00:00:00.000Z"),
    ];
    assert_eq!(surface_of_card(&before, &[]), "hosted");
    let after = [at("sdk", "2001-01-01T00:00:00.000Z")];
    assert_eq!(surface_of_card(&[from("typed")], &after), "terminal");
    assert_eq!(surface_of_card(&[], &after), "terminal");
}
