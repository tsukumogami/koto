//! The bucket's copy of a session's log and an unfinished last line
//! (koto#1368): an import takes over the mark such a line left, and an import
//! and a supersede refuse a last line that is finished but can't be read. Then
//! what a write that was cut off part way leaves for the pushes after it.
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

use koto::session::owed::{self, OwedClass};
use log_tail::*;
use push_fixture::*;
use serde_json::Value;
use std::process::Output;

/// A finished line that isn't an event.
const UNREADABLE: &[u8] = b"{\"seq\":9,\"timestamp\":\n";

/// Another machine, in a workspace of its own.
fn elsewhere(s: &Session) -> Host {
    let host = s.f.other_host("b");
    let ws = s.f.root.join("ws-b");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::copy(host.ws.join("demo.md"), ws.join("demo.md")).unwrap();
    Host { ws, ..host }
}

fn import(s: &Session, into: &Host) -> Output {
    let from = s.f.host.ws.to_str().unwrap();
    s.f.koto_on(
        into,
        &["session", "import", "s", "--from", from, "--trust-template"],
        &[],
    )
}

/// Run on another machine in the first one's workspace, `into` aside: a run
/// that isn't on the machine is looked up in the workspace's own part of the
/// bucket.
fn supersede(s: &Session, into: &Host) -> Output {
    let host = Host {
        ws: s.f.host.ws.clone(),
        home: into.home.clone(),
        cache: into.cache.clone(),
    };
    s.f.koto_on(
        &host,
        &[
            "init",
            "t",
            "--template",
            "demo.md",
            "--continues",
            "s",
            "--supersede",
        ],
        &[],
    )
}

/// The bucket's copy of `s`'s log, with `tail` after it. Returns the whole
/// lines before it.
fn bucket_ends_in(s: &Session, tail: &[u8]) -> Vec<u8> {
    let whole = s.f.bucket_log("s").unwrap();
    let mut torn = whole.clone();
    torn.extend_from_slice(tail);
    s.f.s3.put(&s.f.log_key("s"), &torn);
    whole
}

/// A mark that is already in the bucket's copy comes along, and none is added.
#[test]
fn an_import_takes_a_mark_over_and_adds_none() {
    let s = Session::new(true);
    s.end_in(HALF);
    s.ok(&["session", "flush", "s"]);
    let b = elsewhere(&s);
    let out = import(&s, &b);
    assert!(out.status.success(), "{}", describe(&out));
    let copy = Fixture::session_dir_on(&b, "s").join("koto-s.state.jsonl");
    let copy = std::fs::read(copy).unwrap();
    let marks = of_type(&copy, "log_tail_cut");
    assert_eq!(
        marks,
        of_type(&s.f.bucket_log("s").unwrap(), "log_tail_cut")
    );
    assert_eq!(marks.len(), 1);
}

/// A finished last line that can't be read is refused by both, and nothing is
/// written.
#[test]
fn a_finished_line_that_can_not_be_read_is_still_refused() {
    for run in [import, supersede] {
        let s = Session::new(true);
        bucket_ends_in(&s, UNREADABLE);
        let before = s.f.bucket_log("s").unwrap();
        let b = elsewhere(&s);
        s.f.s3.clear_requests();
        let out = run(&s, &b);
        assert!(!out.status.success(), "{}", describe(&out));
        // Refused for what the log holds, not because the run wasn't found.
        assert!(
            !describe(&out).contains("no session named"),
            "{}",
            describe(&out)
        );
        assert_eq!(s.f.write_requests(), Vec::<String>::new());
        assert_same_log(&s.f.bucket_log("s").unwrap(), &before, &describe(&out));
    }
}

/// An add with an exception flag whose event was written in part marks the
/// log as owed after its own check. The commands after it still send whole
/// lines only.
#[test]
fn an_excepted_add_cut_off_part_way_sends_no_unfinished_line_later() {
    // The first runs with the local store set, which isn't the session's.
    let exceptions: [(&str, &[(&str, &str)]); 2] =
        [("--allow-store-mismatch", LOCAL), ("--offline", &[])];
    for (flag, env) in exceptions {
        let s = Session::new(true);
        let mut add = vec![flag];
        add.extend_from_slice(ADD);
        let mut cmd = s.f.command_on(&s.f.host, &add, env);
        koto_command::limit_file_size(&mut cmd, s.log().len() as u64 + 40);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{flag}: {}", describe(&out));
        let said = describe(&out);
        assert!(!said.contains("store_mismatch"), "{flag}: {said}");

        s.koto(&["session", "flush", "s"]);
        let sent = s.f.bucket_log("s").unwrap();
        assert_eq!(sent.last(), Some(&b'\n'), "{flag}: the bucket's copy");
        s.ok(ADD);
        assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), flag);
        assert_eq!(of_type(&s.log(), "context_added").len(), 1, "{flag}");
    }
}

