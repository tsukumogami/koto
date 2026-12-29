//! A person's answer recorded in the session that asked (issue 1282). An
//! agent session that drives no workflow has one koto session, its anchor:
//! it asks a person there, and the person answers in the same conversation.
//! `koto decisions answer <anchor> <question> --in <anchor>` takes that
//! answer when it comes with evidence koto can check, and nobody else's. A
//! workflow session that asked takes no answer itself.
//!
//! Every test runs the real binary with `HOME`, `KOTO_HOME` and
//! `KOTO_SESSIONS_BASE` in its own temporary directory. The harness records
//! are made up and sit under the stand-in account home
//! (`support/prompt_fixture.rs`). "Writes nothing" compares every file of
//! the koto home and of the sessions before and after.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_fs::TempDir;
use prompt_fixture as fx;
use serde_json::{json, Value};

const CLEARED_ENV: [&str; 7] = [
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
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

const OWNER: &str = "person:owner";

/// What koto says when a session is asked to hold an answer to its own
/// question that it can't take.
const REFUSAL: &str = "an answer is recorded in the session it is given in, never in the asker's";

/// What the owner types in reply.
const REPLY: &str = "the first one, please";

/// How the owner gives an answer.
#[derive(Debug, Clone, Copy)]
enum Way {
    Prompt,
    Typed,
}

const WAYS: [Way; 2] = [Way::Prompt, Way::Typed];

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
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}", self.all()))
    }

    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// A question and what a prompt that puts it to the owner names it by.
