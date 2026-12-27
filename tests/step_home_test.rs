//! The koto home a session's steps name on their own lines in its log: which
//! events are steps, who makes the home's id for them, and what keeps the
//! lines as they are.
//!
//! Every test runs scratch homes against one in-process endpoint from
//! `support/fake_s3.rs`. `KOTO_TEST_SYSTEM_ID`, which only a debug build
//! reads, stands in for the operating system's identifier.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/fleet_home.rs"]
mod fleet_home;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeSet;
use std::path::PathBuf;

use fake_s3::FakeS3;
use fleet_home::{Home, Out, BUCKET};
use serde_json::{json, Value};

/// Every kind of step a tick can write: `start` runs an action and a gate,
/// stays on `stay` and moves on `go`.
const WORK: &str = r#"---
name: step-home-demo
version: "1.0"
initial_state: start
states:
  start:
    default_action:
      command: "true"
    gates:
      ok:
        type: command
        command: "true"
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: middle
        when:
          choice: go
          gates.ok.exit_code: 0
      - target: start
        when:
          choice: stay
          gates.ok.exit_code: 0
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

/// The events that say a session was started, imported or carried on.
const STEPS: [&str; 11] = [
    "workflow_initialized",
    "session_imported",
    "session_absorbed",
    "anchor_started",
    "transitioned",
    "directed_transition",
    "rewound",
    "evidence_submitted",
    "gate_evaluated",
    "default_action_executed",
    "instructions_delivered",
];

/// One koto home on a machine of its own.
struct Host {
    home: Home,
    system: String,
}

