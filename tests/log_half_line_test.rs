//! A session's log that ends in an unfinished line, as a process killed in
//! the middle of a write leaves it (koto#1368).
//!
//! The next command that writes cuts the line off and puts a mark in its
//! place, in one step. No push sends the line, no bucket copy that ends in
//! one replaces a whole log, and a line that is finished but can't be read
//! stays where it is.
//!
//! `log_tail_kept_test.rs` covers what the mark does for the run, and
//! `log_tail_bucket_test.rs` the bucket's copy.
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
use std::process::Output;

/// `after` is `whole`, then one mark for a cut of `cut` bytes, then what the
/// command wrote itself. Neither the mark nor stderr shows the piece.
fn assert_cut(whole: &[u8], after: &[u8], cut: &[u8], out: &Output) {
    assert!(after.starts_with(whole), "{}", describe(out));
    let last = lines(whole).last().unwrap()["seq"].as_u64().unwrap();
    let mark = &lines(&after[whole.len()..])[0];
    assert_eq!(mark["type"], "log_tail_cut", "{mark}");
    assert_eq!(mark["seq"], last + 1, "{mark}");
    assert_eq!(mark["payload"]["bytes"], cut.len(), "{mark}");
    assert_eq!(mark["payload"]["after_seq"], last, "{mark}");
    assert_eq!(of_type(after, "log_tail_cut").len(), 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(&format!("{} bytes", cut.len())), "{stderr}");
    assert!(stderr.contains(&format!("seq {last}")), "{stderr}");
    for shown in [stderr.as_ref(), &mark.to_string()] {
        assert!(!shown.contains("2026-12-27T00:00:"), "{shown}");
        assert!(!shown.contains("caf"), "{shown}");
    }
}

#[test]
fn the_next_write_cuts_an_unfinished_line_and_leaves_a_mark() {
    for cloud in BOTH {
        for tail in [HALF, HALF_CHARACTER] {
            let s = Session::new(cloud);
            let whole = s.log();
            s.end_in(tail);
            let out = s.ok(ADD);
            assert_cut(&whole, &s.log(), tail, &out);
            assert_eq!(of_type(&s.log(), "context_added").len(), 1);
            if cloud {
                assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
            }
        }
    }
}

/// An add stands at a stop point with half of its line written, and is killed
/// there. What it left keeps the path, and the next write cuts it off, marks
/// it and writes its own event. The bucket never gets the half.
#[test]
fn an_add_killed_in_the_middle_of_its_line_does_not_stop_the_next_write() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let whole = s.log();
        let add = s.spawn_held(ADD, "KOTO_TEST_LOG_LINE_HOLD");
        let torn = s.log();
        let part = torn.strip_prefix(whole.as_slice()).unwrap();
        assert!(part.starts_with(b"{\"seq\":"));
        assert!(!part.contains(&b'\n'));
        assert!(serde_json::from_slice::<serde_json::Value>(part).is_err());
        add.kill();
        assert_same_log(&s.log(), &torn, "after the kill");
        if cloud {
            assert_same_log(&s.f.bucket_log("s").unwrap(), &whole, "after the kill");
        }
        s.assert_needed();

        let out = s.ok(ADD);
        assert_cut(&whole, &s.log(), part, &out);
        assert_eq!(of_type(&s.log(), "context_added").len(), 1);
        if cloud {
            assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
            assert!(!s.log_is_owed());
        }
    }
}

#[test]
fn a_flush_cuts_an_unfinished_line_and_says_so_in_its_answer() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        let whole = s.log();
        s.end_in(HALF);
        let out = s.ok(&["session", "flush", "s"]);
        assert_cut(&whole, &s.log(), HALF, &out);
        let last = lines(&whole).last().unwrap()["seq"].clone();
        assert_eq!(only_object(&out)["tail_cut"]["after_seq"], last);
        if cloud {
            assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
        }
    }
}

/// Finished lines are never cut, whatever they hold; neither is a whole event
/// that lacks only its newline.
#[test]
fn only_an_unfinished_line_is_cut() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.end_in(b"{\"seq\":9,\"timestamp\":\n");
        let before = s.log();
        let out = s.koto(ADD);
        assert!(!out.status.success(), "{}", describe(&out));
        let out = s.koto(&["session", "flush", "s"]);
        assert_same_log(&s.log(), &before, &describe(&out));

        let s = Session::new(cloud);
        let whole = s.log();
        std::fs::write(s.log_path(), &whole[..whole.len() - 1]).unwrap();
        let out = s.ok(ADD);
        assert!(s.log().starts_with(&whole), "{}", describe(&out));
        assert!(of_type(&s.log(), "log_tail_cut").is_empty());
    }
}