/// While an add writes its line, another process marks the log as owed, or its
/// push goes through and confirms it. The add then runs out of room and takes
/// its line back, and with it only the mark it made itself.
#[test]
fn an_add_that_takes_its_line_back_leaves_another_commands_mark() {
    for marked in [true, false] {
        let s = Session::new(true);
        let before = s.log();
        let dir = Fixture::session_dir_on(&s.f.host, "s");
        assert!(!s.log_is_owed());

        // Half of the line is about 100 bytes, and the whole of it about 200.
        let room = before.len() as u64 + 150;
        let add = s.spawn_held_with_room(ADD, "KOTO_TEST_LOG_LINE_HOLD", room);
        assert_ne!(s.log().last(), Some(&b'\n'));
        assert!(s.log_is_owed());
        if marked {
            owed::mark(&dir, OwedClass::StateLog).unwrap();
        } else {
            owed::clear(&dir, OwedClass::StateLog).unwrap();
        }
        let out = add.go_on();
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        assert_same_log(&s.log(), &before, &describe(&out));
        assert_eq!(s.log_is_owed(), marked, "{}", describe(&out));

        s.ok(ADD);
        assert!(!s.log_is_owed());
        assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), "the add again");
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    }
}

/// The add first gives the last event the newline it lacks, then its own line
/// stops part way. Every event stays, nothing is marked as lost, and the next
/// push sends the log as it is here.
#[test]
fn a_repair_before_a_cut_off_write_keeps_every_event() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let whole = s.log();
        std::fs::write(s.log_path(), &whole[..whole.len() - 1]).unwrap();
        let out = s.koto_with_room(ADD, whole.len() as u64 + 40);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        // The newline is the repair's, so taking the add's own bytes back
        // leaves it.
        assert_same_log(&s.log(), &whole, &describe(&out));

        let out = s.ok(ADD);
        assert!(s.log().starts_with(&whole), "{}", describe(&out));
        assert!(of_type(&s.log(), "log_tail_cut").is_empty());
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
        if cloud {
            assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
        }
    }
}

/// The log here and in the bucket lacks one newline, which `lacking` picks
/// from the whole log. An add repairs that and is then cut off part way, so
/// the repair is on this host only: the log stays owed, and the next push
/// takes the repaired log to the bucket.
fn assert_repair_stays_owed(lacking: fn(&[u8]) -> usize) {
    let s = Session::new(true);
    s.ok(&["next", "s", "--no-cleanup", "--with-data", GO]);
    let whole = s.log();
    let mut damaged = whole.clone();
    assert_eq!(damaged.remove(lacking(&whole)), b'\n');
    std::fs::write(s.log_path(), &damaged).unwrap();
    s.f.s3.put(&s.f.log_key("s"), &damaged);
    assert!(!s.log_is_owed());

    let out = s.koto_with_room(ADD, whole.len() as u64 + 40);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(s.log().starts_with(&whole), "{}", describe(&out));
    assert!(s.log_is_owed(), "{}", describe(&out));

    let out = s.ok(&["session", "flush", "s"]);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &whole, &describe(&out));
    assert!(!s.log_is_owed(), "{}", describe(&out));
}

#[test]
fn a_supplied_last_newline_stays_owed_when_the_add_is_cut_off() {
    assert_repair_stays_owed(|whole| whole.len() - 1);
}

#[test]
fn a_split_of_two_events_on_one_line_stays_owed_when_the_add_is_cut_off() {
    assert_repair_stays_owed(|whole| {
        let end = whole.len() - 1;
        whole[..end].iter().rposition(|b| *b == b'\n').unwrap()
    });
}

/// The open batch of a write window sends the log whether or not it is
/// marked as owed: closing the window sends whole lines only. A tick opens
/// the same batch.
#[test]
fn closing_a_write_window_sends_no_unfinished_line() {
    let window = &[("KOTO_WRITE_WINDOW", "s")];
    for tail in [HALF, HALF_CHARACTER] {
        let s = Session::new(true);
        let out = s.koto_env(ADD, window);
        assert!(out.status.success(), "{}", describe(&out));
        // The window is open: the add's event is here and not in the bucket.
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
        let sent = s.f.bucket_log("s").unwrap();
        assert!(of_type(&sent, "context_added").is_empty());

        s.end_in(tail);
        let out = s.koto_env(&["session", "flush", "s"], window);
        assert!(out.status.success(), "{}", describe(&out));
        assert_eq!(only_object(&out)["flushed"], true);
        assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    }
}

/// The log ends in part of a line because another command is in the middle of
/// writing it, so nothing is broken. A push that meets it sends the whole lines, and
/// its command answers for its own event. The log stays owed until the
/// other command has finished its line and pushed it.
///
/// The other command is no add: an add holds the session's manifest lock until
/// its push is through, so two of them never meet here.
#[test]
fn a_push_that_meets_a_line_being_written_leaves_it_to_its_writer() {
    let s = Session::new(true);
    let first = s.spawn_held(ADD, "KOTO_TEST_PUSH_HOLD");
    let whole = s.log();
    let decision = r#"{"choice":"a","rationale":"b","alternatives_considered":[]}"#;
    let other = ["decisions", "record", "s", "--with-data", decision];
    let second = s.spawn_held(&other, "KOTO_TEST_LOG_LINE_HOLD");
    assert!(s.log().starts_with(&whole));
    assert_ne!(s.log().last(), Some(&b'\n'));

    let out = first.go_on();
    assert!(out.status.success(), "{}", describe(&out));
    assert_same_log(&s.f.bucket_log("s").unwrap(), &whole, &describe(&out));
    assert!(s.log_is_owed());

    let out = second.go_on();
    assert!(out.status.success(), "{}", describe(&out));
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
    assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    assert_eq!(of_type(&s.log(), "decision_recorded").len(), 1);
    assert!(of_type(&s.log(), "log_tail_cut").is_empty());
    assert!(!s.log_is_owed());
}