impl Host {
    fn new(s3: &FakeS3, machine: &str) -> Self {
        Host {
            home: Home::new(s3, machine),
            system: format!("system of {machine}"),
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

    fn init(&self, name: &str) -> Out {
        self.ok(&["init", name, "--template", &self.write("work.md", WORK)])
    }

    fn choose(&self, name: &str, choice: &str) -> Out {
        let data = json!({ "choice": choice }).to_string();
        self.ok(&["next", name, "--with-data", &data])
    }

    fn file(&self) -> PathBuf {
        self.home.home.join(".koto/home-id.json")
    }

    /// The id the file names, or `None` when there is no file.
    fn id(&self) -> Option<String> {
        let stored = std::fs::read_to_string(self.file()).ok()?;
        let stored: Value = serde_json::from_str(&stored).unwrap();
        Some(stored["home_id"].as_str().unwrap().to_string())
    }

    fn log_path(&self, session: &str) -> PathBuf {
        let dir = self.home.home.join(".koto/sessions").join(session);
        dir.join(format!("koto-{session}.state.jsonl"))
    }

    /// The event lines of `session`'s log here, byte for byte.
    fn lines(&self, session: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.log_path(session)).unwrap();
        log.lines().skip(1).map(str::to_string).collect()
    }

    fn events(&self, session: &str) -> Vec<Value> {
        let lines = self.lines(session);
        lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// The home and machine `event`'s line names.
fn home_of(event: &Value) -> Option<(&str, &str)> {
    let id = event.get("home_id").map(|v| v.as_str().unwrap());
    let machine = event.get("home_machine").map(|v| v.as_str().unwrap());
    assert_eq!(id.is_some(), machine.is_some(), "one without the other");
    id.zip(machine)
}

fn is_step(event: &Value) -> bool {
    STEPS.contains(&event["type"].as_str().unwrap())
}

/// The kinds of step in `events`, each of which names `home`; every other
/// event names none.
fn steps_in(events: &[Value], home: Option<(&str, &str)>) -> BTreeSet<String> {
    let mut kinds = BTreeSet::new();
    for event in events {
        if is_step(event) {
            assert_eq!(home_of(event), home, "{event}");
            kinds.insert(event["type"].as_str().unwrap().to_string());
        } else {
            assert_eq!(home_of(event), None, "{event}");
        }
    }
    kinds
}

fn kinds(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// The start of a session and everything `koto next` and `koto rewind` write
/// to carry it on name this home and its machine. A context key, the child
/// list and a change of folder don't.
#[test]
fn every_step_names_the_home_it_was_taken_in() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.ok(&["next", "s"]);
    h.choose("s", "stay");
    h.ok(&["next", "s", "--to", "middle"]);
    h.ok(&["rewind", "s"]);
    let note = h.write("note.txt", "note");
    h.ok(&["context", "add", "s", "note.txt", "--from-file", &note]);
    h.ok(&[
        "init",
        "c",
        "--parent",
        "s",
        "--template",
        &h.write("work.md", WORK),
    ]);
    let moved = fleet_home::mk(h.home.ws.join("moved"));
    h.ok(&[
        "session",
        "update",
        "s",
        "--execution-dir",
        moved.to_str().unwrap(),
    ]);

    let events = h.events("s");
    let id = h.id().expect("the first step made the home's id");
    let seen = steps_in(&events, Some((&id, "a")));
    let others = kinds(&["session_imported", "session_absorbed", "anchor_started"]);
    assert_eq!(seen, &kinds(&STEPS) - &others);
    for other in ["context_added", "execution_dir_changed"] {
        assert!(events.iter().any(|e| e["type"] == other), "no {other}");
    }
}

/// Each of the four commands makes the id of a home that has none when it
/// writes its first step, and that step carries it.
#[test]
fn the_first_step_makes_the_home_s_id() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    let named_by_last_step = |h: &Host, session: &str| {
        let id = h.id().expect("no id was made");
        let events = h.events(session);
        let last = events.iter().rfind(|e| is_step(e)).unwrap();
        assert_eq!(home_of(last), Some((id.as_str(), "a")), "{last}");
        std::fs::remove_file(h.file()).unwrap();
    };
    assert_eq!(h.id(), None);
    h.init("s");
    named_by_last_step(&h, "s");
    h.choose("s", "go");
    named_by_last_step(&h, "s");
    h.ok(&["rewind", "s"]);
    named_by_last_step(&h, "s");

    let from = h.home.ws.clone();
    h.home.ws = fleet_home::mk(from.parent().unwrap().join("ws-other"));
    h.ok(&["session", "import", "s", "--from", from.to_str().unwrap()]);
    named_by_last_step(&h, "s");
}

/// `koto session start` and an anchor's opening write the id the home has,
/// and make none; a command that is refused makes none either.
#[test]
fn the_other_starts_write_an_id_and_make_none() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let template = h.write("work.md", WORK);
    let start = |name: &str, parent: &str| {
        let who = ["--parent", parent, "--needs-agent", "--role", "worker"];
        let what = ["--template", &template, "--inputs", "{}"];
        h.ok(&[&["session", "start", name][..], &who, &what].concat());
        h.events(name)
    };
    let without = h.home_anchor("one");
    steps_in(&h.events(&without), None);
    steps_in(&start("r1", &without), None);
    assert_eq!(h.id(), None);
    let refused = h.run_env(&[], &["init", "s", "--template", "no-such-file.md"]);
    assert_ne!(refused.code, Some(0));
    let refused = h.run_env(&[], &["next", "no-such-session"]);
    assert_ne!(refused.code, Some(0));
    assert_eq!(h.id(), None);

    h.init("s");
    let id = h.id().unwrap();
    let home = Some((id.as_str(), "a"));
    let started = kinds(&["workflow_initialized"]);
    let with = h.home_anchor("two");
    let opened = kinds(&["workflow_initialized", "anchor_started"]);
    assert!(steps_in(&h.events(&with), home).is_superset(&opened));
    assert!(steps_in(&start("r2", &with), home).is_superset(&started));
}

impl Host {
    /// The anchor a harness session opens here.
    fn home_anchor(&self, harness: &str) -> String {
        let system = ("KOTO_TEST_SYSTEM_ID", self.system.as_str());
        self.home.anchor(harness, &[system])
    }
}

/// A home whose id can't be used or made takes its steps without one: the
/// commands succeed and print nothing about it.
#[test]
fn a_step_goes_on_without_an_id_and_says_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let id = h.id().unwrap();
    let stored = std::fs::read_to_string(h.file()).unwrap();
    let before = h.events("s").len();
    let quiet = |h: &Host| {
        for out in [h.choose("s", "stay"), h.ok(&["rewind", "s"])] {
            assert!(!out.stderr.contains("home"), "{}", out.stderr);
        }
    };

