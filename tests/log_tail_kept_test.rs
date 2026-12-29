//! What a mark for a cut line does for the run that holds it (koto#1368):
//! which command lifts it, which runs it no longer speaks for, and that no
//! removal by rule takes a run whose log is missing a piece.
//!
//! The sweep in a parent's terminal tick is covered through `koto workspace
//! prune`, which runs the same walk: a parent with children is kept, so the
//! tick's own sweep finds none.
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

use log_tail::*;
use push_fixture::*;
use serde_json::Value;
use std::process::Output;
use std::time::{Duration, SystemTime};

/// One second of retention, so a test can wait it out.
const FAST: &[(&str, &str)] = &[
    ("KOTO_RETENTION_KEEP", "1s"),
    ("KOTO_RETENTION_IDLE_PERIOD", "1h"),
    ("KOTO_RETENTION_STALE_AFTER", "2h"),
];

fn settle() {
    std::thread::sleep(Duration::from_millis(1300));
}

fn seq_of_last(log: &[u8]) -> u64 {
    lines(log).last().unwrap()["seq"].as_u64().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A finished run whose log ends in an unfinished line; with `cut`, a flush
/// has put the mark in its place.
fn finished(cloud: bool, cut: bool) -> Session {
    let s = Session::new(cloud);
    s.finish();
    s.end_in(HALF);
    if cut {
        s.ok(&["session", "flush", "s"]);
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    }
    s
}

// ===== The cut and its mark are one step =====

#[test]
fn a_kill_around_the_rename_leaves_the_line_or_its_mark() {
    for cloud in BOTH {
        for (at, marked) in [("before-rename", false), ("after-rename", true)] {
            let s = Session::new(cloud);
            let whole = s.log();
            s.end_in(HALF);
            let torn = s.log();
            let out = s.koto_env(ADD, &[("KOTO_TEST_LOG_CUT_FAULT", at)]);
            assert_eq!(out.status.code(), Some(86), "{at}: {}", describe(&out));
            if marked {
                assert!(s.log().starts_with(&whole), "{at}");
                assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1, "{at}");
            } else {
                assert_same_log(&s.log(), &torn, at);
            }
            // Either way the next write leaves exactly one mark.
            s.ok(ADD);
            assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1, "{at}");
            assert_eq!(of_type(&s.log(), "context_added").len(), 1, "{at}");
        }
    }
}

/// The disk is full: the file that would hold the whole lines and the mark
/// can't be written, so the log keeps its unfinished line. A flush of a local
/// session writes nothing else, so nothing but the cut can fail.
#[test]
fn a_cut_that_can_not_be_written_changes_nothing() {
    let s = Session::new(false);
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto_with_room(&["session", "flush", "s"], 0);
    assert!(!out.status.success(), "{}", describe(&out));
    assert_same_log(&s.log(), &torn, &describe(&out));
}

/// The folder is opened to sync the log's new name, and one this user can't
/// read can't be. The new log is in place by then, so the command still
/// succeeds, its event is there once, and stderr names what a power loss could
/// undo.
#[test]
fn a_cut_whose_folder_can_not_be_synced_stands_and_warns() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid takes no arguments and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root can read every folder");
        return;
    }
    for (args, added) in [(ADD, 1), (&["session", "flush", "s"][..], 0)] {
        let s = Session::new(false);
        s.end_in(HALF);
        let folder = s.log_path().parent().unwrap().to_path_buf();
        let mode = |m| std::fs::set_permissions(&folder, PermissionsExt::from_mode(m)).unwrap();
        mode(0o300);
        let out = s.koto(args);
        mode(0o700);
        assert!(out.status.success(), "{args:?}: {}", describe(&out));
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
        assert_eq!(of_type(&s.log(), "context_added").len(), added);
        let said = stderr(&out);
        assert_eq!(said.matches("after a power loss").count(), 1, "{said}");

        // With a folder that can be synced there is nothing to warn of.
        s.end_in(HALF);
        let said = stderr(&s.ok(args));
        assert!(said.contains("were cut off"), "{said}");
        assert!(!said.contains("power loss"), "{said}");
    }
}

/// A write that fails part way takes back exactly its own bytes. Its error
/// says the event is missing, so no mark is needed.
#[test]
fn a_commands_own_failed_write_is_taken_back_without_a_mark() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let whole = s.log();
        let out = s.koto_with_room(ADD, whole.len() as u64 + 20);
        assert!(!out.status.success(), "{}", describe(&out));
        assert_same_log(&s.log(), &whole, &describe(&out));
        s.ok(ADD);
        assert!(of_type(&s.log(), "log_tail_cut").is_empty());
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    }
}

