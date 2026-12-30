//! A person's answer is recorded in the koto home where the asking session
//! runs, and refused in every other one, whichever way the person gave it.
//!
//! Every test runs scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`. Homes made with [`Host::beside`] work on the same
//! sessions. `KOTO_TEST_SYSTEM_ID`, which only a debug build reads, stands in
//! for the operating system's identifier. A home whose id file is damaged
//! writes its steps with no id, as an older koto does.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/prompt_fixture.rs"]
mod prompt_fixture;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use fake_s3::FakeS3;
use fleet_home::{Home, Out, BUCKET};
use koto::session::owed;
use prompt_fixture as fx;
use serde_json::{json, Value};

const WORK: &str = r#"---
name: answer-place
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: middle
        when:
          choice: go
      - target: start
        when:
          choice: stay
  middle:
    accepts:
      choice:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          choice: go
  done:
    terminal: true
---

## start

Start here.

## middle

Go on.

## done

Done.
"#;

const RAISER: &str = "raiser";
const OWNER: &str = "person:owner";

/// What a failed command says on stderr when its session owes a push.
const OWES: &str = "still owes its bucket a push";

/// How a person gives an answer.
#[derive(Debug, Clone, Copy)]
enum Way {
    Prompt,
    Typed,
    /// A reply the program hosting an unattended session states they sent.
    Stated,
    Program,
}

const WAYS: [Way; 3] = [Way::Prompt, Way::Typed, Way::Program];

/// An open question of `session`'s.
struct Ask {
    session: String,
    id: String,
    header: String,
}

impl Ask {
    /// The same question, asked for in the session that took it over.
    fn in_session(&self, session: &str) -> Ask {
        Ask {
            session: session.to_string(),
            id: self.id.clone(),
            header: self.header.clone(),
        }
    }
}

/// One koto home on a machine of its own.
struct Host {
    home: Home,
    system: String,
    /// Whether its commands keep their sessions in a local store.
    local: bool,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str) -> Self {
        let home = Home::new(s3, machine);
        // Without it koto derives one from the hostname, which is the same
        // for all homes here.
        let config = fleet_home::mk(home.home.join(".koto")).join("config.toml");
        std::fs::write(config, format!("[machine]\nid = \"id-of-{machine}\"\n")).unwrap();
        Host {
            home,
            system: format!("system of {machine}"),
            local: false,
        }
    }

    /// Another home on another machine that works on the same sessions.
    fn beside(&self, s3: &FakeS3, machine: &str) -> Self {
        let mut other = Host::new(s3, machine);
        other.home.ws = self.home.ws.clone();
        // The session names its compiled template by path.
        other.home.cache = self.home.cache.clone();
        other
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let mut all = vec![("KOTO_TEST_SYSTEM_ID", self.system.as_str())];
        if self.local {
            all.push(("KOTO_SESSION_BACKEND", "local"));
        }
        all.extend_from_slice(env);
        self.home.run_env(&all, args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let out = self.run_env(&[], args);
        let said = format!("{args:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(0), "{said}");
        out
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.home.ws.join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    }

    /// The session the answers given here with `--in` are recorded in.
    fn answerer(&self) -> String {
        format!("in-{}", self.home.machine)
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", &self.write("work.md", WORK)]);
    }

    /// Carry `session` on here.
    fn next(&self, session: &str, choice: &str) {
        let data = json!({ "choice": choice }).to_string();
        self.ok(&["next", session, "--with-data", &data]);
    }

    /// Take over the store's copy of `session`. It adds no step, and makes
    /// this home the one that wrote to the session last.
    fn take(&self, session: &str) {
        self.ok(&["session", "resolve", session, "--keep", "remote"]);
    }

    /// Replace `session` from here, which reads the store's copy.
    fn replace(&self, s3: &FakeS3, session: &str, flags: &[&str]) {
        // A replace needs a version floor in effect; this build lowers the one
        // it asks for.
        let floor = "koto-floor.v1.0.1.0";
        s3.put(floor, b"{}");
        s3.set_last_modified(floor, SystemTime::now() - Duration::from_secs(3600));
        let low = [("KOTO_TEST_REPLACE_FLOOR", "0.1.0")];
        let args = [&["session", "replace", session][..], flags].concat();
        let out = self.run_env(&low, &args);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }

    /// Start or resume the agent session `harness` here; its anchor.
    fn open_anchor(&self, harness: &str, source: &str) -> String {
        let harness = format!("--harness-session={harness}");
        let source = format!("--source={source}");
        let out = self.ok(&["session", "anchor", "open", &harness, &source]);
        let name = out.stdout.lines().find_map(|l| l.strip_prefix("anchor="));
        name.unwrap().to_string()
    }

    fn add_key(&self, session: &str, key: &str) {
        let file = self.write(key, "note");
        self.ok(&["context", "add", session, key, "--from-file", &file]);
    }

    fn id_file(&self) -> PathBuf {
        self.home.home.join(".koto/home-id.json")
    }

    /// Steps taken here from now on carry no id, until the file is gone.
    fn damage_id(&self) {
        std::fs::write(self.id_file(), "{").unwrap();
    }

    fn raise(&self, way: Way) -> Ask {
        self.raise_in(RAISER, way)
    }

    /// Raise one question to the owner in `session` that `way` can answer.
    fn raise_in(&self, session: &str, way: Way) -> Ask {
        static N: AtomicU32 = AtomicU32::new(0);
        let question = format!("question-{}", N.fetch_add(1, Ordering::Relaxed));
        let basis = self.undecided(session, &question);
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let label = format!("label={question}");
        let to = format!("recipient={OWNER}");
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--by",
            "session",
            "--basis",
            &basis,
        ];
        for subject in [&q, &text, &label, &to] {
            args.extend(["--subject", subject]);
        }
        let (shown, labels) = fx::shown(&fx::lines("accepted"), 1);
        let content = fx::content(&shown, &labels);
        let packet = format!("packet={}", fx::packet(&content));
        let need = json!({
            "need_kind": "ask", "context": "c", "problem": "p",
            "options": [
                {"label": "yes", "meaning": "confirmed", "reason": "r"},
                {"label": "no", "meaning": "declined", "reason": "r"},
            ],
        });
        let need = self.write("need.json", &need.to_string());
        match way {
            Way::Program => args.extend(["--need-file", &need]),
            Way::Prompt | Way::Typed | Way::Stated => args.extend(["--subject", &packet]),
        }
        let raised = self.ok(&args).json();
        let id = raised["id"].as_str().unwrap().to_string();
        let mut ask = Ask {
            session: session.to_string(),
            id,
            header: String::new(),
        };
        if !matches!(way, Way::Program) {
            let file = self.write("content.json", std::str::from_utf8(&content).unwrap());
            let args = ["decisions", "content", "write", session, &ask.id];
            let wrote = self.ok(&[&args[..], &["--file", &file]].concat()).json();
            ask.header = wrote["prompt_header"].as_str().unwrap().to_string();
        }
        ask
    }

    /// The undecided attempt a question to a person cites.
    fn undecided(&self, session: &str, what: &str) -> String {
        let what = format!("what=could not decide {what}");
        let args = [
            "decisions",
            "record",
            session,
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
        let attempt = self.ok(&args).json();
        format!("{session}:{}", attempt["id"].as_str().unwrap())
    }

    /// The owner answers `ask` here in `way`, with koto's own `flags`.
    fn answer_with(&self, ask: &Ask, way: Way, flags: &[&str]) -> Out {
        self.answer_in(&self.answerer(), ask, way, flags)
    }

    /// [`Host::answer_with`], given in the session `answerer`.
    fn answer_in(&self, answerer: &str, ask: &Ask, way: Way, flags: &[&str]) -> Out {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        // Each answer has a harness session of its own, but for one given in
        // the anchor that asked, which is that harness session's.
        let harness = if answerer == ask.session {
            fx::harness()
        } else {
            format!("{}-{n}", fx::harness())
        };
        let lines = fx::lines("accepted");
        let (_, labels) = fx::shown(&lines, 1);
        let reply = format!("{}, please", labels[0]);
        let digest = fx::packet(reply.as_bytes());
        let (prompt, typed) = (format!("{harness}/{}/1", fx::CALL), format!("{harness}/P2"));
        let mut args = flags.to_vec();
        args.extend(["decisions", "answer", &ask.session, &ask.id, "--by", OWNER]);
        match way {
            Way::Program => args.extend(["--program", "owner-app", "--option", "yes"]),
            Way::Prompt => {
                fx::install(&harness, &fx::render(&lines, &harness, &[&ask.header]));
                args.extend(["--in", answerer, "--prompt", &prompt]);
            }
            Way::Typed | Way::Stated => {
                let asking = format!(
                    "Waiting on you: {}. {} or {}?",
                    ask.header, labels[0], labels[1]
                );
                let mut record = [
                    turn(&harness, 1, "the brief"),
                    said(&harness, &asking),
                    turn(&harness, 2, &reply),
                ];
                if matches!(way, Way::Stated) {
                    record[2]["promptSource"] = json!("sdk");
                }
                let record: Vec<String> = record.iter().map(|l| format!("{l}\n")).collect();
                fx::install(&harness, &record.concat());
                args.extend(["--in", answerer, "--typed", &typed, "--digest", &digest]);
                args.extend(["--option", &labels[0]]);
            }
        }
        match way {
            Way::Program => self.run_env(&[], &args),
            Way::Prompt | Way::Typed => {
                self.run_env(&[("CLAUDE_CODE_SESSION_ID", &harness)], &args)
            }
            Way::Stated => {
                let session = ("CLAUDE_CODE_SESSION_ID", harness.as_str());
                self.run_env(&[session, ("CLAUDE_CODE_SESSION_ATTENDED", "0")], &args)
            }
        }
    }

    fn records(&self, ask: &Ask, way: Way) {
        let out = self.answer_with(ask, way, &[]);
        let said = format!("{way:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(0), "{said}");
        assert_eq!(out.json()["decision"]["decider"]["kind"], "person");
    }

    /// The answer is refused, and nothing changes here or in the store. The
    /// refusal says nothing of a push the session may owe.
    fn refuses(&self, s3: &FakeS3, ask: &Ask, way: Way, flags: &[&str]) -> (Option<i32>, Value) {
        self.refuses_with(s3, way, flags, || self.answer_with(ask, way, flags))
    }

    /// [`Host::refuses`], for an answer given in the session that asked.
    fn refuses_in_the_asker(&self, s3: &FakeS3, ask: &Ask, way: Way) -> (Option<i32>, Value) {
        self.refuses_with(s3, way, &[], || self.answer_in(&ask.session, ask, way, &[]))
    }

    fn refuses_with(
        &self,
        s3: &FakeS3,
        way: Way,
        flags: &[&str],
        answer: impl FnOnce() -> Out,
    ) -> (Option<i32>, Value) {
        let before = self.everything(s3);
        let out = answer();
        assert_ne!(out.code, Some(0), "{way:?} {flags:?}: {}", out.stdout);
        let after = self.everything(s3);
        let mut names: Vec<_> = before.keys().chain(after.keys()).collect();
        names.retain(|name| before.get(*name) != after.get(*name));
        assert!(names.is_empty(), "{way:?} wrote {names:?}: {}", out.stdout);
        let refusal = out.json();
        assert!(refusal.get("applied").is_none(), "{way:?}: {refusal}");
        assert!(!out.stderr.contains(OWES), "{way:?}: {}", out.stderr);
        (out.code, refusal)
    }

    /// Every way is refused because `session` runs elsewhere, on `machine`.
    fn runs_elsewhere(&self, s3: &FakeS3, asks: &[Ask], session: &str, machine: Value) {
        for (ask, way) in asks.iter().zip(WAYS) {
            let (code, refusal) = self.refuses(s3, ask, way, &[]);
            assert_eq!(refusal["code"], "session_elsewhere", "{way:?}: {refusal}");
            assert_eq!(code, Some(2), "{refusal}");
            assert_eq!(refusal["session"], session, "{refusal}");
            assert_eq!(refusal["machine"], machine, "{refusal}");
        }
    }

    /// Every way is refused because of `reason`; the message of the last.
    fn cant_tell(&self, s3: &FakeS3, asks: &[Ask], reason: &str) -> String {
        self.cant_tell_of(s3, asks, RAISER, reason)
    }

    /// [`Host::cant_tell`], for the session `name` that took the place of the
    /// one the question was raised in.
    fn cant_tell_of(&self, s3: &FakeS3, asks: &[Ask], name: &str, reason: &str) -> String {
        let mut message = String::new();
        for (ask, way) in asks.iter().zip(WAYS) {
            let (code, refusal) = self.refuses(s3, ask, way, &[]);
            let what = format!("{way:?}: {refusal}");
            assert_eq!(refusal["code"], "session_place_unread", "{what}");
            assert_eq!(code, Some(3), "{what}");
            assert_eq!(refusal["session"], name, "{what}");
            assert_eq!(refusal["reason"], reason, "{what}");
            let said = refusal["error"].as_str().unwrap();
            assert!(message.is_empty() || message == said, "{what}");
            message = said.to_string();
        }
        message
    }

    /// Every object of the store and every file of this home's sessions.
    fn everything(&self, s3: &FakeS3) -> BTreeMap<String, Vec<u8>> {
        let mut all: BTreeMap<String, Vec<u8>> = s3
            .keys()
            .into_iter()
            .map(|key| (format!("store: {key}"), s3.object(&key).unwrap()))
            .collect();
        let mut folders = vec![self.home.home.join(".koto/sessions")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    all.insert(path.display().to_string(), bytes);
                }
            }
        }
        all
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

/// [`RAISER`] runs on `a` with a question open for each way of answering, and
/// `b` works on the same sessions with a copy of it.
struct Scene {
    _records: fx::Records,
    s3: FakeS3,
    a: Host,
    b: Host,
    asks: Vec<Ask>,
}

fn scene() -> Scene {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    scene_of(s3, a, b)
}

/// [`scene`] with no id on the steps taken so far, and none yet in either
/// home. The session's own machine wrote to it last.
fn scene_without_ids() -> Scene {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    for host in [&a, &b] {
        host.damage_id();
    }
    let scene = scene_of(s3, a, b);
    scene.a.take(RAISER);
    for host in [&scene.a, &scene.b] {
        std::fs::remove_file(host.id_file()).unwrap();
    }
    scene
}

fn scene_of(s3: FakeS3, a: Host, b: Host) -> Scene {
    a.init(RAISER);
    a.init(&a.answerer());
    b.init(&b.answerer());
    let asks = WAYS.map(|way| a.raise(way)).into();
    b.take(RAISER);
    Scene {
        _records: fx::Records::new(),
        s3,
        a,
        b,
        asks,
    }
}

impl Scene {
    fn record_all(&self, host: &Host) {
        for (ask, way) in self.asks.iter().zip(WAYS) {
            host.records(ask, way);
        }
    }

    /// The key of `file` of [`RAISER`] in the store.
    fn key(&self, file: &str) -> String {
        let prefix = fleet_home::workspace_prefix(&self.a.home.ws);
        format!("{prefix}/{RAISER}/{file}")
    }
}

/// Each way is refused in a home where the session doesn't run, and recorded
/// where it does, before and after another home carries it on.
#[test]
fn an_answer_is_recorded_only_where_the_session_runs() {
    let s = scene();
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("a"));
    s.a.records(&s.asks[0], Way::Prompt);

    s.b.next(RAISER, "stay");
    // The first question is closed by now, and its place still comes first.
    s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
    s.b.records(&s.asks[1], Way::Typed);
    s.b.records(&s.asks[2], Way::Program);
}

/// The place is asked before the reply is looked at, so a host's statement
/// moves nothing.
#[test]
fn a_reply_a_host_states_is_refused_away_from_the_session_too() {
    let s = scene();
    let ask = &s.asks[1];
    let (code, refusal) = s.b.refuses(&s.s3, ask, Way::Stated, &[]);
    assert_eq!(refusal["code"], "session_elsewhere", "{refusal}");
    assert_eq!(code, Some(2), "{refusal}");
    assert_eq!(refusal["machine"], json!("a"), "{refusal}");
    s.a.records(ask, Way::Stated);
}

/// A rewind carries a session on as a tick does; an import does too, in its
/// new workspace. Both hold before and after the next tick there.
#[test]
fn a_rewind_and_an_import_move_the_session() {
    let s = scene();
    s.a.take(RAISER);
    s.a.next(RAISER, "go");
    s.b.take(RAISER);
    s.b.ok(&["rewind", RAISER]);
    s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
    s.b.records(&s.asks[0], Way::Prompt);
    s.b.next(RAISER, "stay");
    s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
    s.b.records(&s.asks[1], Way::Typed);

    let mut c = s.a.beside(&s.s3, "c");
    let from = c.home.ws.clone();
    c.home.ws = fleet_home::mk(c.home.home.join("ws-import"));
    let from = from.to_str().unwrap();
    c.ok(&["session", "import", RAISER, "--from", from]);
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("c"));
    c.records(&s.asks[2], Way::Program);
    let later = c.raise(Way::Program);
    c.next(RAISER, "stay");
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("c"));
    c.records(&later, Way::Program);
}