    let own = std::mem::replace(&mut h.system, "another machine".into());
    quiet(&h);
    h.system = String::new();
    quiet(&h);
    h.system = own;
    std::fs::write(h.file(), "{").unwrap();
    quiet(&h);
    // Nothing can be made where a directory is in the way.
    std::fs::remove_file(h.file()).unwrap();
    std::fs::create_dir(h.file()).unwrap();
    quiet(&h);
    let events = h.events("s");
    assert!(!steps_in(&events[before..], None).is_empty());

    std::fs::remove_dir(h.file()).unwrap();
    std::fs::write(h.file(), stored).unwrap();
    let before = events.len();
    h.choose("s", "stay");
    steps_in(&h.events("s")[before..], Some((&id, "a")));
}

/// An agent session's hook opens its anchor, so that goes on without an id
/// too, and says and makes nothing.
#[test]
fn an_anchor_opens_without_an_id_and_says_nothing() {
    let s3 = FakeS3::start(BUCKET);
    let mut h = Host::new(&s3, "a");
    h.init("s");
    let id = h.id().unwrap();
    let stored = std::fs::read_to_string(h.file()).unwrap();
    let anchor = h.home_anchor("one");
    let resume = |h: &Host| {
        let before = h.events(&anchor).len();
        let harness = "--harness-session=one";
        let out = h.ok(&["session", "anchor", "open", harness, "--source=resume"]);
        assert_eq!(out.stderr, "");
        let events = h.events(&anchor);
        assert!(events.len() > before);
        events[before..].to_vec()
    };
    let named = kinds(&["anchor_started"]);
    assert_eq!(steps_in(&resume(&h), Some((&id, "a"))), named);

    let own = std::mem::replace(&mut h.system, "another machine".into());
    assert_eq!(steps_in(&resume(&h), None), named);
    h.system = own;
    std::fs::write(h.file(), "{").unwrap();
    assert_eq!(steps_in(&resume(&h), None), named);
    std::fs::remove_file(h.file()).unwrap();
    assert_eq!(steps_in(&resume(&h), None), named);
    assert_eq!(h.id(), None);
    std::fs::create_dir(h.file()).unwrap();
    assert_eq!(steps_in(&resume(&h), None), named);

    std::fs::remove_dir(h.file()).unwrap();
    std::fs::write(h.file(), stored).unwrap();
    assert_eq!(steps_in(&resume(&h), Some((&id, "a"))), named);
}

/// A koto root nothing can be written in costs a tick only the id: it
/// succeeds, prints what it always prints, and leaves nothing behind in the
/// root. The next tick after that makes the id.
#[test]
fn a_tick_goes_on_while_the_root_cant_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    // Makes what else a tick keeps in the root.
    let usual = h.choose("s", "stay");
    let root = h.file().parent().unwrap().to_path_buf();
    let mode = |mode| {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let names = || -> BTreeSet<_> {
        let entries = std::fs::read_dir(&root).unwrap();
        entries.map(|e| e.unwrap().file_name()).collect()
    };
    std::fs::remove_file(h.file()).unwrap();
    let (kept, before) = (names(), h.events("s").len());

    mode(0o555);
    let writable = std::fs::write(root.join("probe"), "").is_ok();
    let data = json!({ "choice": "stay" }).to_string();
    let out = h.run_env(&[], &["next", "s", "--with-data", &data]);
    mode(0o755);
    if writable {
        eprintln!("skipped: this user writes into a directory with mode 0555");
        return;
    }
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.stderr, usual.stderr);
    assert_eq!(names(), kept);
    let events = h.events("s");
    let steps = steps_in(&events[before..], None);
    assert!(steps.contains("evidence_submitted"), "{steps:?}");

    h.choose("s", "stay");
    let id = h.id().expect("the next tick made the id");
    let steps = steps_in(&h.events("s")[events.len()..], Some((&id, "a")));
    assert!(steps.contains("evidence_submitted"), "{steps:?}");
}

