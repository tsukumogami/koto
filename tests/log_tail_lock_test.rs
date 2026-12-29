//! The cut of an unfinished last line replaces the log's file, and a tick on
//! a batching state holds a lock on that file (koto#1368): the lock moves
//! with the log, and nobody else cuts a log that is locked.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[allow(dead_code)]
#[path = "support/log_tail.rs"]
mod log_tail;
#[allow(dead_code)]
#[path = "support/push_fixture.rs"]
mod push_fixture;

use koto::engine::persistence::append_event_idempotent;
use koto::engine::types::EventPayload;
use log_tail::*;
use push_fixture::*;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

/// A batching state whose action and gate are commands, so a test can do
/// something before and after the tick's next write.
const PARENT: &str = r#"---
name: batch-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
    default_action:
      command: 'sh action.sh'
    gates:
      done:
        type: children-complete
      after:
        type: command
        command: 'sh gate.sh'
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          gates.done.all_complete: true
  summarize:
    terminal: true
---

## plan

Plan the batch.

## summarize

Summarize results.
"#;

const CHILD: &str = r#"---
name: batch-child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      done:
        type: enum
        required: true
        values: [yes]
    transitions:
      - target: finished
        when:
          done: yes
  finished:
    terminal: true
---

## work

Work.

## finished

Finished.
"#;

const NEXT: &[&str] = &["next", "s", "--no-cleanup"];

/// A local batch parent `s` that hasn't ticked yet.
struct Parent(Fixture);

impl Parent {
    /// `action` and `gate` are the bodies of the two commands. In them `koto`
    /// is the binary under test on this home, `$LOG` the parent's log, and
    /// each command's body runs in the first tick only.
    fn new(action: &str, gate: &str) -> Self {
        let f = Fixture::new();
        let ws = f.host.ws.clone();
        std::fs::write(ws.join("batch.md"), PARENT).unwrap();
        std::fs::write(ws.join("child.md"), CHILD).unwrap();
        std::fs::write(ws.join("half"), HALF).unwrap();
        for (name, body) in [("action", action), ("gate", gate)] {
            let script = format!(
                "[ -e ran-{name} ] && exit 0\n: > ran-{name}\n\
                 export HOME='{}' XDG_CACHE_HOME='{}' KOTO_SESSION_BACKEND=local\n\
                 LOG='{}'\nkoto() {{ '{}' \"$@\"; }}\n{body}\nexit 0\n",
                f.host.home.display(),
                f.host.cache.display(),
                Fixture::session_dir_on(&f.host, "s")
                    .join("koto-s.state.jsonl")
                    .display(),
                koto_command::koto_bin().display(),
            );
            std::fs::write(ws.join(format!("{name}.sh")), script).unwrap();
        }
        let p = Parent(f);
        let out = p.koto(&["init", "s", "--template", "batch.md"], &[]);
        assert!(out.status.success(), "{}", describe(&out));
        p
    }

    fn koto(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let env = [LOCAL, extra].concat();
        self.0.koto_on(&self.0.host, args, &env)
    }

    fn log(&self) -> Vec<u8> {
        self.0.local_log("s")
    }