struct Ask {
    session: String,
    id: String,
    identity: String,
    header: String,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "lead", "asker", "sessions"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        Env {
            _records: fx::Records::new(),
            _tmp: tmp,
            root,
        }
    }

    /// The folder the asking session works in.
    fn asker(&self) -> PathBuf {
        self.root.join("asker")
    }

    /// The folder of the session responsible for the asking one.
    fn lead(&self) -> PathBuf {
        self.root.join("lead")
    }

    /// Run koto in `dir`, for harness session `harness` when one is given.
    fn run_in(&self, dir: &Path, harness: Option<&str>, args: &[&str]) -> Out {
        let mut cmd = koto_command::koto_std();
        for name in CLEARED_ENV {
            cmd.env_remove(name);
        }
        if let Some(h) = harness {
            cmd.env("CLAUDE_CODE_SESSION_ID", h);
        }
        cmd.current_dir(dir);
        cmd.env("HOME", self.root.join("home"));
        cmd.env("KOTO_HOME", self.root.join("home"));
        cmd.env("KOTO_SESSIONS_BASE", self.root.join("sessions"));
        let output = cmd.args(args).output().unwrap();
        Out {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn ok_in(&self, dir: &Path, harness: Option<&str>, args: &[&str]) -> Out {
        let out = self.run_in(dir, harness, args);
        assert_eq!(out.code, 0, "{args:?}\n{}", out.all());
        out
    }

    /// Run koto from a folder no session works in.
    fn ok(&self, args: &[&str]) -> Out {
        self.ok_in(&self.root, None, args)
    }

    /// A workflow session that works in `dir`.
    fn workflow(&self, name: &str, dir: &Path) {
        let template = self.root.join("work.md");
        let args = ["init", name, "--template", template.to_str().unwrap()];
        self.ok_in(dir, Some(&fx::harness()), &args);
    }

    /// The anchor of this test's agent session, which works in
    /// [`Env::asker`] and was dispatched by `parent` when one is named.
    fn anchor(&self, parent: Option<&str>) -> String {
        let harness = format!("--harness-session={}", fx::harness());
        let by = parent.map(|p| format!("--dispatched-by={p}"));
        let mut args = vec!["session", "anchor", "open", &harness, "--source=startup"];
        args.extend(by.as_deref());
        let out = self.ok_in(&self.asker(), Some(&fx::harness()), &args);
        let name = out.stdout.lines().find_map(|l| l.strip_prefix("anchor="));
        name.unwrap().to_string()
    }

    /// Raise a question with stored content in `session` to `recipient`.
    fn raise(&self, session: &str, recipient: &str) -> Ask {
        let me = fx::harness();
        let record = |rest: &[&str]| {
            let args = [&["decisions", "record", session, "--by", "session"], rest].concat();
            self.ok_in(&self.asker(), Some(&me), &args).json()
        };
        let attempt = record(&[
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            "what=could not decide which way",
            "--subject",
            "result=undecided",
        ]);
        let basis = format!("{session}:{}", attempt["id"].as_str().unwrap());
        let (question, labels) = fx::shown(&fx::lines("accepted"), 1);
        let content = fx::content(&question, &labels);
        let packet = format!("packet={}", fx::packet(&content));
        let to = format!("recipient={recipient}");
        let raised = record(&[
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which-way",
            "--subject",
            "text=which way?",
            "--subject",
            "label=which-way",
            "--subject",
            &to,
            "--subject",
            &packet,
            "--basis",
            &basis,
        ]);
        let id = raised["id"].as_str().unwrap().to_string();
        let sid = raised["decision"]["session"]["id"].as_str().unwrap();
        let file = self.root.join(format!("content-{id}"));
        std::fs::write(&file, &content).unwrap();
        let file = file.to_str().unwrap();
        let args = ["decisions", "content", "write", session, &id];
        let wrote = self.ok(&[&args[..], &["--file", file]].concat()).json();
        Ask {
            session: session.to_string(),
            identity: format!("{sid}/{id}"),
            header: wrote["prompt_header"].as_str().unwrap().to_string(),
            id,
        }
    }

    /// Answer `ask` in the session that asked it, in harness session
    /// `harness`, with `rest`.
    fn answer(&self, harness: &str, ask: &Ask, rest: &[&str]) -> Out {
        let args = ["decisions", "answer", &ask.session, &ask.id];
        let args = [&args[..], &["--in", &ask.session], rest].concat();
        self.run_in(&self.asker(), Some(harness), &args)
    }

    /// The owner answers `ask` in the prompt harness session `harness`
    /// showed them.
    fn by_prompt(&self, harness: &str, ask: &Ask) -> Out {
        let lines = fx::lines("accepted");
        fx::install(harness, &fx::render(&lines, harness, &[&ask.header]));
        let prompt = format!("{harness}/{}/1", fx::CALL);
        self.answer(harness, ask, &["--by", OWNER, "--prompt", &prompt])
    }

    /// The owner answers `ask` by typing [`REPLY`] in harness session
    /// `harness`; `digest` is of the reply the command claims.
    fn by_typing(&self, harness: &str, ask: &Ask, digest: &str) -> Out {
        let (_, labels) = fx::shown(&fx::lines("accepted"), 1);
        let asking = format!("Waiting on you: {}. {}?", ask.header, labels.join(" or "));
        let record = [
            turn(harness, 1, "the brief"),
            said(harness, &asking),
            turn(harness, 2, REPLY),
        ];
        let record: Vec<String> = record.iter().map(|l| format!("{l}\n")).collect();
        fx::install(harness, &record.concat());
        let typed = format!("{harness}/P2");
        let rest = ["--by", OWNER, "--typed", &typed, "--digest", digest];
        let rest = [&rest[..], &["--option", &labels[0]]].concat();
        self.answer(harness, ask, &rest)
    }

    /// The owner answers `ask` in `way` in harness session `harness`.
    fn by(&self, way: Way, harness: &str, ask: &Ask) -> Out {
        match way {
            Way::Prompt => self.by_prompt(harness, ask),
            Way::Typed => self.by_typing(harness, ask, &digest(REPLY)),
        }
    }

    /// The anchor of this test's agent session, opened as the start hook
    /// opens it: koto's environment names no agent session.
    fn open_by_hook(&self, source: &str) -> String {
        let harness = format!("--harness-session={}", fx::harness());
        let source = format!("--source={source}");
        let key = "--observed-key=key-1";
        let args = ["session", "anchor", "open", &harness, &source, key];
        let out = self.ok_in(&self.asker(), None, &args);
        let name = out.stdout.lines().find_map(|l| l.strip_prefix("anchor="));
        name.unwrap().to_string()
    }

    /// The log of `session`.
    fn log(&self, session: &str) -> PathBuf {
        let name = koto::session::state_file_name(session);
        self.root.join("sessions").join(session).join(name)
    }

    /// Every file of the koto home and of the sessions.
    fn everything(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut all = BTreeMap::new();
        let mut folders = vec![self.root.join("home"), self.root.join("sessions")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    all.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        all
    }

    /// What `attempt` is refused with. It wrote nothing, and `ask` is still
    /// open.
    fn refused(&self, ask: &Ask, what: &str, attempt: impl FnOnce() -> Out) -> Value {
        let before = self.everything();
        let out = attempt();
        assert_eq!(out.code, 2, "{what}: {}", out.all());
        let after = self.everything();
        let mut names: Vec<_> = before.keys().chain(after.keys()).collect();
        names.retain(|name| before.get(*name) != after.get(*name));
        assert!(names.is_empty(), "{what} wrote {names:?}: {}", out.all());
        assert_eq!(self.history(ask)["open"], true, "{what}");
        out.json()
    }

    fn history(&self, ask: &Ask) -> Value {
        self.ok(&["decisions", "history", &ask.identity]).json()
    }

    /// How many questions wait on the owner.
    fn waiting_on_the_owner(&self) -> usize {
        let open = self.ok(&["decisions", "open", "--person", "owner"]).json();
        open["questions"].as_array().unwrap().len()
    }

    /// The exit code of `koto session needed` for `path` and all it says.
    /// `--owner-ended` leaves out that a session under it still runs.
    fn needed(&self, path: &Path) -> (i32, String) {
        let path = path.to_str().unwrap();
        let args = ["session", "needed", "--owner-ended", path];
        let out = self.run_in(&self.root, None, &args);
        (out.code, out.all())
    }

    /// The identities of the questions `at` finds an answer of the owner's
    /// in effect for.
    fn precedents(&self, at: &str) -> Vec<String> {
        let args = ["decisions", "precedent", "--person", "owner"];
        let found = self.ok(&[&args[..], &["--chain", at]].concat()).json();
        let answers = found["answers"].as_array().unwrap();
        answers
            .iter()
            .map(|a| a["identity"].as_str().unwrap().to_string())
            .collect()
    }
}

/// A turn a person typed, as the harness records it.
fn turn(harness: &str, index: u64, text: &str) -> Value {
    json!({
        "type": "user", "isSidechain": false, "sessionId": harness,
        "promptId": format!("P{index}"), "turnPromptId": format!("P{index}"),
        "turnPosition": {"promptIndex": index, "turnIndex": index},
        "timestamp": fx::now(),
        "message": {"role": "user", "content": text},
        "turnOrigin": "human", "origin": {"kind": "human"}, "promptSource": "typed",
    })
}

/// The agent's message `text`, as the harness records it.
fn said(harness: &str, text: &str) -> Value {
    json!({
        "type": "assistant", "isSidechain": false, "sessionId": harness,
        "timestamp": fx::now(),
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    })
}

fn digest(text: &str) -> String {
    fx::packet(text.as_bytes())
}

/// `out` recorded the owner's answer to `ask` in the session that asked, it
/// reads `verified` there, and the question is open no more.
fn assert_recorded_in_the_asker(env: &Env, ask: &Ask, out: &Out) {
    assert_eq!(out.code, 0, "{}", out.all());
    let answer = out.json();
    let decision = &answer["decision"];
    assert_eq!(decision["session"]["name"], ask.session.as_str());
    assert_eq!(decision["decider"]["kind"], "person");
    let id = answer["id"].as_str().unwrap();
    let shown = env.ok(&["decisions", "show", &ask.session, id]).json();
    assert_eq!(shown["reading"], "verified", "{shown}");
    let history = env.history(ask);
    assert_eq!(history["open"], false, "{history}");
    assert_eq!(history["answer"]["id"], id, "{history}");
    assert_eq!(env.waiting_on_the_owner(), 0);
}

/// `refusal` is, word for word, the one for an answer the asking session
/// can't take. Other programs read its code and field.
fn assert_not_for_the_asker(refusal: &Value, what: &str) {
    let expected = json!({
        "code": "invalid_decision",
        "command": "decisions answer",
        "error": REFUSAL,
        "field": "in",
    });
    assert_eq!(refusal, &expected, "{what}");
}

/// Either way of answering from another agent session is refused, with what
/// to do instead. Other programs read the code and field.
fn assert_refused_from_another_session(env: &Env, ask: &Ask) {
    let other = fx::other_harness();
    for (way, field, evidence) in [
        (Way::Prompt, "prompt", format!("{other}/{}/1", fx::CALL)),
        (Way::Typed, "typed", format!("{other}/P2")),
    ] {
        let refusal = env.refused(ask, field, || env.by(way, &other, ask));
        let what = match way {
            Way::Prompt => "question-prompt",
            Way::Typed => "typed-turn",
        };
        let expected = json!({
            "code": "prompt_unverified",
            "command": "decisions answer",
            "error": format!(
                "the {what} evidence {evidence} is from an agent session that '{}' wasn't opened \
                 for, so the answer can't be recorded there: record it with `--in` naming that \
                 agent session's own anchor",
                ask.session
            ),
            "field": field,
        });
        assert_eq!(refusal, expected);
    }
}

#[test]
fn a_prompt_answer_in_the_asking_anchor_is_recorded_and_closes_the_question() {
    let env = Env::new();
    let ask = env.raise(&env.anchor(None), OWNER);
    assert_eq!(env.waiting_on_the_owner(), 1);
    let out = env.by_prompt(&fx::harness(), &ask);
    assert_recorded_in_the_asker(&env, &ask, &out);
}

#[test]
fn a_typed_answer_in_the_asking_anchor_is_recorded_and_closes_the_question() {
    let env = Env::new();
    let ask = env.raise(&env.anchor(None), OWNER);
    assert_eq!(env.waiting_on_the_owner(), 1);
    let out = env.by_typing(&fx::harness(), &ask, &digest(REPLY));
    assert_recorded_in_the_asker(&env, &ask, &out);
}

#[test]
fn a_persons_answer_there_without_evidence_that_passes_writes_nothing() {
    let env = Env::new();
    let ask = env.raise(&env.anchor(None), OWNER);
    let me = fx::harness();

    let refusal = env.refused(&ask, "no evidence", || {
        env.answer(&me, &ask, &["--by", OWNER, "--text", "yes"])
    });
    assert_eq!(refusal["code"], "invalid_decision", "{refusal}");
    assert_ne!(refusal["field"], "in", "{refusal}");

    let refusal = env.refused(&ask, "a prompt that showed other options", || {
        let lines = fx::lines("denied");
        fx::install(&me, &fx::render(&lines, &me, &[&ask.header]));
        let prompt = format!("{me}/{}/1", fx::CALL);
        env.answer(&me, &ask, &["--by", OWNER, "--prompt", &prompt])
    });
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("'options' check"), "{error}");

    let refusal = env.refused(&ask, "a reply with another digest", || {
        env.by_typing(&me, &ask, &digest("something else"))
    });
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("'digest' check"), "{error}");
}