/// Two first ticks at once in a home with no id, each on a session of its
/// own: every step of both names the id the home keeps, never one that was
/// made at the same moment and lost.
///
/// The two really have to race for a wrong id to show, so one green run is no
/// proof: a step that used the id it had just made could get past all rounds.
#[test]
fn two_first_ticks_at_once_name_one_id() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let template = h.write("work.md", WORK);
    let data = json!({ "choice": "stay" }).to_string();
    let names = ["s0", "s1"];
    let run = |args: &[&str]| {
        let out = h.run_env(&[("KOTO_SESSION_BACKEND", "local")], args);
        let said = format!("{args:?}\n{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.code, Some(0), "{said}");
    };
    for name in names {
        run(&["init", name, "--template", &template]);
    }
    // The two only race when both find no id, so they get many chances.
    for round in 0..20 {
        std::fs::remove_file(h.file()).unwrap();
        let before = names.map(|name| h.events(name).len());
        let start = std::sync::Barrier::new(names.len());
        std::thread::scope(|threads| {
            for name in names {
                let (run, start, data) = (&run, &start, &data);
                threads.spawn(move || {
                    start.wait();
                    run(&["next", name, "--with-data", data]);
                });
            }
        });
        let id = h.id().expect("no id was made");
        for (name, before) in names.iter().zip(before) {
            let steps = steps_in(&h.events(name)[before..], Some((&id, "a")));
            assert!(steps.contains("evidence_submitted"), "{round}: {steps:?}");
        }
    }
}

/// An invalid machine name is said once by the command that is about it, and
/// never by a step.
#[test]
fn a_step_doesnt_warn_about_the_machine_s_name() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    let data = json!({ "choice": "stay" }).to_string();
    let local = ("KOTO_SESSION_BACKEND", "local");
    h.run_env(
        &[local],
        &["init", "l", "--template", &h.write("w.md", WORK)],
    );
    let out = h.run_env(
        &[local, ("KOTO_MACHINE_NAME", "not a name!")],
        &["next", "l", "--with-data", &data],
    );
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    assert!(!out.stderr.contains("KOTO_MACHINE_NAME"), "{}", out.stderr);
    let events = h.events("l");
    assert_eq!(home_of(events.last().unwrap()).unwrap().0, h.id().unwrap());
}

/// Another home that takes the session's log from the store, and an import
/// of it, keep every line as it was. Each adds its own steps after them.
#[test]
fn a_log_that_moves_keeps_its_lines() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.init("s");
    a.choose("s", "stay");
    let taken = a.lines("s");

    let mut b = a.beside(&s3, "b");
    b.choose("s", "stay");
    let lines = b.lines("s");
    assert_eq!(lines[..taken.len()], taken);
    let (id_a, id_b) = (a.id().unwrap(), b.id().unwrap());
    assert_ne!(id_a, id_b);
    let events = b.events("s");
    steps_in(&events[..taken.len()], Some((&id_a, "a")));
    let added = steps_in(&events[taken.len()..], Some((&id_b, "b")));
    assert!(added.contains("evidence_submitted"), "{added:?}");

    let from = b.home.ws.clone();
    b.home.ws = fleet_home::mk(b.home.home.join("ws-import"));
    b.ok(&[
        "session",
        "import",
        "s",
        "--as",
        "i",
        "--from",
        from.to_str().unwrap(),
    ]);
    let imported = b.lines("i");
    assert_eq!(imported[..lines.len()], lines);
    let added = steps_in(&b.events("i")[lines.len()..], Some((&id_b, "b")));
    assert!(added.contains("session_imported"), "{added:?}");
}