/// What the refusal says when a step here may only have to be sent.
const FLUSH: &str = "run `koto session flush raiser` here";

/// [`scene`], ready for `way`: a rewind needs a step to go back over.
fn scene_before(way: &str) -> Scene {
    let s = scene();
    if way == "rewind" {
        s.a.take(RAISER);
        s.a.next(RAISER, "go");
    }
    s
}

/// `host` carries [`RAISER`] on by a tick or a rewind, with koto's own
/// `flags`.
fn carry_on(host: &Host, way: &str, flags: &[&str]) {
    let step: &[&str] = match way {
        "tick" => &["next", RAISER, "--with-data", r#"{"choice":"stay"}"#],
        _ => &["rewind", RAISER],
    };
    host.ok(&[flags, step].concat());
}

/// A move by a step without an id: the store's version record names the new
/// home's machine and the log the old one's, so neither home can tell. One
/// tick with an id settles it. After an import both signs name the new home.
#[test]
fn a_move_without_an_id_is_open_until_the_next_step_with_one() {
    for way in ["tick", "rewind"] {
        let s = scene_before(way);
        s.b.take(RAISER);
        s.b.damage_id();
        carry_on(&s.b, way, &[]);
        s.a.cant_tell(&s.s3, &s.asks, "unreadable");
        s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        std::fs::remove_file(s.b.id_file()).unwrap();
        s.b.next(RAISER, "stay");
        s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
        s.record_all(&s.b);
    }

    let s = scene();
    let mut c = s.a.beside(&s.s3, "c");
    let from = c.home.ws.clone();
    c.home.ws = fleet_home::mk(c.home.home.join("ws-import"));
    c.damage_id();
    c.init(&c.answerer());
    c.ok(&[
        "session",
        "import",
        RAISER,
        "--from",
        from.to_str().unwrap(),
    ]);
    s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, Value::Null);
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, Value::Null);
    s.record_all(&c);
}

/// Until the new home's step is in the store, the old home can't know of it:
/// both record an answer, as the guide says. Once it's there, the old one
/// refuses.
#[test]
fn a_move_the_store_doesnt_have_yet_leaves_both_homes_recording() {
    for way in ["tick", "rewind"] {
        let s = scene_before(way);
        s.b.take(RAISER);
        // No step, so the session still runs on `a`.
        s.b.add_key(RAISER, "note.txt");
        carry_on(&s.b, way, &["--offline"]);
        s.a.records(&s.asks[0], Way::Prompt);
        s.b.records(&s.asks[1], Way::Typed);
        s.b.ok(&["session", "flush", RAISER]);
        s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
        s.b.records(&s.asks[2], Way::Program);
    }
}

/// Taking over the store's copy leaves no record here of what was synced. A
/// step taken offline right after that could stand on either copy, so the new
/// home waits until the step is in the store.
#[test]
fn an_offline_step_after_a_takeover_waits_for_the_store() {
    for way in ["tick", "rewind"] {
        let s = scene_before(way);
        s.b.take(RAISER);
        carry_on(&s.b, way, &["--offline"]);
        s.a.records(&s.asks[0], Way::Prompt);
        let said = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        assert!(said.contains(FLUSH), "{said}");
        s.b.ok(&["session", "flush", RAISER]);
        s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
        s.b.records(&s.asks[1], Way::Typed);
        s.b.records(&s.asks[2], Way::Program);
    }
}

/// A push that another command still owes doesn't take the place of a refusal
/// and adds nothing to it, whether that command still runs or not. Another
/// command that fails here afterwards does tell of the push. It comes last
/// because it compares the two logs, and then koto can tell the place.
#[test]
fn a_push_another_command_owes_doesnt_change_a_refusal() {
    for (elsewhere, running) in [(true, true), (true, false), (false, true), (false, false)] {
        let s = scene();
        if elsewhere {
            s.s3.fail_writes(403);
            let file = s.b.write("note.txt", "from b");
            let add = ["context", "add", RAISER, "note.txt", "--from-file", &file];
            let out = s.b.run_env(&[], &add);
            assert_eq!(out.code, Some(3), "{}", out.stdout);
            assert_eq!(out.json()["code"], "push_owed", "{}", out.stdout);
        } else {
            s.b.take(RAISER);
            carry_on(&s.b, "tick", &["--offline"]);
            s.s3.fail_writes(403);
        }
        let folder = s.b.home.home.join(".koto/sessions").join(RAISER);
        let _writer = running.then(|| {
            let (hold, _) = owed::hold_writer(&folder).unwrap();
            hold.share();
            hold
        });
        if elsewhere {
            s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("a"));
        } else {
            s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        }

        let wrong = json!({ "choice": "neither" }).to_string();
        let other = s.b.run_env(&[], &["next", RAISER, "--with-data", &wrong]);
        let said = format!("{}\n{}", other.stdout, other.stderr);
        if running {
            assert!(other.stderr.contains(OWES), "{said}");
        } else {
            assert_eq!(other.code, Some(3), "{said}");
            assert_eq!(other.json()["code"], "push_owed", "{said}");
            assert_eq!(other.json()["applied"], false, "{said}");
        }
    }
}