/// Without the append lock the line can't be cut, so the open batch meets it:
/// what it sends still ends with a whole line.
#[test]
fn an_open_batch_leaves_an_unfinished_line_out() {
    let window = &[("KOTO_WRITE_WINDOW", "s")];
    for tail in [HALF, HALF_CHARACTER] {
        let s = Session::new(true);
        let out = s.koto_env(ADD, window);
        assert!(out.status.success(), "{}", describe(&out));
        s.end_in(tail);
        let torn = s.log();
        std::fs::remove_file(s.lock_path()).unwrap();
        std::fs::create_dir(s.lock_path()).unwrap();
        let out = s.koto_env(&["session", "flush", "s"], window);
        assert_same_log(&s.log(), &torn, &describe(&out));
        let sent = s.f.bucket_log("s").unwrap();
        assert_eq!(sent.last(), Some(&b'\n'), "{}", describe(&out));
        assert!(torn.starts_with(&sent), "{}", describe(&out));
        assert_eq!(torn.len() - sent.len(), tail.len());
        assert!(s.log_is_owed());
    }
}

/// A command killed in the middle of its line left the log owed. The next one
/// pushes what is whole, and the line it leaves out doesn't stop it: it cuts
/// that off with its own event and pushes the log.
#[test]
fn a_line_nobody_finishes_does_not_stop_the_next_command() {
    for tail in [HALF, HALF_CHARACTER] {
        let s = Session::new(true);
        let dir = Fixture::session_dir_on(&s.f.host, "s");
        koto::session::owed::mark_for_push(&dir, OwedClass::StateLog).unwrap();
        s.end_in(tail);
        let out = s.ok(ADD);
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
        assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
        assert!(!s.log_is_owed());
    }
}

/// `koto session resolve --keep local` puts this host's log over the bucket's
/// without its unfinished line, which keeps the log owed.
#[test]
fn a_resolve_to_the_local_copy_leaves_an_unfinished_line_out() {
    let s = Session::new(true);
    s.ok(ADD);
    let whole = s.log();
    s.end_in(HALF);
    s.f.s3.put(&s.f.log_key("s"), HALF);
    let out = s.koto(&["session", "resolve", "s", "--keep", "local"]);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &whole, &describe(&out));
    assert!(s.log_is_owed(), "{}", describe(&out));
}

/// A bucket copy that ends in an unfinished line comes to another machine
/// without it, by a look and by a resolve, and that machine's next write puts
/// the bucket's copy right.
#[test]
fn another_machine_takes_only_whole_lines_from_the_bucket() {
    for tail in [HALF, HALF_CHARACTER] {
        for resolve in [false, true] {
            let s = Session::new(true);
            s.ok(ADD);
            let whole = s.log();
            let other = s.f.other_host("b");
            if resolve {
                // A copy that lacks nothing but holds another ending.
                let out = s.f.koto_on(&other, &["status", "s"], &[]);
                assert!(out.status.success(), "{}", describe(&out));
            }
            s.f.s3
                .put(&s.f.log_key("s"), &[whole.as_slice(), tail].concat());
            let look: &[&str] = if resolve {
                &["session", "resolve", "s", "--keep", "remote"]
            } else {
                &["status", "s"]
            };
            let out = s.f.koto_on(&other, look, &[]);
            let theirs = Fixture::session_dir_on(&other, "s").join("koto-s.state.jsonl");
            assert_same_log(&std::fs::read(&theirs).unwrap(), &whole, &describe(&out));

            let out = s.f.koto_on(&other, ADD, &[]);
            assert!(out.status.success(), "{}", describe(&out));
            let log = std::fs::read(&theirs).unwrap();
            assert_same_log(&s.f.bucket_log("s").unwrap(), &log, &describe(&out));
            assert_eq!(of_type(&log, "context_added").len(), 2);
            assert!(of_type(&log, "log_tail_cut").is_empty());
        }
    }
}

/// How often `out`'s stderr says that a bucket copy with the whole lines
/// `whole` ended in part of an event. The part itself is never shown.
fn left_out(out: &Output, whole: &[u8]) -> usize {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("2026-12-27T00:00:"), "{stderr}");
    assert!(!stderr.contains("  "), "{stderr}");
    let after = lines(whole).last().unwrap()["seq"].as_u64().unwrap_or(0);
    let said = format!(
        "ended in an unfinished line, {} bytes after event {after}, which was left out here",
        HALF.len()
    );
    stderr.matches(&said).count()
}