/// A writer already waiting for the lock writes into the file the cut put in
/// place, not into the one it replaced.
#[test]
fn a_waiting_writers_event_survives_the_cut() {
    let s = Session::new(false);
    s.end_in(HALF);
    let held = hold_exclusive(&s.lock_path());
    let waiting: Vec<_> = ["a.md", "b.md"]
        .iter()
        .map(|key| s.spawn(&["context", "add", "s", key, "--from-file", "note.txt"]))
        .collect();
    // Long enough for both to be in their wait. Nothing tells this test that
    // they are: a process that starts later than this doesn't wait, and the
    // test passes without having checked a waiter.
    std::thread::sleep(Duration::from_millis(500));
    drop(held);
    for child in waiting {
        let out = child.output();
        assert!(out.status.success(), "{}", describe(&out));
    }
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_eq!(of_type(&s.log(), "context_added").len(), 2);
}

// ===== Who lifts a mark =====

/// `koto next` refuses a cancelled run, and that refusal is still a look at
/// it: it names the lost piece, and the path is free afterwards.
#[test]
fn the_refusal_of_a_cancelled_run_names_the_piece_and_lifts_the_mark() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.ok(&["cancel", "s"]);
        let last = seq_of_last(&s.log());
        s.end_in(HALF);
        s.ok(&["session", "flush", "s"]);
        s.assert_needed();

        let out = s.koto(&["next", "s", "--no-cleanup"]);
        assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
        let answer = only_object(&out);
        assert_eq!(answer["error"]["code"], "terminal_state", "{answer}");
        assert_eq!(answer["error"]["message"], "workflow has been cancelled");
        assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
        assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1);
        s.assert_not_needed();

        // With nothing left to lift, the refusal writes nothing.
        let before = s.log();
        let out = s.koto(&["next", "s", "--no-cleanup"]);
        assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
        assert!(only_object(&out).get("tail_cut").is_none());
        assert_same_log(&s.log(), &before, &describe(&out));
    }
}

/// A cancelled run that was rewound gets the same refusal, so it lifts the
/// mark too. Whether such a run keeps the path for another reason is
/// koto#1372's, not this test's.
#[test]
fn the_refusal_of_a_cancelled_and_rewound_run_lifts_the_mark() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.ok(&["next", "s", "--no-cleanup", "--with-data", GO]);
        s.ok(&["cancel", "s"]);
        s.ok(&["rewind", "s"]);
        let last = seq_of_last(&s.log());
        s.end_in(HALF);
        s.ok(&["session", "flush", "s"]);

        let out = s.koto(&["next", "s", "--no-cleanup"]);
        assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
        let answer = only_object(&out);
        assert_eq!(answer["error"]["code"], "terminal_state", "{answer}");
        assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
        assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1);
    }
}

/// The tick that lifts the mark of a finished run keeps the run, so whoever
/// ran it can still look.
#[test]
fn the_tick_that_lifts_a_mark_keeps_the_finished_run() {
    let s = finished(false, true);
    s.ok(&["next", "s"]);
    assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1);
}

/// A tick that finds the unfinished line cuts it, shows it and lifts the mark
/// in one go, whichever of its two answers it gives.
#[test]
fn a_tick_that_finds_the_line_shows_and_lifts_it() {
    for cloud in BOTH {
        for args in [
            &["next", "s", "--no-cleanup"][..],
            &["next", "s", "--no-cleanup", "--to", "middle"][..],
        ] {
            let s = Session::new(cloud);
            let last = seq_of_last(&s.log());
            s.end_in(HALF);
            let out = s.ok(args);
            let answer = only_object(&out);
            assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
            assert_eq!(answer["tail_cut"]["bytes"], HALF.len(), "{answer}");
            assert!(answer.get("tail_cuts").is_none(), "{answer}");
            assert!(
                stderr(&out).contains(&format!("seq {last}")),
                "{}",
                describe(&out)
            );
            let cut = of_type(&s.log(), "log_tail_cut");
            let seen = of_type(&s.log(), "log_tail_seen");
            assert_eq!((cut.len(), seen.len()), (1, 1), "{}", describe(&out));
            assert_eq!(seen[0]["payload"]["cut_seq"], cut[0]["seq"]);

            let answer = only_object(&s.ok(&["next", "s", "--no-cleanup"]));
            assert!(answer.get("tail_cut").is_none(), "{answer}");
        }
    }
}

/// The `after_seq` of each cut `answer` shows, oldest first.
fn shown(answer: &Value) -> Vec<u64> {
    let seq = |cut: &Value| cut["after_seq"].as_u64().unwrap();
    match (answer.get("tail_cuts"), answer.get("tail_cut")) {
        (Some(all), Some(newest)) => {
            let all: Vec<u64> = all.as_array().unwrap().iter().map(seq).collect();
            assert_eq!(all.last(), Some(&seq(newest)), "{answer}");
            all
        }
        (None, Some(one)) => vec![seq(one)],
        (None, None) => vec![],
        (Some(_), None) => panic!("tail_cuts without tail_cut: {answer}"),
    }
}