    /// What a command of the tick wrote to `name` in the workspace.
    fn wrote(&self, name: &str) -> String {
        let bytes = std::fs::read(self.0.host.ws.join(name)).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Each event's `seq` is one more than that of the event before it.
#[track_caller]
fn assert_in_sequence(log: &[u8]) {
    let events = lines(log);
    for (i, event) in events[1..].iter().enumerate() {
        assert_eq!(event["seq"], i as u64 + 1, "{events:#?}");
    }
}

/// A half line turns up while a tick on a batching state runs. The tick's own
/// next write cuts it and the tick goes on. The lock is still the tick's
/// then: a second `koto next` is refused, and goes through once the tick has
/// ended. The tick doesn't lift the mark it wrote.
#[test]
fn a_tick_cuts_a_half_line_in_its_middle_and_keeps_its_lock() {
    let p = Parent::new(
        "cat half >> \"$LOG\"",
        "cp \"$LOG\" during\n(unset KOTO_TICK_SESSION; koto next s --no-cleanup) > second 2>&1",
    );
    let before = p.log();
    let out = p.koto(NEXT, &[]);
    let text = describe(&out);
    assert!(out.status.success(), "{text}");

    let log = p.log();
    assert_in_sequence(&log);
    let mark = of_type(&log, "log_tail_cut");
    assert_eq!(mark.len(), 1, "{text}");
    assert_eq!(mark[0]["payload"]["bytes"], HALF.len());
    assert!(log.starts_with(&before));
    assert!(of_type(&log, "log_tail_seen").is_empty(), "{text}");
    // The cut came before the second tick.
    let during = std::fs::read(p.0.host.ws.join("during")).unwrap();
    assert_eq!(of_type(&during, "log_tail_cut").len(), 1);
    let second = p.wrote("second");
    assert!(second.contains("concurrent_tick"), "{second}");

    let out = p.koto(NEXT, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    assert_in_sequence(&p.log());
}

/// The same with a half line before each of two writes: each cut hands the
/// lock on, and both end with the tick.
#[test]
fn a_tick_that_cuts_twice_still_holds_its_lock() {
    let p = Parent::new(
        "cat half >> \"$LOG\"",
        "cat half >> \"$LOG\"\n(unset KOTO_TICK_SESSION; koto next s --no-cleanup) > second 2>&1",
    );
    let out = p.koto(NEXT, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let second = p.wrote("second");
    assert!(second.contains("concurrent_tick"), "{second}");

    // Whether the first tick wrote again after its gate or not, the next one
    // does.
    let data = r#"{"tasks":[{"name":"a"}]}"#;
    let out = p.koto(&[NEXT, &["--with-data", data]].concat(), &[]);
    assert!(out.status.success(), "{}", describe(&out));
    assert_in_sequence(&p.log());
    assert_eq!(of_type(&p.log(), "log_tail_cut").len(), 2);
}

/// A command that a tick runs can't cut the log its tick has locked. It fails
/// at once, changes nothing, and isn't told to wait for the tick it is in.
#[test]
fn a_command_inside_the_tick_fails_at_once_and_is_not_told_to_wait() {
    let p = Parent::new(
        "cat half >> \"$LOG\"\ncp \"$LOG\" before\n\
         koto context add s note.md --from-file note.txt > inside 2>&1\n\
         echo \"exit $?\" >> inside\ncmp \"$LOG\" before >> inside && echo same >> inside",
        "",
    );
    let out = p.koto(NEXT, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let inside = p.wrote("inside");
    assert!(
        inside.contains("the `koto next` that runs this command holds the log"),
        "{inside}"
    );
    assert!(inside.contains("exit 3\n"), "{inside}");
    assert!(inside.ends_with("same\n"), "{inside}");
    assert!(!inside.to_lowercase().contains("has ended"), "{inside}");
    assert!(!inside.to_lowercase().contains("again"), "{inside}");
    assert_in_sequence(&p.log());
}

/// A command of somebody else during the tick changes nothing either, and is
/// told what it waits for. Once the log is free it cuts and writes.
#[test]
fn nobody_cuts_a_log_that_another_process_has_locked() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.end_in(HALF);
        let torn = s.log();
        let tick = hold_exclusive(&s.log_path());
        let out = s.koto(ADD);
        let text = describe(&out);
        assert_eq!(out.status.code(), Some(3), "{text}");
        assert!(text.contains("once that one has ended"), "{text}");
        assert_same_log(&s.log(), &torn, &text);
        drop(tick);

        s.ok(ADD);
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    }
}

/// No room for a second log: the add fails, the log keeps its unfinished line
/// byte for byte, and nothing says that it was repaired.
#[test]
fn a_cut_with_no_room_for_the_new_file_leaves_the_log_alone() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let whole = s.log().len() as u64;
        s.end_in(HALF);
        let torn = s.log();
        let out = s.koto_with_room(ADD, whole);
        let text = describe(&out);
        assert!(!out.status.success(), "{text}");
        assert!(text.contains("the log is as it was"), "{text}");
        assert!(!text.contains("were cut off"), "{text}");
        assert_same_log(&s.log(), &torn, &text);

        s.ok(ADD);
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    }
}

/// The file a killed cut leaves beside the log is no log: nothing lists it as
/// a session and no push sends it.
#[test]
fn the_new_file_of_a_killed_cut_is_neither_read_nor_sent() {
    let s = Session::new(true);
    let files = || -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(s.log_path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    s.end_in(HALF);
    let before = files();
    let out = s.koto_env(ADD, &[("KOTO_TEST_LOG_CUT_FAULT", "before-rename")]);
    assert_eq!(out.status.code(), Some(86), "{}", describe(&out));
    let left: Vec<_> = files()
        .into_iter()
        .filter(|n| !before.contains(n) && n.contains("state.jsonl"))
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");

    s.ok(ADD);
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_eq!(s.f.bucket_log("s").unwrap(), s.log());
    let sent = s.f.s3.keys();
    assert!(!sent.iter().any(|k| k.contains(&left[0])), "{sent:?}");
}

fn context_removed() -> EventPayload {
    EventPayload::ContextRemoved {
        key: "k".to_string(),
        writer: None,
    }
}

fn append_once(log: &Path) {
    append_event_idempotent(
        log,
        &context_removed(),
        "2026-01-01T00:00:00Z",
        "plan",
        Some("h"),
    )
    .unwrap();
}

/// Equal idempotent appends wait for the log's lock while its file is
/// replaced by a cut. They go on with the new file, so the event is in it
/// once. The holder's own cut doesn't stand in its own way.
#[test]
fn equal_idempotent_appends_around_a_cut_write_one_event() {
    let s = Session::new(false);
    s.end_in(HALF);
    let log = s.log_path();
    let held = hold_exclusive(&log);
    let waiters: Vec<_> = (0..2)
        .map(|_| {
            let log = log.clone();
            std::thread::spawn(move || append_once(&log))
        })
        .collect();
    // Long enough for both to be in their wait. The file they wait for then
    // makes way for another, as in a cut. Nothing tells this test that they
    // wait: a thread that starts later than this finds the new file at once,
    // and the test passes without having checked a waiter.
    std::thread::sleep(Duration::from_millis(300));
    let there = log.with_file_name("new");
    std::fs::copy(&log, &there).unwrap();
    std::fs::rename(&there, &log).unwrap();
    drop(held);
    for w in waiters {
        w.join().unwrap();
    }
    assert_eq!(of_type(&s.log(), "context_removed").len(), 1);
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_in_sequence(&s.log());
}