/// The same refusal comes when both homes carried the session on. The flush
/// it names is refused then, and leaves the store and the other home alone.
#[test]
fn the_flush_a_refusal_names_overwrites_nothing() {
    let s = scene();
    s.b.take(RAISER);
    carry_on(&s.b, "tick", &["--offline"]);
    s.a.take(RAISER);
    s.a.next(RAISER, "stay");
    let said = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(said.contains(FLUSH), "{said}");
    let before = s.a.everything(&s.s3);
    let out = s.b.run_env(&[], &["session", "flush", RAISER]);
    assert_eq!(out.code, Some(3), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.json()["code"], "session_conflict", "{}", out.stdout);
    assert!(before == s.a.everything(&s.s3));
    s.record_all(&s.a);
}

/// A flush sends unsent context files too, and one could replace a newer one
/// in the store. So it isn't named while one waits here, whether or not the
/// other home carried the session on.
#[test]
fn a_refusal_names_no_flush_while_a_context_file_is_unsent() {
    for both in [false, true] {
        let s = scene();
        s.b.take(RAISER);
        carry_on(&s.b, "tick", &["--offline"]);
        let file = s.b.write("note.txt", "from b");
        let add = ["context", "add", RAISER, "note.txt", "--from-file", &file];
        s.b.ok(&[&["--offline"][..], &add].concat());
        if both {
            s.a.take(RAISER);
            s.a.next(RAISER, "stay");
        }
        let said = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        assert!(!said.contains("session flush"), "{said}");
    }
}

/// The session runs on `b`, which sent its last step or, unless `sent`, didn't.
/// Then `a` removes it and makes the name anew.
fn made_anew(sent: bool) -> Scene {
    let s = scene();
    s.b.next(RAISER, "stay");
    if !sent {
        carry_on(&s.b, "tick", &["--offline"]);
    }
    s.a.take(RAISER);
    s.a.ok(&["session", "cleanup", RAISER, "--force"]);
    s.a.init(RAISER);
    s.a.next(RAISER, "stay");
    s
}

/// The store can hold another session of the name by now, whose log a flush
/// would replace, and so would each way the guide has for two copies of one
/// session. So the refusal says what koto found and names no command, whether
/// or not a context file waits here too.
#[test]
fn a_refusal_names_no_command_when_the_store_has_another_session_of_the_name() {
    for file_waits in [false, true] {
        let s = made_anew(false);
        if file_waits {
            let file = s.b.write("note.txt", "from b");
            let add = ["context", "add", RAISER, "note.txt", "--from-file", &file];
            s.b.ok(&[&["--offline"][..], &add].concat());
        }
        let said = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        assert!(!said.contains("`koto "), "{said}");
        assert!(said.contains("the store holds another session"), "{said}");
        let warns = "Run no command that writes to 'raiser' from this machine";
        assert!(said.ends_with(warns), "{said}");
        assert!(!said.contains("CLI guide"), "{said}");
    }
}

/// The same with every step sent: where the new session runs says nothing of
/// the old one, whose question isn't there.
#[test]
fn another_session_of_the_name_doesnt_answer_for_the_one_here() {
    let s = made_anew(true);
    let said = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(said.contains("the store holds another session"), "{said}");
    assert!(!said.contains("`koto "), "{said}");
    for (ask, way) in s.asks.iter().zip(WAYS) {
        let refusal = s.a.answer_with(ask, way, &[]).json();
        assert_eq!(refusal["code"], "decision_not_found", "{way:?}: {refusal}");
    }
}

/// Reading a session from another home adds nothing to it, so its own home
/// goes on without taking anything over.
#[test]
fn reading_a_session_elsewhere_doesnt_move_it() {
    let s = scene();
    s.a.take(RAISER);
    s.a.add_key(RAISER, "note.txt");
    let before = s.a.everything(&s.s3);
    s.b.ok(&["status", RAISER]);
    s.b.ok(&["context", "list", RAISER]);
    s.b.ok(&["context", "get", RAISER, "note.txt"]);
    s.b.ok(&["decisions", "open", "--at", RAISER]);
    assert!(before == s.a.everything(&s.s3));
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("a"));
    s.record_all(&s.a);
}

/// A restart is the session's new start, so it runs where that was done, also
/// for a home that still has the session from before, or has none. In a home
/// without a usable id the new start names none and makes none. Then nobody
/// records an answer, not even there, until the next tick says where it runs.
#[test]
fn a_restarted_session_runs_where_it_was_restarted() {
    for has_id in [true, false] {
        let s3 = FakeS3::start(BUCKET);
        let _records = fx::Records::new();
        let a = Host::new(&s3, "a");
        let b = a.beside(&s3, "b");
        let c = a.beside(&s3, "c");
        a.init(RAISER);
        for host in [&a, &b, &c] {
            host.init(&host.answerer());
        }
        b.take(RAISER);
        if !has_id {
            std::fs::remove_file(b.id_file()).unwrap();
        }
        b.replace(&s3, RAISER, &["--restart"]);
        assert_eq!(b.id_file().exists(), has_id);
        let log = b
            .home
            .home
            .join(".koto/sessions/raiser/koto-raiser.state.jsonl");
        let named: Vec<String> = std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line.get("home_id").is_some() && line["home_machine"] == "b")
            .map(|line| line["type"].as_str().unwrap().to_string())
            .collect();
        let steps: &[&str] = if has_id {
            &["workflow_initialized", "transitioned", "session_absorbed"]
        } else {
            &[]
        };
        assert_eq!(named, steps);
        let asks = WAYS.map(|way| b.raise(way));
        if !has_id {
            b.cant_tell(&s3, &asks, "unreadable");
            b.next(RAISER, "stay");
        }
        b.records(&asks[0], WAYS[0]);
        let asks = WAYS.map(|way| b.raise(way));
        a.runs_elsewhere(&s3, &asks, RAISER, json!("b"));
        c.runs_elsewhere(&s3, &asks, RAISER, json!("b"));
        b.records(&asks[0], WAYS[0]);
    }
}

/// Why a home has no usable id: its file is damaged, or it was copied along
/// from another machine.
#[derive(Debug, Clone, Copy)]
enum Broken {
    Damaged,
    Copied,
}

/// [`RAISER`], made on `a` and restarted on `b`, where every step since, the
/// restart's own among them, was taken in a home without a usable id. `b` has
/// a question open for each way of answering. `c` works on the same sessions
/// and has no copy of this one.
fn restarted_without_ids(why: Broken) -> (Scene, Host) {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let mut b = a.beside(&s3, "b");
    let c = a.beside(&s3, "c");
    a.init(RAISER);
    for host in [&a, &b, &c] {
        host.init(&host.answerer());
    }
    match why {
        Broken::Damaged => b.damage_id(),
        Broken::Copied => b.system = "another system".to_string(),
    }
    b.replace(&s3, RAISER, &["--restart"]);
    b.next(RAISER, "stay");
    let asks = WAYS.map(|way| b.raise(way)).into();
    let scene = Scene {
        _records: fx::Records::new(),
        s3,
        a,
        b,
        asks,
    };
    (scene, c)
}

/// Without an id on its last step, a restarted session is told by the machine
/// its new start names and the one that wrote to it last, as a session made by
/// `koto init` is.
#[test]
fn a_restarted_session_without_an_id_runs_on_the_machine_its_start_names() {
    let (s, _c) = restarted_without_ids(Broken::Damaged);
    s.a.runs_elsewhere(&s.s3, &s.asks, RAISER, Value::Null);
    let (_, refusal) = s.a.refuses(&s.s3, &s.asks[0], Way::Prompt, &[]);
    let message = refusal["error"].as_str().unwrap();
    assert!(
        message.contains("its log says it was started on or last imported to 'b'"),
        "{message}"
    );
    s.record_all(&s.b);
}

/// Another machine that only added a context key doesn't run the session, so
/// it takes no answer. Neither does the right one, until its next step with an
/// id.
#[test]
fn a_restarted_session_without_an_id_isnt_answered_where_only_a_key_was_added() {
    let (s, c) = restarted_without_ids(Broken::Damaged);
    c.add_key(RAISER, "note.txt");
    let on_c = c.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(on_c.contains("its log names 'b'"), "{on_c}");
    s.b.cant_tell(&s.s3, &s.asks, "unreadable");
    std::fs::remove_file(s.b.id_file()).unwrap();
    s.b.take(RAISER);
    s.b.next(RAISER, "stay");
    c.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("b"));
    s.record_all(&s.b);
}

/// The same when it was really carried on there by a step without an id: the
/// two signs disagree, until the next step there with one.
#[test]
fn a_restarted_session_carried_on_without_an_id_waits_for_a_step_with_one() {
    let (s, c) = restarted_without_ids(Broken::Damaged);
    c.damage_id();
    c.next(RAISER, "stay");
    c.cant_tell(&s.s3, &s.asks, "unreadable");
    s.b.cant_tell(&s.s3, &s.asks, "unreadable");
    std::fs::remove_file(c.id_file()).unwrap();
    c.next(RAISER, "stay");
    s.b.ok(&["session", "new-home-id"]);
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("c"));
    for way in WAYS {
        c.records(&c.raise(way), way);
    }
}

/// A machine with no name set is known by its hostname, which a restart
/// records, so its own answers go through with an id on the last step and
/// without one.
#[test]
fn a_restarted_session_is_answered_on_a_machine_with_no_name_set() {
    for has_id in [true, false] {
        let s3 = FakeS3::start(BUCKET);
        let _records = fx::Records::new();
        let mut a = Host::new(&s3, "a");
        a.home.machine = String::new();
        // The answers are recorded in this one.
        a.init(&a.answerer());
        a.init(RAISER);
        if !has_id {
            a.damage_id();
        }
        a.replace(&s3, RAISER, &["--restart"]);
        a.next(RAISER, "stay");
        for way in WAYS {
            a.records(&a.raise(way), way);
        }
    }
}