/// A tick whose push fails prints the push object in place of its answer.
/// It has lifted the mark all the same, so that object shows the cut:
/// whatever the tick was, and whether the line was cut before it or by it.
#[test]
fn a_tick_whose_push_fails_shows_the_cut_it_lifts() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        ("ordinary", &[], &["next", "s"]),
        ("directed", &[], &["next", "s", "--to", "middle"]),
        (
            "last",
            &["next", "s", "--with-data", GO],
            &["next", "s", "--with-data", GO],
        ),
        ("cancelled", &["cancel", "s"], &["next", "s"]),
    ];
    for (case, before, tick) in cases {
        let s = Session::new(true);
        if !before.is_empty() {
            s.ok(before);
        }
        let mut after = vec![seq_of_last(&s.log())];
        s.end_in(HALF);
        s.ok(&["session", "flush", "s"]);
        after.push(seq_of_last(&s.log()));
        s.end_in(HALF);

        s.f.s3.fail("PUT", &s.f.log_key("s"), 503);
        let out = s.koto(tick);
        assert_eq!(out.status.code(), Some(3), "{case}: {}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["code"], "push_owed", "{case}: {object}");
        assert_eq!(object["applied"], true, "{case}: {object}");
        assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 2, "{case}");
        assert_eq!(shown(&object), after, "{case}: {object}");
        assert_eq!(object["tail_cut"]["bytes"], HALF.len(), "{case}: {object}");

        // The command the object names pushes the log, and the next tick
        // has nothing left to show.
        s.f.s3.clear_faults();
        assert_eq!(object["push_command"], "koto session flush s", "{case}");
        let flushed = only_object(&s.ok(&["session", "flush", "s"]));
        assert_eq!(flushed["flushed"], true, "{case}: {flushed}");
        assert_eq!(s.f.bucket_log("s"), Some(s.log()), "{case}");
        let again = s.koto(&["next", "s", "--no-cleanup"]);
        let code = if *case == "cancelled" { 2 } else { 0 };
        assert_eq!(
            again.status.code(),
            Some(code),
            "{case}: {}",
            describe(&again)
        );
        assert!(shown(&only_object(&again)).is_empty(), "{case}");
    }
}

/// The push object of a tick with nothing to show names no cut.
#[test]
fn a_failed_push_shows_no_cut_where_there_was_none() {
    let s = Session::new(true);
    s.f.s3.fail("PUT", &s.f.log_key("s"), 503);
    let out = s.koto(&["next", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    let mut fields: Vec<&str> = object
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    let push_object = [
        "applied",
        "code",
        "error",
        "owed",
        "push_command",
        "reason",
        "session",
        "state",
    ];
    assert_eq!(fields, push_object, "{object}");
}

/// Another host writes the bucket's copy between the tick's first event and
/// its push: the tick prints the conflict, with the cut beside it.
#[test]
fn a_tick_that_meets_a_conflict_shows_the_cut_it_lifts() {
    let s = Session::new(true);
    let last = seq_of_last(&s.log());
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);

    // What the other host leaves in the bucket, kept back until the tick has
    // compared versions and opened its batch there.
    let log_key = s.f.log_key("s");
    let version_key = s.f.key("s", "version.json");
    let log = s.f.bucket_log("s").unwrap();
    let version = s.f.s3.object(&version_key);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let batch = s.f.key("s", "batch-open.json");
    for key in [&log_key, &version_key] {
        let theirs = s.f.s3.object(key).unwrap();
        s.f.s3.put_after("PUT", &batch, key, &theirs);
    }
    s.f.s3.put(&log_key, &log);
    match version {
        Some(version) => s.f.s3.put(&version_key, &version),
        None => s.f.s3.remove(&version_key),
    }

    let out = s.koto(&["next", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1, "{object}");
    assert_eq!(shown(&object), [last], "{object}");
}

/// Another machine wrote an event, and this one's last look at the bucket is
/// too recent to be repeated: the tick cuts, and only then meets the conflict.
/// The evidence isn't in the log and the cut is, so the answer says both, and
/// the mark still stands for the next tick to show.
#[test]
fn a_tick_that_meets_a_conflict_after_its_cut_names_the_cut() {
    const WINDOW: &[(&str, &str)] = &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "300")];
    let s = Session::new(true);
    let out = s.koto_env(&["status", "s"], WINDOW);
    assert!(out.status.success(), "{}", describe(&out));
    let whole = s.log();
    let last = seq_of_last(&whole);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    s.end_in(HALF);

    let out = s.koto_env(&["next", "s", "--with-data", GO], WINDOW);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert_eq!(shown(&object), [last], "{object}");
    assert_eq!(object["tail_cut"]["bytes"], HALF.len(), "{object}");
    let error = object["error"].as_str().unwrap();
    assert!(!error.contains("changed nothing"), "{error}");
    assert!(error.contains("cut an unfinished line"), "{error}");
    assert!(error.contains("evidence"), "{error}");

    let log = s.log();
    assert!(log.starts_with(&whole), "{}", describe(&out));
    assert_eq!(lines(&log).len(), lines(&whole).len() + 1, "{object}");
    assert_eq!(of_type(&log, "log_tail_cut").len(), 1, "{object}");
}