#[test]
fn evidence_from_an_agent_session_the_anchor_wasnt_opened_for_is_refused() {
    let env = Env::new();
    let ask = env.raise(&env.anchor(None), OWNER);
    assert_refused_from_another_session(&env, &ask);
}

/// The anchor is opened as the start hook does it, with no agent session in
/// koto's environment.
#[test]
fn evidence_from_another_agent_session_is_refused_in_an_anchor_the_hook_opened() {
    let env = Env::new();
    let ask = env.raise(&env.open_by_hook("startup"), OWNER);
    assert_refused_from_another_session(&env, &ask);
}

#[test]
fn an_answer_is_recorded_after_a_compaction_and_after_a_resume_in_the_same_anchor() {
    for source in ["compact", "resume"] {
        for way in WAYS {
            let env = Env::new();
            let anchor = env.open_by_hook("startup");
            let ask = env.raise(&anchor, OWNER);
            assert_eq!(env.open_by_hook(source), anchor);
            let out = env.by(way, &fx::harness(), &ask);
            assert_recorded_in_the_asker(&env, &ask, &out);
        }
    }
}

#[test]
fn an_answer_is_recorded_in_the_anchor_a_resume_opened_after_the_first_was_closed() {
    for way in WAYS {
        let env = Env::new();
        let first = env.open_by_hook("startup");
        let harness = format!("--harness-session={}", fx::harness());
        env.ok(&["session", "anchor", "close", &harness, "--key=key-1"]);
        let second = env.open_by_hook("resume");
        assert_eq!(second, format!("{first}-s2"));
        let ask = env.raise(&second, OWNER);
        let out = env.by(way, &fx::harness(), &ask);
        assert_recorded_in_the_asker(&env, &ask, &out);
    }
}