/// The host that takes a bucket copy ending in an unfinished line says so
/// once: a new host, one that held some of the events before the line, and one
/// that held all of them. After a resolve to that copy the next command says
/// it. A whole copy brings no such line, and the answer is the same.
#[test]
fn a_host_that_takes_a_copy_says_what_was_left_out() {
    let resolve: &[&str] = &["session", "resolve", "s", "--keep", "remote"];
    let look: &[&str] = &["status", "s"];
    for (held, take) in [
        ("nothing", look),
        ("less", look),
        ("all", look),
        ("all", resolve),
    ] {
        let mut answers = Vec::new();
        for tail in [&b""[..], HALF] {
            let case = format!("held {held}, {take:?}, {} bytes", tail.len());
            let s = Session::new(true);
            let other = s.f.other_host("b");
            if held == "less" {
                s.f.koto_on(&other, look, &[]);
            }
            s.ok(ADD);
            if held == "all" {
                s.f.koto_on(&other, look, &[]);
            }
            let whole = bucket_ends_in(&s, tail);
            let out = s.f.koto_on(&other, take, &[]);
            assert!(out.status.success(), "{case}: {}", describe(&out));
            let expected = usize::from(!tail.is_empty());
            let mut said = left_out(&out, &whole);
            let mut answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let fields = answer.as_object_mut().unwrap();
            // These differ from one run and one home to the next.
            for name in ["elapsed_ms", "machine_id", "template_path"] {
                fields.remove(name);
            }
            answers.push(answer);

            if take == resolve {
                assert_eq!(said, 0, "{case}: {}", describe(&out));
                said = left_out(&s.f.koto_on(&other, look, &[]), &whole);
            }
            assert_eq!(said, expected, "{case}: {}", describe(&out));
            for args in [look, ADD] {
                let out = s.f.koto_on(&other, args, &[]);
                assert!(out.status.success(), "{case}: {}", describe(&out));
                assert_eq!(left_out(&out, &whole), 0, "{case}: {}", describe(&out));
            }
        }
        assert_eq!(answers[0], answers[1], "held {held}, {take:?}");
    }
}

/// A log here that ends in the same part keeps it, so nothing is left out of
/// it: the next write cuts it and says so.
#[test]
fn a_look_at_the_same_unfinished_line_in_both_copies_says_nothing_of_the_bucket() {
    let s = Session::new(true);
    let whole = bucket_ends_in(&s, HALF);
    s.end_in(HALF);
    let torn = s.log();
    let out = s.ok(&["status", "s"]);
    assert_eq!(left_out(&out, &whole), 0, "{}", describe(&out));
    assert_same_log(&s.log(), &torn, &describe(&out));
    s.ok(ADD);
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
}

/// A child whose log a resolve of its parent takes: the next command on the
/// child says it, once.
#[test]
fn the_next_command_on_a_child_taken_from_the_bucket_says_what_was_left_out() {
    let s = Session::new(true);
    s.ok(&["init", "c", "--template", "demo.md", "--parent", "s"]);
    let before = s.log_of("c");
    let path = Fixture::session_dir_on(&s.f.host, "c").join("koto-c.state.jsonl");
    let add = ["context", "add", "c", "note.md", "--from-file", "note.txt"];
    s.ok(&add);
    let whole = s.log_of("c");
    let key = s.f.log_key("c");
    let resolve = [
        "session",
        "resolve",
        "s",
        "--keep",
        "remote",
        "--children",
        "accept-remote",
    ];
    for tail in [&b""[..], HALF] {
        s.f.s3.put(&key, &[whole.as_slice(), tail].concat());
        std::fs::write(&path, &before).unwrap();
        let out = s.ok(&resolve);
        assert_same_log(&s.log_of("c"), &whole, &describe(&out));
        assert_eq!(left_out(&out, &whole), 0, "{}", describe(&out));
        for expected in [usize::from(!tail.is_empty()), 0] {
            let out = s.ok(&["status", "c"]);
            assert_eq!(left_out(&out, &whole), expected, "{}", describe(&out));
        }
    }
}

/// A newer header line in the bucket comes to a log that ends in an unfinished
/// line, and the line stays under it.
#[test]
fn a_newer_header_comes_over_an_unfinished_line() {
    let s = Session::new(true);
    let whole = s.log();
    s.end_in(HALF);
    let newer = [b"{ ", &whole[1..]].concat();
    s.f.s3.put(&s.f.log_key("s"), &newer);
    let out = s.ok(&["status", "s"]);
    assert_same_log(&s.log(), &[&newer, HALF].concat(), &describe(&out));
}

/// A command that only looks leaves the unfinished line of this machine's log
/// where it is when the bucket has no more events. The next write cuts it and
/// leaves the mark.
#[test]
fn a_look_leaves_an_unfinished_line_for_the_next_write() {
    let s = Session::new(true);
    let whole = s.log();
    s.end_in(HALF);
    let torn = s.log();
    // Another copy than the one this machine sent, so it is fetched.
    s.f.s3.put(
        &s.f.log_key("s"),
        &[whole.as_slice(), HALF_CHARACTER].concat(),
    );
    let out = s.ok(&["status", "s"]);
    assert_same_log(&s.log(), &torn, &describe(&out));

    let out = s.ok(ADD);
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_eq!(of_type(&s.log(), "context_added").len(), 1);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
}