/// A machine that got another name after the restart: without an id its new
/// name speaks against it. One tick settles that in a home that can write an
/// id. In one whose id file is damaged or was copied along no tick does, until
/// the home has a new id.
#[test]
fn a_renamed_machine_keeps_a_restarted_session_once_a_step_has_its_id() {
    let (mut s, _c) = restarted_without_ids(Broken::Damaged);
    s.b.home.machine = "b-new".to_string();
    s.b.init(&s.b.answerer());
    let message = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(message.contains("its log names 'b'"), "{message}");
    std::fs::remove_file(s.b.id_file()).unwrap();
    s.b.next(RAISER, "stay");
    s.record_all(&s.b);

    for why in [Broken::Damaged, Broken::Copied] {
        let (mut s, _c) = restarted_without_ids(why);
        s.b.home.machine = "b-new".to_string();
        s.b.init(&s.b.answerer());
        s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        s.b.next(RAISER, "stay");
        let message = s.b.cant_tell(&s.s3, &s.asks, "unreadable");
        assert!(message.contains("its log names 'b'"), "{why:?}: {message}");
        s.b.ok(&["session", "new-home-id"]);
        s.b.next(RAISER, "stay");
        s.record_all(&s.b);
    }
}

/// Each way a replace can be asked for, and the name the new session gets.
const REPLACES: [(&[&str], &str); 4] = [
    (&[], RAISER),
    (&["--restart"], RAISER),
    (&["--as", "renamed"], "renamed"),
    (&["--as", "renamed", "--restart"], "renamed"),
];

/// [`RAISER`] runs on `a` with a question open for each way of answering, and
/// `b` works on the same sessions without a copy of it, so that nothing there
/// says a question is open.
fn scene_without_a_copy() -> Scene {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    a.init(RAISER);
    for host in [&a, &b] {
        host.init(&host.answerer());
    }
    let asks = WAYS.map(|way| a.raise(way)).into();
    Scene {
        _records: fx::Records::new(),
        s3,
        a,
        b,
        asks,
    }
}

impl Scene {
    /// The questions, as the session `name` holds them.
    fn asks_in(&self, name: &str) -> Vec<Ask> {
        self.asks.iter().map(|ask| ask.in_session(name)).collect()
    }

    /// Every way is recorded on `host`, for the questions `name` holds.
    fn record_all_in(&self, host: &Host, name: &str) {
        for (ask, way) in self.asks_in(name).iter().zip(WAYS) {
            host.records(ask, way);
        }
    }

    /// A tick of `session` on `host` tells it the person's answer to every
    /// question.
    fn sees_the_answers(&self, host: &Host, session: &str) {
        let tick = host.ok(&["next", session]).json();
        let told = tick["questions"].as_array().unwrap_or_else(|| {
            panic!("{session} hears of no question: {tick}");
        });
        for ask in &self.asks {
            let one = told
                .iter()
                .find(|q| q["identity"].as_str().unwrap().ends_with(&ask.id))
                .unwrap_or_else(|| panic!("{} is missing: {tick}", ask.id));
            assert_eq!(one["state"], "answered", "{one}");
            assert_eq!(one["answer"]["decider"]["kind"], "person", "{one}");
        }
    }
}

/// A session that was replaced runs where the replace was run, whether or not
/// the new one has its name or starts over, and before its first tick as
/// after it. The answers given there reach the new session.
#[test]
fn a_replaced_session_runs_where_it_was_replaced() {
    for (flags, name) in REPLACES {
        for ticked in [false, true] {
            let s = scene_without_a_copy();
            s.b.replace(&s.s3, RAISER, flags);
            if ticked {
                s.b.next(name, "stay");
            }
            s.a.runs_elsewhere(&s.s3, &s.asks, name, json!("b"));
            s.record_all_in(&s.b, name);
            s.sees_the_answers(&s.b, name);
        }
    }
}

/// The content the new session holds counts only as the question was raised:
/// changed there, it verifies neither a prompt nor a typed reply. Changed
/// content in the old session stays an error too: the new one's is read only
/// when the old one has none.
#[test]
fn changed_content_in_a_session_of_another_name_is_refused() {
    for flags in [&["--as", "renamed"][..], &["--as", "renamed", "--restart"]] {
        let s = scene_without_a_copy();
        s.b.replace(&s.s3, RAISER, flags);
        for (ask, way) in s.asks_in("renamed").iter().zip(WAYS).take(2) {
            let files = s.b.everything(&s.s3).into_keys();
            let mut files = files.filter(|f| {
                f.starts_with('/')
                    && f.contains("/renamed/")
                    && f.contains("/packets/")
                    && f.contains(&ask.id)
            });
            let file = files.next().unwrap();
            assert_eq!(files.next(), None);
            let content = std::fs::read_to_string(&file).unwrap();
            let refused = || {
                let out = s.b.answer_with(ask, way, &[]);
                assert_eq!(out.code, Some(2), "{way:?}: {}", out.stdout);
                let refusal = out.json();
                let said = refusal["error"].as_str().unwrap();
                assert!(said.contains("'content' check"), "{way:?}: {said}");
            };
            std::fs::write(&file, format!("{content} ")).unwrap();
            refused();
            std::fs::write(&file, &content).unwrap();
            let old = file.replace("/renamed/", &format!("/{RAISER}/"));
            std::fs::create_dir_all(Path::new(&old).parent().unwrap()).unwrap();
            std::fs::write(&old, format!("{content} ")).unwrap();
            refused();
            std::fs::remove_file(&old).unwrap();
            s.b.records(ask, way);
        }
    }
}

/// A replacement made in a home without a usable id, as an older koto makes
/// every one, says nothing about where it runs: its log is a copy, so the
/// machine it names is the one before. Until its first tick nobody records an
/// answer, not even where it was made.
#[test]
fn a_replacement_without_an_id_waits_for_its_first_tick() {
    for (flags, name) in REPLACES {
        let s = scene_without_a_copy();
        s.b.damage_id();
        s.b.replace(&s.s3, RAISER, flags);
        let says = format!(
            "koto can't tell where '{name}' runs: it replaced another session, and nothing says \
             in which koto home yet. Nothing was recorded. "
        );
        let way_out =
            format!("On the machine where it runs, run `koto next {name}` once, then answer there");
        let on_a = s.a.cant_tell_of(&s.s3, &s.asks, name, "unreadable");
        assert_eq!(on_a, format!("{says}{way_out}"));
        let on_b =
            s.b.cant_tell_of(&s.s3, &s.asks_in(name), name, "unreadable");
        assert!(on_b.starts_with(&says), "{on_b}");
        assert!(on_b.ends_with(&way_out), "{on_b}");
        assert!(on_b.contains("home-id.json"), "{on_b}");
        std::fs::remove_file(s.b.id_file()).unwrap();
        s.b.next(name, "stay");
        s.a.runs_elsewhere(&s.s3, &s.asks, name, json!("b"));
        s.record_all_in(&s.b, name);
        s.sees_the_answers(&s.b, name);
    }
}

/// A context key writes the version record and doesn't move the session, so a
/// machine that added one to such a replacement isn't told by it as the one
/// where the session runs: neither the one the replace was run on nor another.
#[test]
fn a_write_to_a_replacement_without_an_id_doesnt_tell_where_it_runs() {
    for (flags, name) in REPLACES {
        for on_a in [false, true] {
            // `a` has the replaced session under the same name, which koto
            // doesn't let it write to.
            if on_a && name == RAISER {
                continue;
            }
            let s = scene_without_a_copy();
            s.b.damage_id();
            s.b.replace(&s.s3, RAISER, flags);
            std::fs::remove_file(s.b.id_file()).unwrap();
            let writer = if on_a { &s.a } else { &s.b };
            writer.add_key(name, "note.md");
            let says = format!(
                "koto can't tell where '{name}' runs: it replaced another session, and nothing \
                 says in which koto home yet. Nothing was recorded. On the machine where it \
                 runs, run `koto next {name}` once, then answer there"
            );
            let to_a = s.a.cant_tell_of(&s.s3, &s.asks, name, "unreadable");
            assert_eq!(to_a, says, "{flags:?} {on_a}");
            let to_b =
                s.b.cant_tell_of(&s.s3, &s.asks_in(name), name, "unreadable");
            assert_eq!(to_b, says, "{flags:?} {on_a}");
            s.b.next(name, "stay");
            s.a.runs_elsewhere(&s.s3, &s.asks, name, json!("b"));
            s.record_all_in(&s.b, name);
            s.sees_the_answers(&s.b, name);
        }
    }
}

/// Once such a replacement is cancelled, `koto next` refuses it, so the way out
/// is a session that still runs: the question raised again there is answered.
#[test]
fn a_cancelled_replacement_without_an_id_sends_the_question_to_another_session() {
    for (flags, name) in REPLACES {
        let mut s = scene_without_a_copy();
        s.b.damage_id();
        s.b.replace(&s.s3, RAISER, flags);
        std::fs::remove_file(s.b.id_file()).unwrap();
        s.b.ok(&["cancel", name]);
        let says = format!(
            "koto can't tell where '{name}' runs: it replaced another session, and nothing says \
             in which koto home yet. Nothing was recorded. It has ended: raise the question \
             again in a session that is still running"
        );
        let to_a = s.a.cant_tell_of(&s.s3, &s.asks, name, "unreadable");
        assert_eq!(to_a, says, "{flags:?}");
        let to_b =
            s.b.cant_tell_of(&s.s3, &s.asks_in(name), name, "unreadable");
        assert_eq!(to_b, says, "{flags:?}");
        let tick = s.b.run_env(&[], &["next", name]);
        assert_ne!(tick.code, Some(0), "{}", tick.stdout);
        assert!(tick.stdout.contains("cancelled"), "{}", tick.stdout);

        s.b.init("another");
        s.asks = WAYS.map(|way| s.b.raise_in("another", way)).into();
        s.record_all_in(&s.b, "another");
        s.sees_the_answers(&s.b, "another");
    }
}

/// Replaced on `b` and then on `a` again, the session is back where it was.
#[test]
fn a_session_replaced_twice_runs_where_it_was_replaced_last() {
    for (flags, name) in REPLACES {
        let s = scene_without_a_copy();
        s.b.replace(&s.s3, RAISER, flags);
        s.a.runs_elsewhere(&s.s3, &s.asks, name, json!("b"));
        // `a` has a copy from before, which would say that a question is open.
        std::fs::remove_dir_all(s.a.home.home.join(".koto/sessions").join(RAISER)).unwrap();
        // It follows the replace to the live session, which a replace doesn't.
        s.a.ok(&["status", name]);
        s.a.replace(&s.s3, name, &[]);
        s.b.runs_elsewhere(&s.s3, &s.asks_in(name), name, json!("a"));
        s.record_all_in(&s.a, name);
        s.sees_the_answers(&s.a, name);
    }
}