/// The other commands that write meet that conflict too. One that says it
/// changed nothing has left the log as it was, unfinished line included.
#[test]
fn a_command_that_changed_nothing_left_the_log_as_it_was() {
    const WINDOW: &[(&str, &str)] = &[("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "300")];
    let decision = r#"{"choice":"a","rationale":"b"}"#;
    let mut unchanged = 0;
    for args in [
        ADD,
        &["decisions", "record", "s", "--with-data", decision],
        &[
            "overrides",
            "record",
            "s",
            "--gate",
            "ci",
            "--rationale",
            "r",
            "--by",
            "session",
        ],
        &["rewind", "s"],
        &["cancel", "s"],
    ] {
        let s = Session::new(true);
        if args[0] == "rewind" {
            s.ok(&["next", "s", "--with-data", GO, "--no-cleanup"]);
        }
        let out = s.koto_env(&["status", "s"], WINDOW);
        assert!(out.status.success(), "{}", describe(&out));
        let other = s.f.other_host("b");
        let out = s.f.koto_on(&other, ADD, &[]);
        assert!(out.status.success(), "{}", describe(&out));
        s.end_in(HALF);
        let torn = s.log();

        let out = s.koto_env(args, WINDOW);
        assert_eq!(out.status.code(), Some(3), "{args:?} {}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["code"], "session_conflict", "{args:?} {object}");
        let error = object["error"].as_str().unwrap();
        let says_so = error.contains("changed nothing");
        assert_eq!(object["applied"], !says_so, "{args:?} {object}");
        assert_eq!(s.log() == torn, says_so, "{args:?} {}", describe(&out));
        unchanged += usize::from(says_so);
    }
    assert!(unchanged > 0);
}

/// The session was imported elsewhere while the tick ran, so the bucket
/// refuses its push. The refusal shows the cut.
#[test]
fn a_tick_whose_push_is_refused_shows_the_cut_it_lifts() {
    let s = Session::new(true);
    let last = seq_of_last(&s.log());
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    s.f.s3.put_after(
        "LIST",
        &format!("{}/s/", s.f.prefix()),
        &s.f.key("s", "migrated.json"),
        br#"{"target":{"prefix":"elsewhere","session":"s","workspace":"/elsewhere"}}"#,
    );
    let out = s.koto(&["next", "s"]);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["error"]["code"], "session_migrated", "{answer}");
    assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1, "{answer}");
    assert_eq!(shown(&answer), [last], "{answer}");
}

/// The run keeps its path until every mark in its log was shown, so the tick
/// that lifts more than one names each.
#[test]
fn a_tick_names_every_mark_it_lifts() {
    let s = Session::new(false);
    let mut after = Vec::new();
    for _ in 0..2 {
        after.push(seq_of_last(&s.log()));
        s.end_in(HALF);
        s.ok(&["session", "flush", "s"]);
    }
    let out = s.ok(&["next", "s", "--no-cleanup"]);
    for seq in &after {
        let said = stderr(&out);
        assert!(said.contains(&format!("seq {seq} ")), "{said}");
    }
    let answer = only_object(&out);
    assert_eq!(answer["tail_cut"]["after_seq"], after[1], "{answer}");
    let named: Vec<u64> = answer["tail_cuts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cut| cut["after_seq"].as_u64().unwrap())
        .collect();
    assert_eq!(named, after, "{answer}");
    assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 2);
}

/// A tick that answers with an error showed nothing, so the mark stays.
#[test]
fn a_tick_that_fails_does_not_lift() {
    let s = Session::new(false);
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    let out = s.koto(&["next", "s", "--no-cleanup", "--to", "nowhere"]);
    assert!(!out.status.success(), "{}", describe(&out));
    assert!(of_type(&s.log(), "log_tail_seen").is_empty());
}

/// A tick whose own command leaves the unfinished line cuts it with its next
/// event. Its answer was about the log as it found it, so the mark stays, and
/// the run with it, until the next `koto next` shows it.
#[test]
fn a_tick_that_cuts_in_its_own_middle_does_not_lift() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.ok(&["cancel", "s"]);
        let ws = &s.f.host.ws;
        let log = Fixture::session_dir_on(&s.f.host, "m").join("koto-m.state.jsonl");
        std::fs::write(ws.join("half"), HALF).unwrap();
        std::fs::write(
            ws.join("tear.sh"),
            format!(
                "test -e torn && exit 0\ntouch torn\ncat half >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::write(ws.join("tear.md"), TEARS_ITS_LOG).unwrap();
        s.ok(&["init", "m", "--template", "tear.md"]);

        // It finishes the run, and nothing asks to keep it.
        let answer = only_object(&s.ok(&["next", "m"]));
        assert_eq!(answer["action"], "done", "{answer}");
        assert!(answer.get("tail_cut").is_none(), "{answer}");
        assert_eq!(answer["retention"]["reason"], "tail_cut", "{answer}");
        let cut = of_type(&s.log_of("m"), "log_tail_cut");
        assert_eq!(cut.len(), 1);
        assert!(of_type(&s.log_of("m"), "log_tail_seen").is_empty());
        s.assert_needed();

        let answer = only_object(&s.ok(&["next", "m", "--no-cleanup"]));
        assert_eq!(
            answer["tail_cut"]["after_seq"], cut[0]["payload"]["after_seq"],
            "{answer}"
        );
        assert_eq!(of_type(&s.log_of("m"), "log_tail_seen").len(), 1);
        s.assert_not_needed();
    }
}

const TEARS_ITS_LOG: &str = r#"---
name: tear
version: "1.0"
initial_state: work
states:
  work:
    gates:
      tear:
        type: command
        command: sh tear.sh
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

#[test]
fn a_mark_keeps_the_path_when_the_owner_has_ended() {
    let s = finished(false, true);
    let ws = s.f.host.ws.to_str().unwrap().to_string();
    let out = s.koto(&["session", "needed", &ws, "--owner-ended"]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
}

// ===== Runs another one has taken over =====

/// The successor carries the mark, and the sealed run's own no longer keeps
/// the path.
#[test]
fn a_replaced_runs_mark_moves_to_its_successor() {
    let s = Session::new(false);
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    s.ok(&["session", "replace", "s", "--as", "t"]);
    assert_eq!(of_type(&s.log_of("t"), "log_tail_cut").len(), 1);

    // Both runs are closed; only the successor's mark is left to look at.
    s.ok(&["cancel", "t"]);
    let out = s.needed();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("session t"), "{said}");
    assert!(said.contains("koto next t"), "{said}");

    assert_eq!(
        s.koto(&["next", "t", "--no-cleanup"]).status.code(),
        Some(2)
    );
    assert!(of_type(&s.log(), "log_tail_seen").is_empty());
    // What koto says of a path with a replaced session in it, mark or none.
    let out = s.needed();
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    assert!(out.stdout.is_empty(), "{}", describe(&out));
    assert!(
        stderr(&out).contains("the session was replaced"),
        "{}",
        describe(&out)
    );
}

/// A replace that was killed while it wrote the seal closed nothing: the run
/// isn't sealed, and the mark for that cut keeps the path.
#[test]
fn a_seal_cut_in_half_is_no_seal() {
    let sealed = Session::new(false);
    let before = sealed.log();
    sealed.ok(&["session", "replace", "s", "--as", "t"]);
    let after = sealed.log();
    let seal = &after[before.len()..];
    assert_eq!(seal.iter().filter(|b| **b == b'\n').count(), 1);

    let s = Session::new(false);
    s.finish();
    s.end_in(&seal[..seal.len() / 2]);
    s.assert_needed();
    s.ok(&["session", "flush", "s"]);
    s.assert_needed();
    // It takes writes, as a sealed run wouldn't.
    s.ok(ADD);
}

/// A successor that starts afresh has no copy of the mark, so the command
/// that opens it says that the old log was missing a piece.
#[test]
fn a_fresh_successor_is_told_of_the_lost_piece() {
    let opens: [&[&str]; 2] = [
        &["session", "replace", "s", "--restart"],
        &[
            "init",
            "t",
            "--template",
            "demo.md",
            "--continues",
            "s",
            "--supersede",
        ],
    ];
    for args in opens {
        for cloud in BOTH {
            let s = Session::new(cloud);
            let last = seq_of_last(&s.log());
            s.end_in(HALF);
            s.ok(&["session", "flush", "s"]);
            // The version floor a replace under the cloud backend needs, in
            // effect for an hour.
            let floor = "koto-floor.v1.0.1.0";
            s.f.s3.put(floor, b"{}");
            let raised = SystemTime::now() - Duration::from_secs(3600);
            s.f.s3.set_last_modified(floor, raised);
            let out = s.koto_env(args, &[("KOTO_TEST_REPLACE_FLOOR", "0.1.0")]);
            assert!(out.status.success(), "{args:?}: {}", describe(&out));
            let answer = only_object(&out);
            assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
            assert!(
                stderr(&out).contains(&format!("seq {last}")),
                "{}",
                stderr(&out)
            );
        }
    }
}

/// So does a supersede whose own seal cuts the unfinished line off, and one
/// over a whole log says nothing.
#[test]
fn a_supersede_is_told_of_the_line_its_own_seal_cuts() {
    let supersede = [
        "init",
        "t",
        "--template",
        "demo.md",
        "--continues",
        "s",
        "--supersede",
    ];
    let s = Session::new(false);
    let last = seq_of_last(&s.log());
    s.end_in(HALF);
    let out = s.ok(&supersede);
    let answer = only_object(&out);
    assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
    assert!(
        stderr(&out).contains(&format!("seq {last}")),
        "{}",
        stderr(&out)
    );

    let s = Session::new(false);
    let out = s.ok(&supersede);
    assert!(only_object(&out).get("tail_cut").is_none());
    assert!(!stderr(&out).contains("missing"), "{}", stderr(&out));
}

const SUPERSEDE: &[&str] = &[
    "init",
    "t",
    "--template",
    "demo.md",
    "--continues",
    "s",
    "--supersede",
];

/// Under the cloud backend the seal goes into the bucket's whole copy, and the
/// line is cut off this host's log alone. The answer names it on both
/// backends, and so does that of a second run, whose first may have been
/// killed before it answered. Each names it on stderr once.
#[test]
fn a_second_supersede_is_told_of_the_line_the_first_cut() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let last = seq_of_last(&s.log());
        s.end_in(HALF);
        for outcome in ["superseded", "unchanged"] {
            let out = s.ok(SUPERSEDE);
            let answer = only_object(&out);
            assert_eq!(answer["outcome"], outcome, "{answer}");
            assert_eq!(
                answer["tail_cut"],
                serde_json::json!({"bytes": HALF.len(), "after_seq": last}),
                "cloud {cloud}: {answer}"
            );
            assert!(answer.get("tail_cuts").is_none(), "{answer}");
            let said = stderr(&out);
            assert_eq!(said.matches(&format!("seq {last} ")).count(), 1, "{said}");
        }

        let s = Session::new(cloud);
        for _ in 0..2 {
            let out = s.ok(SUPERSEDE);
            assert!(only_object(&out).get("tail_cut").is_none());
            assert!(!stderr(&out).contains("unfinished"), "{}", stderr(&out));
        }
    }
}