/// Steps that were taken without an id stay without one when another home
/// imports them: only the import's own line names that home.
#[test]
fn an_import_gives_old_steps_no_id() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    // A home whose id file is damaged writes no id.
    fleet_home::mk(a.home.home.join(".koto"));
    std::fs::write(a.file(), "{").unwrap();
    a.init("s");
    a.choose("s", "stay");
    let taken = a.lines("s");
    let old: Vec<String> = steps_in(&a.events("s"), None).into_iter().collect();
    assert!(old.contains(&"evidence_submitted".to_string()), "{old:?}");

    let mut b = a.beside(&s3, "b");
    let from = b.home.ws.clone();
    b.home.ws = fleet_home::mk(b.home.home.join("ws-import"));
    let from = from.to_str().unwrap();
    b.ok(&["session", "import", "s", "--as", "i", "--from", from]);

    assert_eq!(b.lines("i")[..taken.len()], taken);
    let events = b.events("i");
    let id = b.id().unwrap();
    let named: Vec<_> = events.iter().filter(|e| home_of(e).is_some()).collect();
    assert_eq!(named.len(), 1, "{named:?}");
    assert_eq!(named[0]["type"], "session_imported");
    assert_eq!(home_of(named[0]), Some((id.as_str(), "b")));
}

/// The two fields are on the line alone: koto reads the same events from the
/// log as from one without them.
#[test]
fn the_events_koto_reads_are_the_same_without_the_home() {
    use koto::engine::persistence::read_events;
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    h.init("s");
    h.choose("s", "stay");
    let log = std::fs::read_to_string(h.log_path("s")).unwrap();
    let mut bare = String::new();
    let mut taken_off = 0;
    for line in log.lines() {
        let mut line: Value = serde_json::from_str(line).unwrap();
        let fields = line.as_object_mut().unwrap();
        taken_off += usize::from(fields.remove("home_id").is_some());
        fields.remove("home_machine");
        bare.push_str(&format!("{line}\n"));
    }
    assert!(taken_off > 1, "{log}");
    let (with, without) = (h.log_path("s"), h.home.ws.join("bare.jsonl"));
    std::fs::write(&without, bare).unwrap();
    assert_eq!(
        read_events(&with).unwrap().1,
        read_events(&without).unwrap().1
    );
}

const CHILD: &str = r#"---
name: step-home-child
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
name: step-home-parent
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

/// A failed child that its parent's tick retries is rewound by the parent's
/// koto: the child's step names the home that tick ran in.
#[test]
fn a_retried_child_s_step_names_the_parent_s_home() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3, "a");
    a.write("child.md", CHILD);
    a.ok(&["init", "p", "--template", &a.write("parent.md", PARENT)]);
    let tasks = json!({ "tasks": [{ "name": "c", "waits_on": [], "vars": {} }] });
    let next = |h: &Host, name: &str, data: Value| {
        h.ok(&[
            "next",
            name,
            "--no-cleanup",
            "--with-data",
            &data.to_string(),
        ])
    };
    next(&a, "p", tasks);
    let id_a = a.id().unwrap();
    let spawned = steps_in(&a.events("p.c"), Some((&id_a, "a")));
    assert!(spawned.contains("workflow_initialized"), "{spawned:?}");
    next(&a, "p.c", json!({ "marker": "fail" }));
    a.ok(&["next", "p", "--no-cleanup"]);
    let before = a.events("p.c").len();

    let b = a.beside(&s3, "b");
    next(&b, "p", json!({ "retry_failed": { "children": ["c"] } }));
    let id_b = b.id().unwrap();
    let added = steps_in(&b.events("p.c")[before..], Some((&id_b, "b")));
    assert!(added.contains("rewound"), "{added:?}");
}

/// A session in a local store names its home as well.
#[test]
fn a_local_session_s_steps_name_the_home_too() {
    let s3 = FakeS3::start(BUCKET);
    let h = Host::new(&s3, "a");
    let local = [("KOTO_SESSION_BACKEND", "local")];
    let template = h.write("work.md", WORK);
    let out = h.run_env(&local, &["init", "s", "--template", &template]);
    assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    let id = h.id().unwrap();
    let steps = steps_in(&h.events("s"), Some((&id, "a")));
    assert!(steps.contains("workflow_initialized"), "{steps:?}");
}