/// The anchor stays its own conversation's, whoever else writes there.
#[test]
fn a_context_key_from_another_agent_session_changes_nothing() {
    for way in WAYS {
        let env = Env::new();
        let ask = env.raise(&env.open_by_hook("startup"), OWNER);
        let note = env.root.join("note");
        std::fs::write(&note, "note").unwrap();
        let args = ["context", "add", &ask.session, "note", "--from-file"];
        let args = [&args[..], &[note.to_str().unwrap()]].concat();
        env.ok_in(&env.lead(), Some(&fx::other_harness()), &args);

        assert_refused_from_another_session(&env, &ask);
        let out = env.by(way, &fx::harness(), &ask);
        assert_recorded_in_the_asker(&env, &ask, &out);
    }
}

/// A question in an anchor whose log has `opened` made of the line that says
/// whose the anchor is.
fn asked_with_the_line(opened: impl Fn(&str) -> String) -> (Env, Ask) {
    let env = Env::new();
    let ask = env.raise(&env.open_by_hook("startup"), OWNER);
    let log = env.log(&ask.session);
    let whole = std::fs::read_to_string(&log).unwrap();
    let mut lines = whole.lines();
    let line = lines.find(|l| l.contains("anchor_started")).unwrap();
    std::fs::write(&log, whole.replace(line, &opened(line))).unwrap();
    (env, ask)
}