/// A mark that both the bucket and this host hold is named once, and one that
/// only this host holds comes after it, as the newest.
#[test]
fn a_supersede_names_each_mark_of_the_two_copies_once() {
    let s = Session::new(true);
    let first = seq_of_last(&s.log());
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), "after the flush");
    let second = seq_of_last(&s.log());
    s.end_in(HALF_CHARACTER);
    for _ in 0..2 {
        let answer = only_object(&s.ok(SUPERSEDE));
        assert_eq!(answer["tail_cut"]["after_seq"], second, "{answer}");
        let cuts = answer["tail_cuts"].as_array().expect("both cuts");
        let after: Vec<_> = cuts.iter().map(|c| c["after_seq"].as_u64()).collect();
        assert_eq!(after, [Some(first), Some(second)], "{answer}");
    }
}

/// A log on this host that can't be read stops nothing: the marks the bucket
/// holds are named. The broken line isn't the last one, since a reader drops
/// that and goes on.
#[test]
fn a_supersede_beside_an_unreadable_log_names_the_buckets_marks() {
    let s = Session::new(true);
    let last = seq_of_last(&s.log());
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    let mut log = s.log();
    let end = log[..log.len() - 1].iter().rposition(|b| *b == b'\n');
    let at = end.unwrap() + 1;
    log.splice(at..at, *b"{\"seq\":9,\"timestamp\":\n");
    std::fs::write(s.log_path(), log).unwrap();
    let unreadable = || koto::engine::persistence::parse_state_log(&s.log()).is_err();
    assert!(unreadable());
    for _ in 0..2 {
        let answer = only_object(&s.ok(SUPERSEDE));
        assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
        assert!(answer.get("tail_cuts").is_none(), "{answer}");
        assert!(unreadable());
    }
}