/// The bucket's copy has every whole event of this machine's log and more, so
/// it is taken. A line it doesn't have is named with its length and the event
/// before it, and none of its content. So is one too short to tell from the
/// start of another machine's event.
#[test]
fn a_longer_bucket_copy_replaces_a_log_with_an_unfinished_line() {
    for (part, lost) in [("another", true), ("short", true), ("half", false)] {
        let s = Session::new(true);
        let before = s.log();
        s.ok(ADD);
        let whole = s.log();
        let event = &whole[before.len()..];
        let tail = match part {
            "another" => HALF,
            "short" => &event[..25],
            _ => &event[..event.len() / 2],
        };
        std::fs::write(s.log_path(), [before.as_slice(), tail].concat()).unwrap();
        let out = s.ok(&["status", "s"]);
        assert_same_log(&s.log(), &whole, &describe(&out));
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let said = format!(
            "{} bytes after event {}",
            tail.len(),
            lines(&before).len() - 1
        );
        assert_eq!(stderr.contains(&said), lost, "{said}: {}", describe(&out));
        assert!(!stderr.contains("2026-12-27T00:00:"), "{stderr}");
        assert!(!stderr.contains("  "), "{stderr}");
    }
}

/// The flush of `s` failed over its unfinished line alone: the log is still
/// `torn`, nothing is owed for it, and the answer says what to do.
#[track_caller]
fn assert_tail_stays(s: &Session, torn: &[u8], out: &Output) {
    assert_eq!(out.status.code(), Some(3), "{}", describe(out));
    let answer = only_object(out);
    assert_eq!(answer["command"], "session flush", "{answer}");
    assert!(answer["code"].is_null(), "{answer}");
    assert!(answer["tail_cut"].is_null(), "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("unfinished line"), "{error}");
    assert!(error.contains("`koto session flush s`"), "{error}");
    assert_same_log(&s.log(), torn, &describe(out));
    assert!(!s.log_is_owed(), "{}", describe(out));
}

/// With no answer from the bucket the flush leaves the log as it is, since
/// another machine may have written meanwhile. A later flush cuts, and its
/// mark goes up.
#[test]
fn a_flush_with_no_answer_from_the_bucket_cuts_nothing() {
    let s = Session::new(true);
    s.end_in(HALF);
    let torn = s.log();
    s.f.s3.fail_all(503);
    let out = s.koto(&["session", "flush", "s"]);
    assert_tail_stays(&s, &torn, &out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.matches("503").count(), 1, "{stderr}");

    s.f.s3.clear_faults();
    let out = s.ok(&["session", "flush", "s"]);
    let answer = only_object(&out);
    assert_eq!(answer["tail_cut"]["bytes"], HALF.len(), "{answer}");
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
}

/// Another machine wrote an event while this one couldn't reach the bucket.
/// The later flush takes that copy, with no conflict and no mark.
#[test]
fn a_flush_after_an_outage_takes_another_machines_event() {
    let s = Session::new(true);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let theirs = s.f.bucket_log("s").unwrap();
    s.end_in(HALF);
    let torn = s.log();
    s.f.s3.fail_all(503);
    let out = s.koto(&["session", "flush", "s"]);
    assert_tail_stays(&s, &torn, &out);

    s.f.s3.clear_faults();
    let out = s.ok(&["session", "flush", "s"]);
    assert!(
        only_object(&out)["tail_cut"].is_null(),
        "{}",
        describe(&out)
    );
    assert_same_log(&s.log(), &theirs, &describe(&out));
    assert_same_log(&s.f.bucket_log("s").unwrap(), &theirs, &describe(&out));
}

/// The bucket lists a newer copy but doesn't hand it over: the flush fails
/// with the log as it was, and nothing is owed for it.
#[test]
fn a_flush_that_can_not_fetch_a_newer_copy_cuts_nothing() {
    let s = Session::new(true);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    s.end_in(HALF);
    let torn = s.log();
    s.f.s3.fail("GET", &s.f.log_key("s"), 503);
    let out = s.koto(&["session", "flush", "s"]);
    assert!(!out.status.success(), "{}", describe(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("run the command again"), "{stderr}");
    assert_same_log(&s.log(), &torn, &describe(&out));
    assert!(!s.log_is_owed(), "{}", describe(&out));
}

/// A command that a tick on the session runs doesn't fetch the bucket's copy,
/// so a flush among them cuts nothing either.
#[test]
fn a_flush_inside_a_tick_of_the_session_cuts_nothing() {
    let s = Session::new(true);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let theirs = s.f.bucket_log("s").unwrap();
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto_env(&["session", "flush", "s"], &[("KOTO_TICK_SESSION", "s")]);
    assert_tail_stays(&s, &torn, &out);

    let out = s.ok(&["session", "flush", "s"]);
    assert_same_log(&s.log(), &theirs, &describe(&out));
}

/// The push's own failure decides the answer when both the push and the look
/// at the bucket's copy failed: here the two copies have gone apart.
#[test]
fn a_conflict_stays_a_conflict_beside_an_unfinished_line() {
    let s = Session::new(true);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, &["status", "s"], &[]);
    assert!(out.status.success(), "{}", describe(&out));
    s.f.s3.fail_all(503);
    assert_eq!(s.koto(ADD).status.code(), Some(3));
    s.f.s3.clear_faults();
    let out = s.f.koto_on(&other, ADD, &[]);
    assert!(out.status.success(), "{}", describe(&out));
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto_env(&["session", "flush", "s"], &[("KOTO_TICK_SESSION", "s")]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["code"], "session_conflict", "{answer}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("conflict"), "{stderr}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("unfinished line"), "{error}");
    assert_same_log(&s.log(), &torn, &describe(&out));
}

/// What an earlier command left owed is still named when the flush can't ask
/// the bucket, and the answer speaks of the unfinished line as well.
#[test]
fn a_flush_with_no_answer_names_what_was_owed_and_the_unfinished_line() {
    let s = Session::new(true);
    s.f.s3.fail_all(503);
    let out = s.koto(ADD);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(s.log_is_owed(), "{}", describe(&out));
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto(&["session", "flush", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["code"], "push_owed", "{answer}");
    assert_eq!(answer["applied"], false, "{answer}");
    assert!(answer["tail_cut"].is_null(), "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("changed nothing"), "{error}");
    assert!(error.contains("unfinished line"), "{error}");
    assert_same_log(&s.log(), &torn, &describe(&out));

    s.f.s3.clear_faults();
    let out = s.ok(&["session", "flush", "s"]);
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
}

/// The bucket answers, the cut is made, and only then the push fails: the
/// answer names the cut and doesn't claim that nothing changed. A later flush
/// sends the mark.
#[test]
fn a_flush_whose_push_fails_after_the_cut_names_the_cut() {
    let s = Session::new(true);
    let whole = s.log();
    let last = lines(&whole).last().unwrap()["seq"].clone();
    s.end_in(HALF);
    s.f.s3.fail_writes(503);
    let out = s.koto(&["session", "flush", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["code"], "push_owed", "{answer}");
    assert_eq!(answer["applied"], false, "{answer}");
    assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
    assert_eq!(answer["tail_cut"]["bytes"], HALF.len(), "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(!error.contains("changed nothing"), "{error}");
    assert!(s.log().starts_with(&whole), "{}", describe(&out));
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert!(s.log_is_owed(), "{}", describe(&out));

    s.f.s3.clear_faults();
    let out = s.ok(&["session", "flush", "s"]);
    assert!(
        only_object(&out)["tail_cut"].is_null(),
        "{}",
        describe(&out)
    );
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
}

/// The bucket answers that it has nothing of the session, so there is no
/// other copy to look at: the flush cuts and sends the log.
#[test]
fn a_flush_cuts_a_log_the_bucket_has_no_copy_of() {
    let s = Session::new(true);
    s.end_in(HALF);
    let log = s.f.log_key("s");
    let folder = &log[..=log.rfind('/').unwrap()];
    for key in s.f.s3.keys_under(folder) {
        s.f.s3.remove(&key);
    }
    assert_eq!(s.f.s3.object(&log), None);
    let out = s.ok(&["session", "flush", "s"]);
    let answer = only_object(&out);
    assert_eq!(answer["tail_cut"]["bytes"], HALF.len(), "{answer}");
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
}

/// Where a write is refused the flush cuts nothing: a session of the bucket
/// under the local backend, and one that went on elsewhere.
#[test]
fn a_flush_cuts_nothing_where_a_write_is_refused() {
    let s = Session::new(true);
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto_env(&["session", "flush", "s"], LOCAL);
    assert!(!out.status.success(), "{}", describe(&out));
    assert_same_log(&s.log(), &torn, &describe(&out));

    for run in [import, supersede] {
        let s = Session::new(true);
        let b = elsewhere(&s);
        let out = run(&s, &b);
        assert!(out.status.success(), "{}", describe(&out));
        let whole = s.log();
        s.end_in(HALF);
        s.f.s3.clear_requests();
        let out = s.koto(&["session", "flush", "s"]);
        assert!(s.log().starts_with(&whole), "{}", describe(&out));
        assert!(
            !s.log()
                .windows(b"log_tail_cut".len())
                .any(|w| w == b"log_tail_cut"),
            "{}",
            describe(&out)
        );
        let log = s.f.log_key("s");
        let sent = s.f.write_requests();
        assert!(!sent.iter().any(|r| r.contains(&log)), "{sent:?}");
    }
}

/// A log that another session of this host took over is as closed to the
/// flush's cut as to any write.
#[test]
fn a_flush_cuts_nothing_off_a_superseded_log() {
    let s = Session::new(false);
    s.ok(&[
        "init",
        "t",
        "--template",
        "demo.md",
        "--continues",
        "s",
        "--supersede",
    ]);
    assert_eq!(
        lines(&s.log()).last().unwrap()["type"],
        "session_superseded"
    );
    s.end_in(HALF);
    let torn = s.log();
    let out = s.koto(&["session", "flush", "s"]);
    assert!(!out.status.success(), "{}", describe(&out));
    assert_same_log(&s.log(), &torn, &describe(&out));
}

/// With nothing new here a flush sends nothing, also when the bucket's copy
/// ends in an unfinished line. The next event puts that copy right.
#[test]
fn a_flush_with_nothing_new_leaves_the_buckets_copy_alone() {
    let s = Session::new(true);
    bucket_ends_in(&s, HALF);
    let torn = s.f.bucket_log("s").unwrap();
    s.ok(&["status", "s"]);
    s.f.s3.clear_requests();
    let out = s.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&out)["flushed"], false, "{}", describe(&out));
    assert_eq!(s.f.write_requests(), Vec::<String>::new());
    assert_same_log(&s.f.bucket_log("s").unwrap(), &torn, &describe(&out));

    let out = s.ok(ADD);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));

    // A cut is something new: its mark goes up.
    s.end_in(HALF);
    let out = s.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&out)["flushed"], true, "{}", describe(&out));
}