/// A line whose write was cut off.
const CUT: &str = "{\"seq\":";

#[test]
fn an_answer_is_refused_when_the_anchors_log_doesnt_say_whose_it_is() {
    assert_doesnt_say("it names nobody", |line| line.replace(&fx::harness(), ""));
    assert_doesnt_say("the line is cut", |line| line[..line.len() / 2].to_string());
    assert_doesnt_say("a cut line beside another's", |line| {
        let other = line.replace(&fx::harness(), &fx::other_harness());
        assert_ne!(other, line);
        format!("{other}\n{CUT}")
    });
}

/// Neither way of answering is taken in an anchor whose log has `opened`
/// made of the line that says whose the anchor is.
fn assert_doesnt_say(what: &str, opened: impl Fn(&str) -> String) {
    for way in WAYS {
        let (env, ask) = asked_with_the_line(&opened);
        let refusal = env.refused(&ask, what, || env.by(way, &fx::harness(), &ask));
        let error = format!(
            "koto can't tell from the log of '{}' which agent sessions it was opened for, so it \
             can't confirm that the answer was given there",
            ask.session
        );
        let expected = json!({
            "code": "agent_session_unknown",
            "command": "decisions answer",
            "error": error,
            "field": "in",
        });
        assert_eq!(refusal, expected, "{what}, {way:?}");
    }
}

#[test]
fn an_answer_is_recorded_after_a_write_to_the_anchors_log_was_cut_off() {
    for way in WAYS {
        let env = Env::new();
        let ask = env.raise(&env.open_by_hook("startup"), OWNER);
        let log = env.log(&ask.session);
        let whole = std::fs::read_to_string(&log).unwrap();
        std::fs::write(&log, whole + CUT).unwrap();
        let out = env.by(way, &fx::harness(), &ask);
        assert_recorded_in_the_asker(&env, &ask, &out);
    }
}

#[test]
fn a_sessions_answer_in_the_asking_session_is_refused_and_writes_nothing() {
    let env = Env::new();
    env.workflow("lead", &env.lead());
    env.workflow("asker", &env.asker());
    for asker in [env.anchor(Some("lead")), "asker".to_string()] {
        for recipient in [OWNER, "session:lead"] {
            let ask = env.raise(&asker, recipient);
            let what = format!("{asker}, waiting on {recipient}");
            let refusal = env.refused(&ask, &what, || {
                let rest = ["--by", "session", "--text", "yes"];
                env.answer(&fx::harness(), &ask, &rest)
            });
            assert_not_for_the_asker(&refusal, &what);
        }
    }
}

/// Evidence that passes for an anchor changes nothing for a workflow
/// session.
#[test]
fn a_persons_answer_in_the_asking_workflow_session_is_refused_and_writes_nothing() {
    let env = Env::new();
    env.workflow("asker", &env.asker());
    let ask = env.raise("asker", OWNER);
    let me = fx::harness();
    let refusal = env.refused(&ask, "a prompt", || env.by_prompt(&me, &ask));
    assert_not_for_the_asker(&refusal, "a prompt");
    let refusal = env.refused(&ask, "a typed reply", || {
        env.by_typing(&me, &ask, &digest(REPLY))
    });
    assert_not_for_the_asker(&refusal, "a typed reply");
}