/// The refusal names the command that gets past it.
#[test]
fn a_replace_over_an_unfinished_line_names_the_flush() {
    let s = Session::new(false);
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto(&["session", "replace", "s", "--as", "t"]);
    assert!(!out.status.success(), "{}", describe(&out));
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out);
    assert!(said.contains("koto session flush s"), "{said}");
    assert_same_log(&s.log(), &torn, &describe(&out));

    s.ok(&["session", "flush", "s"]);
    s.ok(&["session", "replace", "s", "--as", "t"]);
}

/// A flush cuts nothing off a last event that lacks only its newline, so the
/// refusal doesn't name one. The next write ends the line.
#[test]
fn a_replace_over_a_missing_newline_names_no_flush() {
    let s = Session::new(false);
    let mut log = s.log();
    assert_eq!(log.pop(), Some(b'\n'));
    std::fs::write(s.log_path(), &log).unwrap();
    let out = s.koto(&["session", "replace", "s", "--as", "t"]);
    assert!(!out.status.success(), "{}", describe(&out));
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out);
    assert!(said.contains("unterminated"), "{said}");
    assert!(!said.contains("flush"), "{said}");
    assert_same_log(&s.log(), &log, &describe(&out));
    s.ok(ADD);
    s.ok(&["session", "replace", "s", "--as", "t"]);
}

// ===== Removals =====