/// Without the append lock nothing is cut, and a push that is owed still
/// sends the whole lines only. The log stays owed until a flush can cut it.
#[test]
fn a_push_leaves_an_unfinished_line_out() {
    let s = Session::new(true);
    let mut offline = vec!["--offline"];
    offline.extend_from_slice(ADD);
    s.ok(&offline);
    let whole = s.log();
    s.end_in(HALF);
    let torn = s.log();
    std::fs::remove_file(s.lock_path()).unwrap();
    std::fs::create_dir(s.lock_path()).unwrap();
    let out = s.koto(&["session", "flush", "s"]);
    let sent = s.f.bucket_log("s").unwrap();
    assert!(
        whole.starts_with(&sent),
        "{}",
        String::from_utf8_lossy(&sent)
    );
    assert_same_log(&s.log(), &torn, &describe(&out));
    assert!(s.log_is_owed(), "{}", describe(&out));

    std::fs::remove_dir(s.lock_path()).unwrap();
    let out = s.ok(&["session", "flush", "s"]);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
    assert_eq!(of_type(&s.log(), "log_tail_cut").len(), 1);
    assert!(!s.log_is_owed(), "{}", describe(&out));
}

/// The bucket holds this host's events and an unfinished line, as a koto that
/// sends such a line leaves it. The log here stays whole, and the next push
/// replaces the bucket's copy.
#[test]
fn a_bucket_copy_that_ends_in_an_unfinished_line_is_put_right() {
    let s = Session::new(true);
    let whole = s.log();
    let mut torn = whole.clone();
    torn.extend_from_slice(HALF);
    s.f.s3.put(&s.f.log_key("s"), &torn);
    let out = s.ok(&["status", "s"]);
    assert_same_log(&s.log(), &whole, &describe(&out));
    let out = s.ok(ADD);
    assert_same_log(&s.f.bucket_log("s").unwrap(), &s.log(), &describe(&out));
    assert!(of_type(&s.log(), "log_tail_cut").is_empty());
}

/// A second host whose own log ends in the unfinished line doesn't bring it
/// back into a bucket that is whole.
#[test]
fn a_second_host_with_the_unfinished_line_does_not_send_it_back() {
    let s = Session::new(true);
    let other = s.f.other_host("b");
    let out = s.f.koto_on(&other, &["status", "s"], &[]);
    assert!(out.status.success(), "{}", describe(&out));
    let theirs = Fixture::session_dir_on(&other, "s").join("koto-s.state.jsonl");
    let mut torn = std::fs::read(&theirs).unwrap();
    torn.extend_from_slice(HALF);
    std::fs::write(&theirs, &torn).unwrap();

    s.ok(ADD);
    let out = s.f.koto_on(&other, &["session", "flush", "s"], &[]);
    assert!(out.status.success(), "{}", describe(&out));
    // The other host and the bucket agree, and the add's event is in both.
    let bucket = s.f.bucket_log("s").unwrap();
    assert_same_log(&std::fs::read(&theirs).unwrap(), &bucket, &describe(&out));
    assert_eq!(of_type(&bucket, "context_added").len(), 1);
}

/// The event this host has half of is whole in the bucket: the bucket's copy
/// is taken, nothing is lost, and no mark is written.
#[test]
fn an_event_the_bucket_holds_whole_comes_back_instead_of_a_mark() {
    let s = Session::new(true);
    let before = s.log();
    s.ok(ADD);
    let whole = s.log();
    let event = &whole[before.len()..];
    let mut torn = before.clone();
    torn.extend_from_slice(&event[..event.len() / 2]);
    std::fs::write(s.log_path(), torn).unwrap();
    let out = s.ok(&["session", "flush", "s"]);
    assert_same_log(&s.log(), &whole, &describe(&out));
}

/// A finished run is rewound, and the process dies while writing that event.
/// The path stays needed until somebody runs `koto next` on the run itself.
#[test]
fn a_cut_keeps_the_path_needed_until_the_run_is_looked_at() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.finish();
        s.assert_not_needed();
        let finished = s.log();
        s.ok(&["rewind", "s"]);
        let rewound = s.log();
        let event = &rewound[finished.len()..];
        let half = &event[..event.len() / 2];

        let s = Session::new(cloud);
        s.finish();
        s.end_in(half);
        s.assert_needed();
        s.ok(&["session", "flush", "s"]);
        s.assert_needed();
        // Another write to the log isn't a look at the run.
        s.ok(ADD);
        s.assert_needed();

        s.ok(&["next", "s", "--no-cleanup"]);
        assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1);
        s.assert_not_needed();
        // A further tick has nothing to say about it.
        s.ok(&["next", "s", "--no-cleanup"]);
        assert_eq!(of_type(&s.log(), "log_tail_seen").len(), 1);
    }
}

/// A parent's tick isn't a look at its child.
#[test]
fn a_parents_tick_does_not_lift_a_childs_mark() {
    for cloud in BOTH {
        let s = Session::new(cloud);
        s.ok(&["init", "s.child", "--template", "demo.md", "--parent", "s"]);
        s.end_log_in("s.child", HALF);
        s.ok(&["session", "flush", "s.child"]);
        s.ok(&["next", "s", "--no-cleanup", "--with-data", GO]);
        let log = s.log_of("s.child");
        assert_eq!(of_type(&log, "log_tail_cut").len(), 1);
        assert!(of_type(&log, "log_tail_seen").is_empty());
    }
}