/// The log of the replaced session is closed for good, so it never counts,
/// under whichever name its replacement is missing.
#[test]
fn a_replacement_that_isnt_found_is_no_reason_to_record_here() {
    for (flags, name, says) in [
        (&[][..], RAISER, "a new session of that name replaced it"),
        (&["--as", "renamed"], "renamed", "'renamed' replaced it"),
    ] {
        let s = scene_without_a_copy();
        s.b.replace(&s.s3, RAISER, flags);
        let old = s.key(LOG);
        let log = format!("/{name}/koto-{name}.state.jsonl");
        let new = s.s3.keys().into_iter();
        let new: Vec<_> = new.filter(|k| k.ends_with(&log) && *k != old).collect();
        assert_eq!(new.len(), 1, "{new:?}");
        s.s3.remove(&new[0]);
        let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
        assert_eq!(
            message,
            format!(
                "koto can't tell where 'raiser' runs: {says}, and koto didn't find that session. \
                 Nothing was recorded. Raise the question again in another session"
            )
        );
    }
}

/// An agent session runs where it was started or resumed last, and with it
/// the questions its anchor raised. An open needs this home's copy of the
/// anchor, which `take` gets.
#[test]
fn a_resumed_agent_session_runs_where_it_was_resumed() {
    let _records = fx::Records::new();
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    for host in [&a, &b] {
        host.init(&host.answerer());
    }
    let anchor = a.open_anchor("agent", "startup");
    let ask = || WAYS.map(|way| a.raise_in(&anchor, way));
    let (first, second) = (ask(), ask());
    b.take(&anchor);
    b.runs_elsewhere(&s3, &first, &anchor, json!("a"));

    assert_eq!(b.open_anchor("agent", "resume"), anchor);
    a.runs_elsewhere(&s3, &first, &anchor, json!("b"));
    for (ask, way) in first.iter().zip(WAYS) {
        b.records(ask, way);
    }

    a.take(&anchor);
    assert_eq!(a.open_anchor("agent", "resume"), anchor);
    b.runs_elsewhere(&s3, &second, &anchor, json!("a"));
    for (ask, way) in second.iter().zip(WAYS) {
        a.records(ask, way);
    }
}

/// The ways that name the session an answer is given in.
const GIVEN_IN: [Way; 2] = [Way::Prompt, Way::Typed];

/// An agent session's anchor on `a` with a question open for each way in
/// [`GIVEN_IN`], and `b` works on the same sessions with a copy of it.
fn asking_anchor() -> (Scene, String) {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    for host in [&a, &b] {
        host.init(&host.answerer());
    }
    let anchor = a.open_anchor(&fx::harness(), "startup");
    let asks = GIVEN_IN.map(|way| a.raise_in(&anchor, way)).into();
    b.take(&anchor);
    let scene = Scene {
        _records: fx::Records::new(),
        s3,
        a,
        b,
        asks,
    };
    (scene, anchor)
}

/// An answer given in the anchor that asked is recorded in the home where
/// the agent session runs.
#[test]
fn an_answer_in_the_asking_anchor_is_recorded_where_it_runs() {
    let (s, anchor) = asking_anchor();
    s.a.take(&anchor);
    assert_eq!(s.a.open_anchor(&fx::harness(), "resume"), anchor);
    for (ask, way) in s.asks.iter().zip(GIVEN_IN) {
        let out = s.a.answer_in(&anchor, ask, way, &[]);
        assert_eq!(out.code, Some(0), "{way:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.json()["session"], anchor.as_str(), "{way:?}");
    }
}

/// A home that only holds a copy of the anchor that asked records no answer
/// in it.
#[test]
fn an_answer_in_a_copy_of_the_asking_anchor_is_refused_and_writes_nothing() {
    let (s, anchor) = asking_anchor();
    for (ask, way) in s.asks.iter().zip(GIVEN_IN) {
        let (code, refusal) = s.b.refuses_in_the_asker(&s.s3, ask, way);
        assert_eq!(refusal["code"], "session_elsewhere", "{way:?}: {refusal}");
        assert_eq!(code, Some(2), "{refusal}");
        assert_eq!(refusal["session"], anchor.as_str(), "{refusal}");
        assert_eq!(refusal["machine"], "a", "{refusal}");
    }
}

/// When koto can't read where the anchor that asked runs, it records no
/// answer in it, on the anchor's own machine either.
#[test]
fn an_answer_in_the_asking_anchor_is_refused_while_its_place_cant_be_read() {
    let (s, anchor) = asking_anchor();
    for (status, reason) in [(403, "denied"), (503, "throttled"), (500, "unreachable")] {
        s.s3.fail_all(status);
        for host in [&s.a, &s.b] {
            for (ask, way) in s.asks.iter().zip(GIVEN_IN) {
                let (code, refusal) = host.refuses_in_the_asker(&s.s3, ask, way);
                let what = format!("{way:?}: {refusal}");
                assert_eq!(refusal["code"], "session_place_unread", "{what}");
                assert_eq!(code, Some(3), "{what}");
                assert_eq!(refusal["session"], anchor.as_str(), "{what}");
                assert_eq!(refusal["reason"], reason, "{what}");
            }
        }
        s.s3.clear_faults();
    }
}

/// A workflow session that asked takes no person's answer in any home, and
/// nothing is looked up for it: the store turns every request away.
#[test]
fn an_answer_in_the_asking_workflow_session_is_refused_without_a_lookup() {
    let s = scene();
    s.s3.fail_all(500);
    for host in [&s.a, &s.b] {
        for (ask, way) in s.asks.iter().zip(GIVEN_IN) {
            let out = host.answer_in(RAISER, ask, way, &[]);
            let refusal = out.json();
            assert_eq!(refusal["code"], "invalid_decision", "{way:?}: {refusal}");
            assert_eq!(refusal["field"], "in", "{refusal}");
            assert_eq!(out.code, Some(2), "{refusal}");
        }
    }
    s.s3.clear_faults();
}

const CHILD: &str = r#"---
name: answer-place-child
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
---

## work

Do the work.

## done

Done.

## failed

Failed.
"#;

const PARENT: &str = r#"---
name: answer-place-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      finalize:
        type: enum
        required: false
        values: [yes]
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          finalize: yes
  summarize:
    terminal: true
---

## plan

Plan the batch.

## summarize

Summarize.
"#;

/// A child that ends in another home leaves its parent where it runs. The
/// parent's retry of that child moves the child to the parent's home.
#[test]
fn a_child_s_end_moves_no_parent_and_a_retry_moves_the_child() {
    let s3 = FakeS3::start(BUCKET);
    let _records = fx::Records::new();
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    let next = |host: &Host, session: &str, data: Value| {
        let data = data.to_string();
        host.ok(&["next", session, "--no-cleanup", "--with-data", &data]);
    };
    a.write("child.md", CHILD);
    a.ok(&["init", "p", "--template", &a.write("parent.md", PARENT)]);
    let tasks = json!([{ "name": "c", "waits_on": [], "vars": {} }]);
    next(&a, "p", json!({ "tasks": tasks }));
    a.init(&a.answerer());
    b.init(&b.answerer());
    let of_parent = [a.raise_in("p", Way::Prompt)];
    let of_child = [a.raise_in("p.c", Way::Prompt)];
    let later = [a.raise_in("p.c", Way::Prompt)];

    b.take("p.c");
    next(&b, "p.c", json!({ "marker": "fail" }));
    a.runs_elsewhere(&s3, &of_child, "p.c", json!("b"));
    b.runs_elsewhere(&s3, &of_parent, "p", json!("a"));
    a.records(&of_parent[0], Way::Prompt);

    a.take("p.c");
    a.ok(&["next", "p", "--no-cleanup"]);
    next(&a, "p", json!({ "retry_failed": { "children": ["c"] } }));
    b.runs_elsewhere(&s3, &of_child, "p.c", json!("a"));
    a.records(&of_child[0], Way::Prompt);
    next(&a, "p.c", json!({ "marker": "done" }));
    b.runs_elsewhere(&s3, &later, "p.c", json!("a"));
    a.records(&later[0], Way::Prompt);
}

/// What another home adds without a step leaves the session where it runs.
#[test]
fn a_context_key_from_another_home_doesnt_move_the_session() {
    let s = scene();
    s.b.add_key(RAISER, "note.txt");
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("a"));
    s.a.take(RAISER);
    s.record_all(&s.a);
}