/// Neither prune takes the run, and both previews list it as kept, for a mark
/// and for a line nobody has cut yet. After the look it goes like any other.
/// The short retention is confirmed throughout, so nothing else keeps it.
#[test]
fn a_prune_keeps_a_run_whose_log_is_missing_a_piece() {
    let confirmed = "--confirm-short-retention";
    let apply = &["session", "prune", "--all", "--apply", confirmed][..];
    let why = "its log is missing a piece; koto next s shows where";
    for (cloud, cut) in [(false, true), (false, false), (true, true), (true, false)] {
        let s = finished(cloud, cut);
        settle();
        for args in [&["session", "prune", "--all"][..], apply] {
            let out = s.koto_env(args, FAST);
            assert!(out.status.success(), "{}", describe(&out));
            let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
            let kept = answer["kept"].as_array().unwrap();
            let entry = kept
                .iter()
                .find(|k| k["name"] == "s")
                .unwrap_or_else(|| panic!("not kept: {answer}"));
            assert_eq!(entry["rule"], "l", "{answer}");
            assert_eq!(entry["detail"], format!("kept: {why}"), "{answer}");
            assert!(s.log_path().exists());
        }
        for last in ["--dry-run", "--yes"] {
            let args = ["workspace", "prune", "--root", "s", confirmed, last];
            let out = s.koto_env(&args, FAST);
            assert!(out.status.success(), "{last}: {}", describe(&out));
            assert!(describe(&out).contains(why), "{last}: {}", describe(&out));
            assert!(s.log_path().exists(), "{last}: {}", describe(&out));
        }

        s.ok(&["next", "s", "--no-cleanup"]);
        settle();
        let out = s.koto_env(apply, FAST);
        assert!(out.status.success(), "{}", describe(&out));
        assert!(!s.log_path().exists(), "{}", describe(&out));
    }
}

/// A finished child whose log is missing a piece stays when its finished
/// parent's tree is pruned.
#[test]
fn a_prune_of_the_tree_keeps_a_marked_child() {
    let s = Session::new(false);
    s.ok(&["init", "s.child", "--template", "demo.md", "--parent", "s"]);
    for _ in 0..2 {
        s.ok(&["next", "s.child", "--no-cleanup", "--with-data", GO]);
    }
    s.end_log_in("s.child", HALF);
    s.ok(&["session", "flush", "s.child"]);
    s.finish();
    settle();
    let out = s.koto_env(&["workspace", "prune", "--root", "s", "--yes"], FAST);
    assert!(
        s.names().contains(&"s.child".to_string()),
        "{}",
        describe(&out)
    );
    assert_eq!(of_type(&s.log_of("s.child"), "log_tail_cut").len(), 1);
}

/// The sweep of a finished run's children keeps one whose log is missing a
/// piece, cut or not, and the answer lists it.
#[test]
fn a_sweep_of_the_children_keeps_a_marked_one() {
    for cut in [true, false] {
        let s = Session::new(false);
        s.ok(&["init", "s.child", "--template", "demo.md", "--parent", "s"]);
        for _ in 0..2 {
            s.ok(&["next", "s.child", "--no-cleanup", "--with-data", GO]);
        }
        s.end_log_in("s.child", HALF);
        if cut {
            s.ok(&["session", "flush", "s.child"]);
        }
        s.finish();
        settle();
        let out = s.koto_env(
            &["init", "s", "--template", "demo.md", "--replace-terminal"],
            FAST,
        );
        assert!(out.status.success(), "{}", describe(&out));
        let answer = only_object(&out);
        let kept = answer["kept_children"].as_array().unwrap();
        assert!(
            kept.iter()
                .any(|k| k["name"] == "s.child" && k["reason"] == "tail_cut"),
            "{answer}"
        );
        assert!(s.names().contains(&"s.child".to_string()), "{answer}");
    }
}

/// `koto cancel --cleanup` removes the run, and says what was missing.
#[test]
fn a_cancel_with_cleanup_says_what_was_missing() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let last = seq_of_last(&s.log());
        s.end_in(HALF);
        s.ok(&["session", "flush", "s"]);
        let out = s.ok(&["cancel", "s", "--cleanup"]);
        assert!(!s.log_path().exists(), "{}", describe(&out));
        assert!(
            stderr(&out).contains(&format!("seq {last}")),
            "{}",
            stderr(&out)
        );
    }
}