#[test]
fn needed_releases_the_asking_anchors_folder_once_it_holds_the_answer() {
    let env = Env::new();
    let ask = env.raise(&env.anchor(None), OWNER);
    let (code, said) = env.needed(&env.asker());
    assert_eq!(code, 1, "{said}");
    assert!(said.contains(&ask.identity), "{said}");

    let out = env.by_prompt(&fx::harness(), &ask);
    assert_eq!(out.code, 0, "{}", out.all());
    let (code, said) = env.needed(&env.asker());
    assert_eq!(code, 0, "{said}");
}

/// The asking session's folder is deleted and koto's record of it stays, as
/// a workspace that cleans up after a session leaves it. Its responsible
/// session holds a copy of the question.
#[test]
fn needed_doesnt_keep_the_responsible_sessions_folder_for_an_answered_question() {
    for answered in [false, true] {
        let env = Env::new();
        env.workflow("lead", &env.lead());
        let ask = env.raise(&env.anchor(Some("lead")), OWNER);
        if answered {
            let out = env.by_prompt(&fx::harness(), &ask);
            assert_eq!(out.code, 0, "{}", out.all());
        }
        std::fs::remove_dir_all(env.asker()).unwrap();
        assert!(env.root.join("sessions").join(&ask.session).exists());

        let (code, said) = env.needed(&env.lead());
        assert_eq!(code, i32::from(!answered), "{said}");
        assert_eq!(said.contains(&ask.identity), !answered, "{said}");
    }
}

#[test]
fn cleanup_keeps_the_asking_anchor_until_forced_and_a_surviving_copy_doesnt_stand() {
    let env = Env::new();
    env.workflow("lead", &env.lead());
    let ask = env.raise(&env.anchor(Some("lead")), OWNER);
    let out = env.by_prompt(&fx::harness(), &ask);
    assert_eq!(out.code, 0, "{}", out.all());
    let answer = out.json()["id"].as_str().unwrap().to_string();
    assert_eq!(env.precedents("lead"), [ask.identity.as_str()]);

    let before = env.everything();
    let out = env.run_in(&env.root, None, &["session", "cleanup", &ask.session]);
    assert_eq!(out.code, 2, "{}", out.all());
    let refusal = &out.json()["error"];
    assert_eq!(refusal["code"], "holds_question", "{refusal}");
    let sid = ask.identity.split('/').next().unwrap();
    let holds = format!(
        "it holds the person's answer {sid}/{answer} to its own question {}",
        ask.identity
    );
    let message = refusal["message"].as_str().unwrap();
    assert!(message.contains(&holds), "{message}");
    assert_eq!(env.everything(), before);

    let session = env.root.join("sessions").join(&ask.session);
    let kept: Vec<_> = env
        .everything()
        .into_iter()
        .filter(|(path, _)| path.starts_with(&session))
        // The copy lacks the question itself.
        .filter(|(path, _)| {
            let name = path.file_name().unwrap().to_str().unwrap();
            !(path.parent().unwrap().ends_with("koto/decisions") && name == ask.id)
        })
        .collect();
    env.ok(&["session", "cleanup", &ask.session, "--force"]);
    assert!(!session.exists());
    // The responsible session's own copy.
    assert_eq!(env.precedents("lead"), [""; 0]);

    // A copy of the session's folder, put back without the question.
    for (path, bytes) in kept {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let shown = env.ok(&["decisions", "show", &ask.session, &answer]).json();
    assert_eq!(shown["reading"], "verified", "{shown}");
    assert_eq!(env.precedents("lead"), [""; 0]);
}

/// Other programs search `koto decisions answer --help` for this phrase to
/// learn whether the koto they found takes such an answer. It stays as it
/// is, on one line.
#[test]
fn the_in_help_says_when_it_may_name_the_asking_session() {
    let env = Env::new();
    let help = env.ok(&["decisions", "answer", "--help"]).stdout;
    let phrase = "may name the asking session when it is an anchor";
    let line = help.lines().find(|l| l.contains(phrase));
    let line = line.unwrap_or_else(|| panic!("no line says '{phrase}':\n{help}"));
    assert!(line.contains("a person's answer"), "{line}");
}