/// Neither does a command that another home's `koto next` started and that
/// adds its key only after the session was carried on here.
#[test]
fn a_command_that_outlives_its_tick_doesnt_move_the_session() {
    let s3 = FakeS3::start(BUCKET);
    let _records = fx::Records::new();
    let a = Host::new(&s3, "a");
    let b = a.beside(&s3, "b");
    let (go, added) = (b.home.home.join("go"), b.home.home.join("added"));
    let note = a.write("late.txt", "note");
    // A session's commands run with the settings it was started with, a's.
    let b_s = [
        ("HOME", b.home.home.to_str().unwrap()),
        ("KOTO_MACHINE_NAME", "b"),
        ("KOTO_TEST_SYSTEM_ID", &b.system),
        ("KOTO_SESSION_BACKEND", "cloud"),
        ("KOTO_SESSION_CLOUD_ENDPOINT", &b.home.endpoint),
        ("KOTO_SESSION_CLOUD_BUCKET", BUCKET),
        ("KOTO_SESSION_CLOUD_REGION", "us-east-1"),
        ("KOTO_SESSION_CLOUD_PATH_STYLE", "true"),
        ("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key"),
        ("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key"),
    ]
    .map(|(name, value)| format!("export {name}='{value}'\n"))
    .concat();
    let late = format!(
        "{b_s}while [ ! -e {} ]; do sleep 0.05; done; \
         koto context add {RAISER} late.txt --from-file {note} >{added}.tmp 2>&1; \
         echo \"exit $?\" >>{added}.tmp; mv {added}.tmp {added}",
        go.display(),
        added = added.display(),
    );
    let script = a.write("late.sh", &late);
    // A session of its own takes the command out of the tick's reach.
    let action = format!(
        "( perl -e 'use POSIX; POSIX::setsid() >= 0 or die; exec @ARGV' \
         sh {script} >/dev/null 2>&1 </dev/null & )"
    );
    let template = WORK.replacen(
        "  middle:\n",
        &format!("  middle:\n    default_action:\n      command: \"{action}\"\n"),
        1,
    );
    a.ok(&["init", RAISER, "--template", &a.write("late.md", &template)]);
    for host in [&a, &b] {
        host.init(&host.answerer());
    }
    let asks = WAYS.map(|way| a.raise(way));
    b.take(RAISER);
    b.next(RAISER, "go");
    a.take(RAISER);
    a.ok(&["rewind", RAISER]);
    b.runs_elsewhere(&s3, &asks, RAISER, json!("a"));

    // koto refuses the key while the copy there is behind the store's.
    b.take(RAISER);
    std::fs::write(&go, "").unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    while !added.exists() {
        assert!(Instant::now() < until, "the command never ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    let said = std::fs::read_to_string(&added).unwrap();
    assert!(said.ends_with("exit 0\n"), "{said}");
    b.ok(&["context", "get", RAISER, "late.txt"]);
    b.runs_elsewhere(&s3, &asks, RAISER, json!("a"));
    a.take(RAISER);
    for (ask, way) in asks.iter().zip(WAYS) {
        a.records(ask, way);
    }
}

/// The newest session that carries the question's session on is the one whose
/// place counts, here and elsewhere.
#[test]
fn the_newest_continuing_session_s_place_counts() {
    let s = scene();
    let work = s.b.write("work.md", WORK);
    let carry = ["--continues", RAISER, "--supersede"];
    s.b.ok(&[&["init", "raiser-r2", "--template", &work][..], &carry].concat());
    s.a.runs_elsewhere(&s.s3, &s.asks, "raiser-r2", json!("b"));
    s.b.records(&s.asks[2], Way::Program);
}

/// `b` starts `raiser-r2` from another folder as the session that takes
/// [`RAISER`]'s place.
fn supersede_from_another_folder(s: &mut Scene) -> Out {
    let work = s.b.write("work.md", WORK);
    let other_folder = fleet_home::mk(s.b.home.home.join("another-folder"));
    in_folder(&mut s.b, &other_folder, |b| {
        let new = ["init", "raiser-r2", "--template", &work];
        let carry = ["--continues", RAISER, "--supersede"];
        b.run_env(&[], &[&new[..], &carry].concat())
    })
}

/// The key of the object beside [`RAISER`] that names the place of
/// `raiser-r2`.
fn reference_to_the_newer(s: &Scene) -> String {
    let under = s.key("ctx/koto/continued-by/");
    let keys = s.s3.keys_under(&under);
    assert_eq!(keys.len(), 1, "{keys:?}");
    keys[0].clone()
}

/// A newer session started from another folder lies in another place of the
/// store than the one whose place it takes, and counts all the same.
#[test]
fn a_newer_session_started_from_another_folder_counts() {
    let mut s = scene();
    assert_eq!(supersede_from_another_folder(&mut s).code, Some(0));
    s.a.runs_elsewhere(&s.s3, &s.asks, "raiser-r2", json!("b"));
    s.record_all(&s.b);
}

/// The log of the older session is closed for good, so it never counts once
/// it says that a newer one took its place. Without the reference beside it,
/// or with one that leads to another session, koto can't find the newer one.
#[test]
fn a_newer_session_that_isnt_found_is_no_reason_to_record_here() {
    let mut s = scene();
    assert_eq!(supersede_from_another_folder(&mut s).code, Some(0));
    let reference = reference_to_the_newer(&s);
    let body = s.s3.object(&reference).unwrap();
    s.s3.remove(&reference);
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    assert_eq!(
        message,
        "koto can't tell where 'raiser' runs: 'raiser-r2' took its place, and koto didn't find \
         that session. Nothing was recorded. Raise the question again in another session. If \
         `koto init` broke off while it started 'raiser-r2', run the same command again on the \
         machine where it was started, then answer again"
    );

    s.s3.put(&reference, &body);
    let prefix = reference.rsplit('/').nth(1).unwrap();
    let log = format!("{prefix}/raiser-r2/koto-raiser-r2.state.jsonl");
    let stored = String::from_utf8(s.s3.object(&log).unwrap()).unwrap();
    let header: Value = serde_json::from_str(stored.lines().next().unwrap()).unwrap();
    let another = stored.replace(header["session_id"].as_str().unwrap(), "another-id");
    s.s3.put(&log, another.as_bytes());
    s.a.cant_tell(&s.s3, &s.asks, "unreadable");
}

/// `koto init` closes the older log before it creates the newer session. When
/// it breaks off between the two, no answer is recorded until the same command
/// has run again, and then where the newer session runs.
#[test]
fn a_supersede_that_broke_off_holds_the_answer_until_it_is_finished() {
    let mut s = scene();
    s.s3.fail("PUT", &s.key("ctx/koto/superseded-by"), 403);
    let broke_off = supersede_from_another_folder(&mut s);
    assert_ne!(broke_off.code, Some(0), "{}", broke_off.stdout);
    s.s3.clear_faults();
    s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    s.b.cant_tell(&s.s3, &s.asks, "unreadable");

    let again = supersede_from_another_folder(&mut s);
    assert_eq!(again.code, Some(0), "{}{}", again.stdout, again.stderr);
    s.a.runs_elsewhere(&s.s3, &s.asks, "raiser-r2", json!("b"));
    s.record_all(&s.b);
}

/// An import closes the old copy too, and its marker names the new one.
#[test]
fn an_import_that_isnt_found_is_no_reason_to_record_here() {
    let s = scene();
    s.a.take(RAISER);
    let marker = json!({"target": {
        "prefix": "1111111111111111", "session": "imported", "session_id": "its-id",
    }});
    s.s3.put(&s.key("migrated.json"), marker.to_string().as_bytes());
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    assert_eq!(
        message,
        "koto can't tell where 'raiser' runs: it was imported as 'imported', and koto didn't find \
         that session. Nothing was recorded. Raise the question again in another session"
    );
}

const LOG: &str = "koto-raiser.state.jsonl";

/// What the refusal says when the store held the log and no longer does.
const LOG_GONE: &str = "koto can't tell where 'raiser' runs: the store held its log and no \
                        longer does. Nothing was recorded. Raise the question again in another \
                        session. Run no command that writes to 'raiser' from this machine";

/// Another home removed the session. The copy still here says that the session
/// runs here, and nothing in it tells that it's out of date.
#[test]
fn a_session_removed_in_another_home_takes_no_answer_here() {
    let s = scene();
    s.b.ok(&["session", "cleanup", RAISER, "--force"]);
    assert_eq!(s.s3.object(&s.key(LOG)), None);
    assert_eq!(s.a.cant_tell(&s.s3, &s.asks, "unreadable"), LOG_GONE);
}

/// The note of what was synced is written only if that works. Without it, the
/// version record still tells that the session reached the store.
#[test]
fn a_log_gone_from_the_store_is_noticed_without_the_sync_record() {
    let s = scene();
    s.a.take(RAISER);
    s.a.next(RAISER, "stay");
    let dir = s.a.home.home.join(".koto/sessions").join(RAISER);
    std::fs::remove_file(dir.join("cloud-sync.json")).unwrap();
    let version = std::fs::read(dir.join("version.json")).unwrap();
    let version: Value = serde_json::from_slice(&version).unwrap();
    assert!(version["last_sync_base"].as_u64() > Some(0), "{version}");
    for key in s.s3.keys_under(&s.key("")) {
        s.s3.remove(&key);
    }
    assert_eq!(s.a.cant_tell(&s.s3, &s.asks, "unreadable"), LOG_GONE);
}

/// A listing that breaks off before its end can leave the log out, and doesn't
/// say that it's gone.
#[test]
fn a_listing_that_breaks_off_doesnt_say_that_the_log_is_gone() {
    let s = scene();
    s.a.take(RAISER);
    s.a.next(RAISER, "stay");
    // The log comes after the first page.
    for n in 0..1000 {
        s.s3.put(&s.key(&format!("a{n:04}")), b"");
    }
    s.a.records(&s.asks[0], Way::Prompt);
    s.s3.end_listing(&s.key(""), true);
    s.a.cant_tell(&s.s3, &s.asks, "unreachable");
}

/// A session whose log never reached the store runs where its log is: nothing
/// else can have carried it on. It was started in a local store, say, and the
/// home has moved to the shared one since.
#[test]
fn a_session_whose_log_never_reached_the_store_is_answered_here() {
    for way in WAYS {
        let s3 = FakeS3::start(BUCKET);
        let mut a = Host::new(&s3, "a");
        let _records = fx::Records::new();
        a.init(&a.answerer());
        a.local = true;
        a.init(RAISER);
        let ask = a.raise(way);
        a.local = false;
        let folder = format!("{}/{RAISER}/", fleet_home::workspace_prefix(&a.home.ws));
        assert_eq!(s3.keys_under(&folder), Vec::<String>::new());
        a.records(&ask, way);
    }
}

/// A key the other machine trusts doesn't make its answer one for here.
#[test]
fn a_signed_answer_is_refused_too() {
    let s = scene();
    let key = trust(&s.b, &[])["public_key"].as_str().unwrap().to_string();
    trust(&s.a, &["--add", "b", "--key", &key]);
    s.b.runs_elsewhere(&s.s3, &s.asks, RAISER, json!("a"));
}

/// `koto owner trust <args>` on `host`, allowed by the owner at the prompt it
/// asks for.
fn trust(host: &Host, args: &[&str]) -> Value {
    let harness = format!("{}-trust-{}", fx::harness(), host.home.machine);
    let env = [("CLAUDE_CODE_SESSION_ID", harness.as_str())];
    let args = [&["owner", "trust"], args].concat();
    let refusal = host.run_env(&env, &args).json();
    assert_eq!(refusal["code"], "owner_turn_required", "{refusal}");
    let ask = &refusal["ask"];
    let wanted = ask["question"].as_str().unwrap();
    let lines = fx::lines("accepted");
    let (question, labels) = fx::shown(&lines, 1);
    let text = serde_json::to_string(&lines).unwrap();
    let text = text
        .replace(&question, wanted)
        .replace(&labels[0], "Yes")
        .replace(&labels[1], "No");
    let mut lines: Vec<Value> = serde_json::from_str(&text).unwrap();
    lines[1]["toolUseResult"]["answers"][wanted] = json!("Yes");
    let header = ask["header"].as_str().unwrap();
    fx::install(&harness, &fx::render(&lines, &harness, &[header]));
    let prompt = format!("{harness}/{}/1", fx::CALL);
    let out = host.run_env(&env, &[&args[..], &["--prompt", &prompt]].concat());
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    out.json()
}

/// The flags that keep a write on this host don't skip the check.
#[test]
fn no_flag_skips_the_check() {
    let s = scene();
    for flag in ["--offline", "--allow-store-mismatch"] {
        for (ask, way) in s.asks.iter().zip(WAYS) {
            let (code, refusal) = s.b.refuses(&s.s3, ask, way, &[flag]);
            assert_eq!(refusal["code"], "session_elsewhere", "{flag}: {refusal}");
            assert_eq!(code, Some(2));
        }
    }
}

/// The program way is a person's. An agent that takes it is told so, not
/// where the session runs.
#[test]
fn an_agent_at_the_program_way_is_told_that_first() {
    let s = scene();
    let id = &s.asks[2].id;
    let args = ["decisions", "answer", RAISER, id, "--by", OWNER];
    let way = ["--program", "owner-app", "--option", "yes"];
    let agent = [("CLAUDE_CODE_SESSION_ID", "an-agent")];
    let out = s.b.run_env(&agent, &[&args[..], &way].concat());
    assert_eq!(out.json()["code"], "invalid_decision", "{}", out.stdout);
    assert!(out.stdout.contains("never an agent's"), "{}", out.stdout);
}

/// With another store's settings nothing says where the session runs, so
/// `--allow-store-mismatch` doesn't let a person's answer through.
#[test]
fn an_answer_needs_the_settings_of_the_session_s_store() {
    let s = scene();
    let local = [("KOTO_SESSION_BACKEND", "local")];
    let ask = &s.asks[2];
    let args = ["decisions", "answer", RAISER, &ask.id, "--by", OWNER];
    let way = ["--program", "owner-app", "--option", "yes"];
    let flag = ["--allow-store-mismatch"];
    let before = s.a.everything(&s.s3);
    let out = s.a.run_env(&local, &[&flag[..], &args, &way].concat());
    assert_eq!(out.json()["code"], "store_mismatch", "{}", out.stdout);
    assert_eq!(out.code, Some(3));
    assert!(s.a.everything(&s.s3) == before);
}

/// A session in a local store has only this home: nothing is asked, whatever
/// its log names. It passes without the check too: it holds fast that the
/// check never reaches a local store, which has to go on as before.
#[test]
fn a_local_store_is_never_asked() {
    for name in ["a", ""] {
        a_local_store_isnt_asked_on(name);
    }
}

/// On a machine with this name set, or none when it's empty.
fn a_local_store_isnt_asked_on(name: &str) {
    let s3 = FakeS3::start(BUCKET);
    let _records = fx::Records::new();
    let a = Host::new(&s3, "a");
    let local = [
        ("KOTO_SESSION_BACKEND", "local"),
        ("KOTO_MACHINE_NAME", name),
    ];
    let work = a.write("work.md", WORK);
    let ok = |args: &[&str]| {
        let out = a.run_env(&local, args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out.json()
    };
    ok(&["init", RAISER, "--template", &work]);
    let log = a
        .home
        .home
        .join(".koto/sessions")
        .join(RAISER)
        .join(format!("koto-{RAISER}.state.jsonl"));
    let id = std::fs::read_to_string(a.id_file()).unwrap();
    let id: Value = serde_json::from_str(&id).unwrap();
    let id = id["home_id"].as_str().unwrap();
    let steps = std::fs::read_to_string(&log).unwrap();
    assert!(steps.contains(id), "{steps}");
    // The home has another id from here on.
    std::fs::remove_file(a.id_file()).unwrap();

    let attempt = ok(&[
        "decisions",
        "record",
        RAISER,
        "--kind",
        "judgment",
        "--outcome",
        "settled",
        "--subject",
        "what=w",
        "--subject",
        "result=undecided",
        "--by",
        "session",
    ]);
    let basis = format!("{RAISER}:{}", attempt["id"].as_str().unwrap());
    let need = json!({
        "need_kind": "ask", "context": "c", "problem": "p",
        "options": [
            {"label": "yes", "meaning": "confirmed", "reason": "r"},
            {"label": "no", "meaning": "declined", "reason": "r"},
        ],
    });
    let need = a.write("need.json", &need.to_string());
    let raised = ok(&[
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
        "text=q?",
        "--subject",
        "label=q",
        "--subject",
        "recipient=person:owner",
        "--need-file",
        &need,
        "--by",
        "session",
        "--basis",
        &basis,
    ]);
    ok(&[
        "decisions",
        "answer",
        RAISER,
        raised["id"].as_str().unwrap(),
        "--by",
        OWNER,
        "--program",
        "owner-app",
        "--option",
        "yes",
    ]);
    assert!(s3.requests().is_empty());
}

/// What a session does with its own question isn't a person's answer: it asks
/// nothing about the place, and goes on as before. It passes without the
/// check too: it holds fast that only a person's answer is checked.
#[test]
fn a_session_s_own_answer_settle_and_withdrawal_go_on() {
    let s = scene();
    let answerer = s.b.answerer();
    let act = |id: &str, given_in: &str, what: &[&str]| {
        let args = ["decisions", "answer", RAISER, id, "--in", given_in];
        let by = ["--by", "session"];
        s.b.run_env(&[], &[&args[..], &by, what].concat())
    };
    let own = act(&s.asks[0].id, &answerer, &["--text", "t"]);
    let settle = ["--outcome", "settled", "--option", "yes"];
    let settled = act(&s.asks[2].id, RAISER, &settle);
    // Both reach the rules for a question that waits on a person.
    for out in [own, settled] {
        assert_eq!(out.json()["code"], "invalid_decision", "{}", out.stdout);
    }
    let withdraw = ["--outcome", "withdrawn", "--reason", "r"];
    let withdrawn = act(&s.asks[1].id, RAISER, &withdraw);
    assert_eq!(withdrawn.code, Some(0), "{}", withdrawn.stdout);
}

/// A store that refuses or turns away every request leaves the place unread.
#[test]
fn a_store_that_doesnt_answer_leaves_the_place_unread() {
    let mut s = scene();
    for (status, reason) in [(403, "denied"), (503, "throttled"), (500, "unreachable")] {
        s.s3.fail_all(status);
        s.a.cant_tell(&s.s3, &s.asks, reason);
        s.s3.clear_faults();
    }
    // Nothing listens there.
    s.a.home.endpoint = "http://127.0.0.1:9".to_string();
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreachable");
    assert!(message.contains("once the network is back"), "{message}");
}

/// The refusal is out within 6 s of the command's start, both when one
/// request hangs and when every one of them is slow.
#[test]
fn a_store_that_hangs_ends_in_a_timeout_within_the_limit() {
    let s = scene();
    let timed_out = |host: &Host| {
        let started = Instant::now();
        let (code, refusal) = host.refuses(&s.s3, &s.asks[0], Way::Prompt, &[]);
        let took = started.elapsed();
        assert_eq!(refusal["reason"], "timeout", "{refusal}");
        assert_eq!(refusal["code"], "session_place_unread");
        assert_eq!(code, Some(3));
        assert!(took < Duration::from_secs(6), "{took:?}");
        let message = refusal["error"].as_str().unwrap();
        for part in [
            "Nothing was recorded",
            "on the machine where the session runs",
        ] {
            assert!(message.contains(part), "{message}");
        }
    };
    // A listing and a read of the log, each within a request's own time.
    s.b.next(RAISER, "stay");
    s.s3.set_latency(Duration::from_secs(3));
    timed_out(&s.a);
    s.s3.set_latency(Duration::ZERO);
    s.s3.stall("LIST", &s.key(""), Duration::from_secs(20));
    timed_out(&s.a);
}

/// A home copied to another machine shares its id with the first. Once it has
/// one of its own, the session runs elsewhere until it's carried on there.
#[test]
fn a_copied_home_refuses_until_it_has_an_id_and_a_step_of_its_own() {
    let mut s = scene();
    s.a.take(RAISER);
    s.a.system = "another machine".to_string();
    let message = s.a.cant_tell(&s.s3, &s.asks, "copied_home");
    assert!(message.contains("`koto session new-home-id`"), "{message}");
    s.a.ok(&["session", "new-home-id"]);
    // The last step names this very machine, so the way back is shown here.
    let (_, refusal) = s.a.refuses(&s.s3, &s.asks[0], Way::Prompt, &[]);
    assert_eq!(refusal["code"], "session_elsewhere", "{refusal}");
    let message = refusal["error"].as_str().unwrap();
    assert!(
        message.contains("run `koto next raiser` here once"),
        "{message}"
    );
    let (_, refusal) = s.b.refuses(&s.s3, &s.asks[0], Way::Prompt, &[]);
    let message = refusal["error"].as_str().unwrap();
    assert!(!message.contains("koto next"), "{message}");
    s.a.next(RAISER, "stay");
    s.record_all(&s.a);
}

/// A machine that got another name still runs the sessions whose steps carry
/// its home's id. Without an id its new name speaks against it, until the next
/// tick writes one.
#[test]
fn a_renamed_machine_keeps_its_sessions() {
    let mut s = scene();
    s.a.home.machine = "a-new".to_string();
    s.a.init(&s.a.answerer());
    s.record_all(&s.a);

    let mut s = scene_without_ids();
    s.a.home.machine = "a-new".to_string();
    s.a.init(&s.a.answerer());
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(message.contains("its log names 'a'"), "{message}");
    assert!(message.contains("`koto next raiser` once"), "{message}");
    s.a.next(RAISER, "stay");
    s.record_all(&s.a);
}

/// A session made on `a`, whose koto home was then copied to a machine with
/// another name: the last step there carries no id, and no further one does
/// until the home has an id of its own. The refusal names both, in the order
/// that gets the answer recorded.
#[test]
fn a_copied_home_on_a_renamed_machine_is_told_to_get_an_id_before_the_next_step() {
    let mut s = scene();
    s.a.take(RAISER);
    s.a.system = "another machine".to_string();
    s.a.home.machine = "a-new".to_string();
    s.a.init(&s.a.answerer());
    s.a.next(RAISER, "stay");
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    let new_id = message.find("`koto session new-home-id`");
    let next = message.find("`koto next raiser` once");
    assert!(new_id.is_some() && new_id < next, "{message}");
    s.a.next(RAISER, "stay");
    assert_eq!(s.a.cant_tell(&s.s3, &s.asks, "unreadable"), message);

    s.a.ok(&["session", "new-home-id"]);
    s.a.next(RAISER, "stay");
    s.record_all(&s.a);
}

/// The same with an id file in order on a system that gives no identifier to
/// check it against: no new id is needed, only a step once the identifier is
/// back.
#[test]
fn a_renamed_machine_with_no_system_identifier_is_told_to_wait_for_it() {
    let mut s = scene();
    s.a.take(RAISER);
    let system = std::mem::take(&mut s.a.system);
    s.a.home.machine = "a-new".to_string();
    s.a.init(&s.a.answerer());
    s.a.next(RAISER, "stay");
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(!message.contains("new-home-id"), "{message}");
    let back = message.find("Once the identifier is back");
    let next = message.find("`koto next raiser` once");
    assert!(back.is_some() && back < next, "{message}");
    s.a.next(RAISER, "stay");
    assert_eq!(s.a.cant_tell(&s.s3, &s.asks, "unreadable"), message);

    s.a.system = system;
    s.a.next(RAISER, "stay");
    s.record_all(&s.a);
}

/// Without an id a context key from another home is enough to leave the place
/// open on both. The session's own machine gets out by taking over the
/// store's copy, and is told so only while that loses nothing.
#[test]
fn without_an_id_another_home_s_write_leaves_it_open_on_both() {
    let s = scene_without_ids();
    s.a.records(&s.asks[0], Way::Prompt);
    s.a.records(&s.asks[1], Way::Typed);
    s.b.take(RAISER);
    s.b.add_key(RAISER, "note.txt");
    let asks = &s.asks;
    let on_b = s.b.cant_tell(&s.s3, asks, "unreadable");
    assert!(on_b.contains("its log names 'a'"), "{on_b}");
    let on_a = s.a.cant_tell(&s.s3, asks, "unreadable");
    let way_out = "`koto session resolve raiser --keep remote`";
    assert!(on_a.contains(way_out), "{on_a}");
    s.a.take(RAISER);
    s.a.records(&asks[2], Way::Program);
}

/// The same with something here that the store lacks: taking over its copy
/// would lose that, so the refusal names no command.
#[test]
fn a_copy_that_would_lose_something_is_sent_to_the_guide() {
    let s = scene_without_ids();
    s.b.take(RAISER);
    s.b.add_key(RAISER, "note.txt");
    let file = s.a.write("own.txt", "own");
    let add = ["context", "add", RAISER, "own.txt", "--from-file", &file];
    let out = s.a.run_env(&[], &[&["--offline"][..], &add].concat());
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    assert!(!message.contains("koto session resolve"), "{message}");
    let guide = "\"Where a person's answer is recorded\"";
    assert!(message.contains(guide), "{message}");
}

/// A version record nobody can read is replaced from the copy that is as the
/// store has it, and the answer is recorded after that.
#[test]
fn a_broken_version_record_is_put_right_from_the_synced_copy() {
    let s = scene_without_ids();
    s.s3.put(&s.key("version.json"), b"{");
    let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
    let way_out = "`koto session resolve raiser --keep local`";
    assert!(message.contains(way_out), "{message}");
    s.a.ok(&["session", "resolve", RAISER, "--keep", "local"]);
    s.record_all(&s.a);
}

/// With a longer log in the store, or a context key this copy lacks, that
/// would throw something away.
#[test]
fn a_broken_version_record_names_no_command_when_the_store_has_more() {
    let guide = "\"Where a person's answer is recorded\"";
    for step in [true, false] {
        let s = scene_without_ids();
        s.b.take(RAISER);
        if step {
            s.b.damage_id();
            s.b.next(RAISER, "stay");
        } else {
            // The key's object and the list of keys, without the log's line.
            let log = s.s3.object(&s.key("koto-raiser.state.jsonl")).unwrap();
            s.b.add_key(RAISER, "note.txt");
            s.s3.put(&s.key("koto-raiser.state.jsonl"), &log);
        }
        s.s3.put(&s.key("version.json"), b"{");
        let message = s.a.cant_tell(&s.s3, &s.asks, "unreadable");
        assert!(!message.contains("koto session resolve"), "{message}");
        assert!(message.contains(guide), "{message}");
    }
}

/// Run `run` with `host`'s commands in `folder` instead of its own.
fn in_folder<T>(host: &mut Host, folder: &Path, run: impl FnOnce(&Host) -> T) -> T {
    let own = std::mem::replace(&mut host.home.ws, folder.to_path_buf());
    let result = run(host);
    host.home.ws = own;
    result
}

/// Make `host`'s copy of `session` and the store's one that an older koto
/// wrote: its header records no place in the store, and its steps no home.
fn as_an_older_koto_wrote_it(s3: &FakeS3, host: &Host, session: &str) {
    let dir = host.home.home.join(".koto/sessions").join(session);
    let file = format!("koto-{session}.state.jsonl");
    let log = std::fs::read_to_string(dir.join(&file)).unwrap();
    let mut lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let store = lines[0]["origin"]["store"].as_object_mut().unwrap();
    store.remove("prefix").expect("a recorded place");
    for line in &mut lines {
        let line = line.as_object_mut().unwrap();
        line.remove("home_id");
        line.remove("home_machine");
    }
    let old: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(dir.join(&file), &old).unwrap();
    let own = fleet_home::workspace_prefix(&host.home.ws);
    s3.put(&format!("{own}/{session}/{file}"), old.as_bytes());
    synced_at(s3, host, session, &own);
}

/// Leave the log of `session` in two places of the store, as an older koto
/// did when it ran the session's commands from two folders: `host` synced it
/// last from the other one.
fn in_two_places(s3: &FakeS3, host: &Host, session: &str) {
    as_an_older_koto_wrote_it(s3, host, session);
    let own = fleet_home::workspace_prefix(&host.home.ws);
    let other = "00000000000000aa";
    for key in s3.keys_under(&format!("{own}/{session}/")) {
        let bytes = s3.object(&key).unwrap();
        s3.put(&key.replacen(&own, other, 1), &bytes);
    }
    synced_at(s3, host, session, other);
}

/// Have `host`'s sync stamp say that it last synced the log it has now with
/// the one under `prefix`.
fn synced_at(s3: &FakeS3, host: &Host, session: &str, prefix: &str) {
    let dir = host.home.home.join(".koto/sessions").join(session);
    let file = format!("koto-{session}.state.jsonl");
    let log = std::fs::read(dir.join(&file)).unwrap();
    let key = format!("{prefix}/{session}/{file}");
    let path = dir.join("cloud-sync.json");
    let mut stamp: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stamp["state_etag"] = json!(s3.etag_of(&key).unwrap().trim_matches('"'));
    stamp["state_key"] = json!(key);
    stamp["state_len"] = json!(log.len());
    stamp["state_sha256"] = json!(fx::packet(&log).trim_start_matches("sha256:"));
    std::fs::write(&path, stamp.to_string()).unwrap();
}

/// A log in two places of the store leaves the place open from any folder but
/// the session's own. The refusal names that folder alone, where the answer can
/// be given at once. A `koto next` there settles it for every folder, but isn't
/// named: if the name was used again there, it could take over another session's
/// log.
#[test]
fn a_log_in_two_places_is_refused_until_the_session_s_own_folder_settles_it() {
    let mut s = scene();
    s.a.take(RAISER);
    let later = WAYS.map(|way| s.a.raise(way));
    let there = s.a.raise(Way::Prompt);
    // The first look at the directive is a step of its own.
    s.a.ok(&["next", RAISER]);
    in_two_places(&s.s3, &s.a, RAISER);
    let elsewhere = tempfile::TempDir::new().unwrap();
    let (s3, own) = (&s.s3, s.a.home.ws.display().to_string());
    let message = in_folder(&mut s.a, elsewhere.path(), |a| {
        a.cant_tell(s3, &s.asks, "unreadable")
    });
    assert_eq!(
        message,
        format!(
            "koto can't tell where 'raiser' runs: its log is in two places of the store. Nothing \
             was recorded. On the machine where it runs, go to {own} and answer there"
        )
    );
    s.a.records(&there, Way::Prompt);
    s.a.ok(&["next", RAISER]);
    in_folder(&mut s.a, elsewhere.path(), |a| {
        for (ask, way) in later.iter().zip(WAYS) {
            a.records(ask, way);
        }
    });
}

/// The folder a refusal names may be gone, or on another machine. The message
/// says so. Made again, even empty, it takes the answer. From there the session
/// can get another folder too.
#[test]
fn a_log_in_two_places_whose_folder_is_gone_says_what_to_do() {
    let mut s = scene();
    s.a.take(RAISER);
    let there = s.a.raise(Way::Typed);
    in_two_places(&s.s3, &s.a, RAISER);
    let own = s.a.home.ws.clone();
    std::fs::remove_dir_all(&own).unwrap();
    let new = tempfile::TempDir::new().unwrap();
    let s3 = &s.s3;
    let message = in_folder(&mut s.a, new.path(), |a| {
        a.cant_tell(s3, &s.asks, "unreadable")
    });
    assert_eq!(
        message,
        format!(
            "koto can't tell where 'raiser' runs: its log is in two places of the store. Nothing \
             was recorded. There is no folder {} on this machine. If this is the machine where it \
             runs, make that folder again, even an empty one, and answer there. If it runs on \
             another machine, answer there, in that folder",
            own.display()
        )
    );
    std::fs::create_dir(&own).unwrap();
    s.a.records(&there, Way::Typed);
    let to = new.path().to_str().unwrap();
    s.a.ok(&["session", "update", RAISER, "--execution-dir", to]);
    // Not `remove_dir`: a koto built for coverage leaves its profile in the
    // folder it runs in.
    std::fs::remove_dir_all(&own).unwrap();
    let elsewhere = tempfile::TempDir::new().unwrap();
    in_folder(&mut s.a, elsewhere.path(), |a| {
        for (ask, way) in s.asks.iter().zip(WAYS) {
            a.records(ask, way);
        }
    });
}

/// The folder of a session that has ended still takes the answer.
#[test]
fn a_log_of_an_ended_session_in_two_places_sends_to_its_folder_too() {
    let mut s = scene();
    s.a.take(RAISER);
    for _ in 0..2 {
        s.a.next(RAISER, "go");
    }
    in_two_places(&s.s3, &s.a, RAISER);
    let elsewhere = tempfile::TempDir::new().unwrap();
    let (s3, own) = (&s.s3, s.a.home.ws.display().to_string());
    let message = in_folder(&mut s.a, elsewhere.path(), |a| {
        a.cant_tell(s3, &s.asks, "unreadable")
    });
    let end = format!("On the machine where it runs, go to {own} and answer there");
    assert!(message.ends_with(&end), "{message}");
    s.record_all(&s.a);
}

/// A question can be on a machine that lacks its session's log. With no log
/// in the store under this folder either, nothing says where it runs.
#[test]
fn a_question_whose_session_s_log_is_nowhere_is_refused() {
    let mut s = scene();
    let dir = s.b.home.home.join(".koto/sessions").join(RAISER);
    std::fs::remove_file(dir.join("koto-raiser.state.jsonl")).unwrap();
    let elsewhere = tempfile::TempDir::new().unwrap();
    let s3 = &s.s3;
    let message = in_folder(&mut s.b, elsewhere.path(), |b| {
        b.cant_tell(s3, &s.asks, "unreadable")
    });
    assert_eq!(
        message,
        "koto can't tell where 'raiser' runs: the question is on this machine, but the session's \
         log is neither here nor in the store under this folder. Nothing was recorded. Answer on \
         the machine where it runs, from the session's own folder. The question was raised on \
         machine 'a'"
    );

    // A name in the question that can't be a machine's is left out.
    for ask in &s.asks {
        let file = dir.join("ctx/koto/decisions").join(&ask.id);
        let question = std::fs::read_to_string(&file).unwrap();
        let named = question.replace(r#""machine":"a""#, r#""machine":"a b""#);
        assert_ne!(named, question);
        std::fs::write(&file, named).unwrap();
    }
    let message = in_folder(&mut s.b, elsewhere.path(), |b| {
        b.cant_tell(s3, &s.asks, "unreadable")
    });
    assert!(!message.contains("a b"), "{message}");
}

/// The usual session has one place in the store, which its header records, or
/// its folder tells when an older koto started it. Its questions are answered
/// from any folder of its machine with no `koto next` before.
#[test]
fn a_session_in_one_place_is_answered_from_any_folder() {
    for older in [false, true] {
        let mut s = scene();
        s.a.take(RAISER);
        if older {
            as_an_older_koto_wrote_it(&s.s3, &s.a, RAISER);
        }
        let elsewhere = tempfile::TempDir::new().unwrap();
        in_folder(&mut s.a, elsewhere.path(), |a| {
            for (ask, way) in s.asks.iter().zip(WAYS) {
                a.records(ask, way);
            }
        });
    }
}