/// A new run under the same name starts, and the old one moves aside instead
/// of going away, still marked. The path stays needed for it under its new
/// name, until the `koto next` that stderr names.
#[test]
fn a_new_run_of_the_same_name_moves_a_marked_one_aside() {
    for cut in [true, false] {
        let s = finished(false, cut);
        // Past its retention, so nothing but its log keeps the old run.
        settle();
        let out = s.koto_env(
            &["init", "s", "--template", "demo.md", "--replace-terminal"],
            FAST,
        );
        assert!(out.status.success(), "{}", describe(&out));
        let answer = only_object(&out);
        assert_eq!(
            answer["moved_reason"], "its log is missing a piece",
            "{answer}"
        );
        let aside = s
            .names()
            .into_iter()
            .find(|n| n != "s")
            .unwrap_or_else(|| panic!("nothing moved aside: {}", describe(&out)));
        assert_eq!(of_type(&s.log_of(&aside), "log_tail_cut").len(), 1);
        assert!(
            stderr(&out).contains(&format!("koto next {aside}")),
            "{}",
            stderr(&out)
        );
        assert!(of_type(&s.log(), "log_tail_cut").is_empty());

        // With the new run closed, only the one moved aside is left.
        s.ok(&["cancel", "s"]);
        let needed = s.needed();
        assert_eq!(needed.status.code(), Some(1), "{}", describe(&needed));
        let said = String::from_utf8_lossy(&needed.stdout).into_owned();
        assert!(said.contains(&aside), "{said}");
        s.ok(&["next", &aside, "--no-cleanup"]);
        assert_eq!(of_type(&s.log_of(&aside), "log_tail_seen").len(), 1);
        s.assert_not_needed();
    }
}

/// Removing a run by its name still removes it, and says what was missing.
#[test]
fn a_cleanup_by_name_removes_the_run_and_says_what_was_missing() {
    for cloud in BOTH {
        for cut in [true, false] {
            let s = finished(cloud, cut);
            let last = lines_before_tail(&s.log())
                .iter()
                .rev()
                .find(|l| l["type"] != "log_tail_cut")
                .unwrap()["seq"]
                .clone();
            let out = s.ok(&["session", "cleanup", "s"]);
            assert!(!s.log_path().exists());
            assert!(
                stderr(&out).contains(&format!("seq {last}")),
                "{}",
                stderr(&out)
            );
        }
    }
}

// ===== Readers =====

#[test]
fn session_workflows_is_not_complete_over_an_unfinished_line() {
    let s = Session::held();
    let read = |s: &Session| -> Value {
        only_object(&s.ok(&["session", "workflows", "--harness-session", "h1", "--json"]))
    };
    assert_eq!(read(&s)["complete"], true);
    s.end_in(HALF);
    let torn = read(&s);
    assert_eq!(torn["complete"], false, "{torn}");
    assert!(torn.to_string().contains("truncated_tail"), "{torn}");
    s.ok(&["session", "flush", "s"]);
    assert_eq!(read(&s)["complete"], true);
}

/// Changing the header replaces the whole log, and cuts in the same step: the
/// unfinished line gets no newline that would make it a finished one. `koto
/// session update` writes an event before it changes the header, which cuts
/// already, so this calls the header change itself.
#[test]
fn a_header_change_cuts_the_unfinished_line() {
    use koto::engine::persistence::read_header;
    for tail in [HALF, HALF_CHARACTER] {
        let s = Session::new(false);
        let events = s.log();
        s.end_in(tail);
        koto::engine::claim::rewrite_header_atomically(&s.log_path(), |mut h| {
            h.workflow = "other".to_string();
            h
        })
        .unwrap();
        assert_eq!(read_header(&s.log_path()).unwrap().workflow, "other");
        let log = lines(&s.log());
        assert_eq!(log[1..log.len() - 1], lines(&events)[1..]);
        assert_eq!(log[log.len() - 1]["type"], "log_tail_cut");
        assert_eq!(log[log.len() - 1]["payload"]["bytes"], tail.len());
    }
}

/// `koto session update` on a log with an unfinished line: one mark, whichever
/// of its two writes cuts, and the header names the new directory.
#[test]
fn a_session_update_cuts_the_unfinished_line_once() {
    use koto::engine::persistence::read_header;
    for cloud in BOTH {
        for tail in [HALF, HALF_CHARACTER] {
            let s = Session::new(cloud);
            let to = s.f.root.join("moved");
            std::fs::create_dir(&to).unwrap();
            let to = to.to_str().unwrap();
            s.end_in(tail);
            let out = s.ok(&["session", "update", "s", "--execution-dir", to]);
            let header = read_header(&s.log_path()).unwrap();
            let bound = serde_json::to_value(&header).unwrap()["execution_dir"].clone();
            assert_eq!(bound, to, "{}", describe(&out));
            let marks = of_type(&s.log(), "log_tail_cut");
            assert_eq!(marks.len(), 1, "{}", describe(&out));
            assert_eq!(marks[0]["payload"]["bytes"], tail.len());
            if cloud {
                assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
            }
        }
    }
}

/// The lock file can't be opened, so nothing may be cut: the error names it.
#[test]
fn without_the_lock_nothing_is_cut() {
    let s = Session::new(false);
    s.end_in(HALF);
    let torn = s.log();
    let _ = std::fs::remove_file(s.lock_path());
    std::fs::create_dir(s.lock_path()).unwrap();
    let out = s.koto(ADD);
    assert!(!out.status.success(), "{}", describe(&out));
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out);
    assert!(said.contains(s.lock_path().to_str().unwrap()), "{said}");
    assert_same_log(&s.log(), &torn, &describe(&out));
}