/// Somebody holds the log, so the cut fails: the log stays as it was, the
/// bucket is owed nothing for it, and the flush fails.
#[test]
fn a_flush_whose_cut_fails_owes_nothing_new() {
    let s = Session::new(true);
    s.end_in(HALF);
    let torn = s.log();
    let _tick = hold_exclusive(&s.log_path());
    let out = s.koto(&["session", "flush", "s"]);
    assert!(!out.status.success(), "{}", describe(&out));
    assert_same_log(&s.log(), &torn, &describe(&out));
    assert!(!s.log_is_owed(), "{}", describe(&out));
}

/// The disk has room for the note that the log is owed, and none for the
/// log's shorter copy: the log stays as it was, and it is owed no more than
/// before.
#[test]
fn a_flush_whose_cut_finds_no_room_owes_nothing_new() {
    for owed_before in [false, true] {
        let s = Session::new(true);
        if owed_before {
            mark_log_owed(&s);
        }
        s.end_in(HALF);
        let torn = s.log();
        let out = s.koto_with_room(&["session", "flush", "s"], torn.len() as u64 / 2);
        assert!(!out.status.success(), "{}", describe(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(said.contains("the log is as it was"), "{said}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("tail_cut"));
        assert_same_log(&s.log(), &torn, &describe(&out));
        assert_eq!(s.log_is_owed(), owed_before, "{}", describe(&out));
    }
}

/// Another koto process holds what the flush needs, so nothing is wrong with
/// the bucket: the answer says who is in the way and names the same flush.
#[track_caller]
fn assert_in_use(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(3), "{}", describe(out));
    let answer = only_object(out);
    assert_eq!(answer["code"], "push_owed", "{answer}");
    assert_eq!(answer["reason"], "concurrent_access", "{answer}");
    assert_eq!(answer["applied"], false, "{answer}");
    assert_eq!(answer["push_command"], "koto session flush s", "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("another koto process"), "{error}");
    assert!(!error.contains("reachable"), "{error}");
    assert!(!error.contains("changed nothing"), "{error}");
    assert!(!error.contains(".."), "{error}");
    answer
}

/// The log is owed and ends in an unfinished line, and another process holds
/// the log's file or its append lock. The line stays, and so does what is owed
/// for it.
#[test]
fn a_flush_that_finds_the_log_in_use_says_so() {
    for path in [Session::log_path, Session::lock_path] {
        let s = Session::new(true);
        mark_log_owed(&s);
        s.end_in(HALF);
        let torn = s.log();
        let held = hold_exclusive(&path(&s));
        let out = s.koto(&["session", "flush", "s"]);
        let answer = assert_in_use(&out);
        assert!(answer["tail_cut"].is_null(), "{answer}");
        assert!(answer["error"].as_str().unwrap().contains("log"));
        assert_same_log(&s.log(), &torn, &describe(&out));
        assert!(s.log_is_owed(), "{}", describe(&out));

        drop(held);
        let out = s.ok(&["session", "flush", "s"]);
        assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
        assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
    }
}

/// Another process holds the version record. A line cut before the flush got
/// there is named all the same.
#[test]
fn a_flush_that_finds_the_version_record_in_use_says_so() {
    for tail in [&b""[..], HALF] {
        let s = Session::new(true);
        s.f.s3.fail_all(503);
        assert_eq!(s.koto(ADD).status.code(), Some(3));
        s.f.s3.clear_faults();
        s.end_in(tail);
        let dir = Fixture::session_dir_on(&s.f.host, "s");
        let held = hold_exclusive(&dir.join("version.lock"));
        let out = s.koto_env(
            &["session", "flush", "s"],
            &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "300")],
        );
        let answer = assert_in_use(&out);
        if tail.is_empty() {
            assert!(answer["tail_cut"].is_null(), "{answer}");
        } else {
            assert_eq!(answer["tail_cut"]["bytes"], tail.len(), "{answer}");
        }
        drop(held);
        s.ok(&["session", "flush", "s"]);
    }
}

/// The bucket's own answer comes first: a push that fails while another
/// process holds the log is reported as that, with the line beside it.
#[test]
fn a_push_that_fails_beside_a_log_in_use_keeps_its_reason() {
    let s = Session::new(true);
    mark_log_owed(&s);
    s.end_in(HALF);
    let _held = hold_exclusive(&s.log_path());
    s.f.s3.fail_writes(403);
    let out = s.koto(&["session", "flush", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["reason"], "credentials_rejected", "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("unfinished line"), "{error}");
}

/// The cut fails on this host, with the log owed from before: no room for the
/// shorter copy, or a directory that takes no new file. The answer names the
/// cut and the log, and doesn't blame the bucket.
#[test]
fn a_flush_whose_cut_fails_here_says_so() {
    for room in [true, false] {
        if !room && !permissions_bind() {
            continue;
        }
        let s = Session::new(true);
        mark_log_owed(&s);
        s.end_in(HALF);
        let torn = s.log();
        let flush = &["session", "flush", "s"];
        let out = if room {
            s.koto_with_room(flush, torn.len() as u64 / 2)
        } else {
            let dir = Fixture::session_dir_on(&s.f.host, "s");
            chmod(&dir, 0o500);
            let out = s.koto(flush);
            chmod(&dir, 0o700);
            out
        };
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        let answer = only_object(&out);
        assert_eq!(answer["code"], "push_owed", "{answer}");
        assert_eq!(answer["reason"], "local_failure", "{answer}");
        assert_eq!(answer["applied"], false, "{answer}");
        assert_eq!(answer["push_command"], "koto session flush s", "{answer}");
        assert!(answer["tail_cut"].is_null(), "{answer}");
        let error = answer["error"].as_str().unwrap();
        assert!(error.contains("unfinished line"), "{error}");
        assert!(error.contains(s.log_path().to_str().unwrap()), "{error}");
        assert!(!error.contains("reachable"), "{error}");
        assert_same_log(&s.log(), &torn, &describe(&out));
        assert!(s.log_is_owed(), "{}", describe(&out));
    }
}

fn mark_log_owed(s: &Session) {
    let dir = Fixture::session_dir_on(&s.f.host, "s");
    koto::session::owed::mark(&dir, OwedClass::StateLog).unwrap();
}

/// Whether permissions bind this process: root reads everything, so it can't
/// have a log it may not read.
fn permissions_bind() -> bool {
    // SAFETY: geteuid takes no arguments and can't fail.
    unsafe { libc::geteuid() != 0 }
}

fn chmod(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
}

fn chmod_log(s: &Session, mode: u32) {
    chmod(&s.log_path(), mode);
}

/// A log that can't be read may end in anything, so a flush doesn't answer
/// that all is well. A session with no log at all has nothing to look at.
#[test]
fn a_flush_of_a_log_that_can_not_be_read_fails() {
    if !permissions_bind() {
        return;
    }
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.end_in(HALF);
        let torn = s.log();
        chmod_log(&s, 0o000);
        let out = s.koto(&["session", "flush", "s"]);
        chmod_log(&s, 0o600);
        assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(said.contains("failed to read the log"), "{said}");
        assert_same_log(&s.log(), &torn, &describe(&out));

        std::fs::remove_file(s.log_path()).unwrap();
        let out = s.ok(&["session", "flush", "s"]);
        assert_eq!(only_object(&out)["flushed"], false, "{}", describe(&out));
    }
}

/// The rest of what the session owes goes up all the same, and what then
/// stays owed is named with the log.
#[test]
fn a_flush_pushes_the_rest_beside_a_log_that_can_not_be_read() {
    if !permissions_bind() {
        return;
    }
    let s = Session::new(true);
    s.f.s3.fail_all(503);
    assert_eq!(s.koto(ADD).status.code(), Some(3));
    s.f.s3.clear_faults();
    let note = s.f.key("s", "ctx/note.md");
    assert!(s.f.s3.object(&note).is_none());
    chmod_log(&s, 0o000);
    let out = s.koto(&["session", "flush", "s"]);
    chmod_log(&s, 0o600);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["code"], "push_owed", "{answer}");
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("failed to read the log"), "{error}");
    assert!(s.log_is_owed());
    assert!(s.f.s3.object(&note).is_some(), "{}", describe(&out));
}

/// Another flush pushes the log, mark included, before this one gets to it,
/// and this one's push then fails with nothing left owed. Its error still
/// says what it cut.
#[test]
fn a_flush_that_fails_with_nothing_owed_names_its_cut() {
    if !permissions_bind() {
        return;
    }
    let s = Session::new(true);
    let last = lines(&s.log()).last().unwrap()["seq"].clone();
    s.end_in(HALF);
    let first = s.spawn_held(&["session", "flush", "s"], "KOTO_TEST_PUSH_HOLD");
    s.ok(&["session", "flush", "s"]);
    assert!(!s.log_is_owed());
    chmod_log(&s, 0o000);
    let out = first.go_on();
    chmod_log(&s, 0o600);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    let answer = only_object(&out);
    assert_eq!(answer["tail_cut"]["after_seq"], last, "{answer}");
    assert_eq!(answer["tail_cut"]["bytes"], HALF.len(), "{answer}");
    assert!(answer["error"].is_string(), "{answer}");
    assert!(!s.log_is_owed(), "{}", describe(&out));
}
