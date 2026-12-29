//! A push of a session's state log that finds the bucket's copy changed,
//! once or more often, driven through the binary against the in-process
//! endpoint in `tests/support/fake_s3.rs`.
//!
//! The PUT of the log is conditional on the copy koto last saw, so a copy
//! another writer changed in between refuses it. koto then reads that copy
//! and compares the two logs, each time: the push is done when the copy
//! holds all of it, is sent again when it may replace the copy, and is a
//! `session conflict` only when each side holds an event the other lacks.
//! A copy that changes under every try leaves the push owed.
//!
//! Each test leaves the log owed first, with a tick whose upload fails, so
//! the bytes `koto session flush` is about to push are known, and builds
//! the bucket's copies from them. The endpoint changes the copy right after
//! koto read it, which is the moment that costs a push its next try.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use koto::session::owed::{self, OwedClass, OwedObject};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Output;

const BUCKET: &str = "koto-push-race";

const CLEARED: &[&str] = &[
    "KOTO_SESSION_BACKEND",
    "KOTO_SESSION_CLOUD_ENDPOINT",
    "KOTO_SESSION_CLOUD_BUCKET",
    "KOTO_SESSION_CLOUD_REGION",
    "KOTO_SESSION_CLOUD_PATH_STYLE",
    "KOTO_SESSION_CLOUD_ACCESS_KEY",
    "KOTO_SESSION_CLOUD_SECRET_KEY",
    "KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS",
    "KOTO_SESSION_CLOUD_MARKER_RETAIN_DAYS",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_PROFILE",
    "KOTO_SESSIONS_BASE",
    "KOTO_HOME",
    "KOTO_ANCHOR",
    "KOTO_DECIDER",
    "KOTO_DECIDER_API_KEY",
    "KOTO_DECIDER_ENDPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
    "KOTO_TEST_PUSH_FAULT",
];

const TEMPLATE: &str = r#"---
name: race-demo
version: "1.0"
initial_state: wait
states:
  wait:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    transitions:
      - target: done
        when:
          choice: go
      - target: wait
        when:
          choice: stay
  done:
    terminal: true
---

## wait

Wait.

## done

Done.
"#;

const STAY: &str = r#"{"choice":"stay"}"#;

/// How many PUTs of the log one push sends, the first included, before a
/// copy that changes under every one of them leaves it owed. koto reads the
/// copy after each refused PUT, so it's the number of reads too.
const TRIES: usize = 4;

/// The one more GET a look costs when no copy is there: rust-s3 sends a
/// request that failed, a 404 included, a second time.
const REPEATED: usize = 1;

/// One host with a session `s` whose newest events are owed to the bucket.
struct Race {
    _root: tempfile::TempDir,
    root: PathBuf,
    s3: FakeS3,
    /// The bucket's key of the state log.
    log_key: String,
}

impl Race {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for dir in ["home", "cache", "ws"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("ws/demo.md"), TEMPLATE).unwrap();
        std::fs::write(root.join("ws/note.txt"), "note").unwrap();
        let mut race = Race {
            _root: tmp,
            root,
            s3: FakeS3::start(BUCKET),
            log_key: String::new(),
        };
        race.ok(&["init", "s", "--template", "demo.md"]);
        race.log_key = race
            .s3
            .keys()
            .into_iter()
            .find(|k| k.ends_with("/s/koto-s.state.jsonl"))
            .expect("the session's log is in the bucket");
        race.ok(&["next", "s", "--with-data", STAY]);
        race.ok(&["next", "s", "--with-data", STAY]);
        race.s3.fail("PUT", &race.log_key, 500);
        let out = race.koto(&["next", "s", "--with-data", STAY]);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        race.s3.clear_faults();
        assert!(race.owes_log(), "{:?}", race.owed());
        assert!(race.events() > 4, "too few events for the copies below");
        race
    }

    fn koto(&self, args: &[&str]) -> Output {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(self.root.join("ws"))
            .env("HOME", self.root.join("home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "push-race-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "push-race-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        cmd.args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    /// Push the owed log with `koto session flush`, counting from here the
    /// requests [`Race::looks`] reports.
    fn flush(&self) -> Output {
        self.s3.clear_requests();
        self.koto(&["session", "flush", "s"])
    }

    fn local_log(&self) -> Vec<u8> {
        std::fs::read(self.root.join("home/.koto/sessions/s/koto-s.state.jsonl")).unwrap()
    }

    fn bucket_log(&self) -> Option<Vec<u8>> {
        self.s3.object(&self.log_key)
    }

    fn put_bucket_log(&self, copy: &[u8]) {
        self.s3.put(&self.log_key, copy);
    }

    /// Change the bucket's copy after each read of it: to the first of
    /// `copies` after the first read, and so on.
    fn after_each_look(&self, copies: &[Option<Vec<u8>>]) {
        self.s3.put_in_turn("GET", &self.log_key, copies);
    }

    /// How many times the bucket's copy of the log was read.
    fn looks(&self) -> usize {
        self.s3
            .requests()
            .iter()
            .filter(|r| r.method == "GET" && r.key == self.log_key)
            .count()
    }

    fn owed(&self) -> Vec<OwedObject> {
        owed::owed(&self.root.join("home/.koto/sessions/s"))
    }

    fn owes_log(&self) -> bool {
        self.owed()
            .contains(&OwedObject::class(OwedClass::StateLog))
    }

    /// How many events this host's log holds.
    fn events(&self) -> usize {
        lines(&self.local_log()).len() - 1
    }

    /// This host's log without its last `missing` events, which a push of
    /// the log extends. The header line ends in `mark` spaces, so two
    /// copies with different marks are different objects to the bucket.
    fn older(&self, missing: usize, mark: usize) -> Vec<u8> {
        let log = self.local_log();
        let lines = lines(&log);
        let kept = &lines[1..lines.len() - missing];
        [marked(&lines[0], mark), kept.concat()].concat()
    }

    /// This host's whole log and then `more`.
    fn whole_and(&self, more: &[u8]) -> Vec<u8> {
        [self.local_log(), more.to_vec()].concat()
    }

    /// An event line no log here holds, with the seq after this host's last.
    fn event(&self, kind: &str, payload: Value) -> Vec<u8> {
        let event = serde_json::json!({
            "seq": self.events() + 1,
            "timestamp": "2026-01-01T00:00:00Z",
            "type": kind,
            "payload": payload,
        });
        format!("{event}\n").into_bytes()
    }

    fn foreign_event(&self) -> Vec<u8> {
        self.event("from_elsewhere", serde_json::json!({}))
    }

    /// The event that names this session's successor.
    fn fence(&self) -> Vec<u8> {
        self.event(
            "session_superseded",
            serde_json::json!({
                "by": "successor",
                "by_session_id": "00000000-0000-4000-8000-000000000000",
                "actor": {},
                "at": "2026-01-01T00:00:00Z",
            }),
        )
    }

    /// A copy that lacks this host's last event and holds one of its own.
    fn diverged(&self) -> Vec<u8> {
        [self.older(1, 1), self.foreign_event()].concat()
    }
}

/// The lines of `log`, each with its newline, the header first.
fn lines(log: &[u8]) -> Vec<Vec<u8>> {
    log.split_inclusive(|&b| b == b'\n')
        .map(<[u8]>::to_vec)
        .collect()
}

/// The header line `header` with `mark` spaces before its newline.
fn marked(header: &[u8], mark: usize) -> Vec<u8> {
    let text = header.strip_suffix(b"\n").expect("a whole header line");
    [text, " ".repeat(mark).as_bytes(), b"\n"].concat()
}

fn describe(o: &Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// The one JSON object a command printed on stdout.
fn only_object(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", describe(o)))
}

/// Neither stream of `o` reports a conflict or advises keeping one side.
fn assert_no_conflict(o: &Output) {
    let all = describe(o);
    for word in ["session conflict", "session_conflict", "--keep"] {
        assert!(!all.contains(word), "{word:?} in {all}");
    }
}

/// `o` was refused as a conflict, with the advice that settles one.
fn assert_conflict(o: &Output) {
    assert_eq!(o.status.code(), Some(3), "{}", describe(o));
    let object = only_object(o);
    assert_eq!(object["code"], "session_conflict", "{}", describe(o));
    assert!(describe(o).contains("--keep"), "{}", describe(o));
}

// -- the copy at the second look --

#[test]
fn a_second_copy_that_holds_more_than_the_push_ends_it_as_done() {
    let r = Race::new();
    let longer = r.whole_and(&r.foreign_event());
    r.put_bucket_log(&r.older(1, 1));
    r.after_each_look(&[Some(longer.clone())]);
    let out = r.flush();
    assert_no_conflict(&out);
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(r.looks(), 2);
    assert_eq!(r.bucket_log(), Some(longer), "the copy was written over");
    assert!(!r.owes_log(), "{:?}", r.owed());
}

#[test]
fn a_second_copy_the_push_extends_is_replaced_by_it() {
    let r = Race::new();
    r.put_bucket_log(&r.older(2, 1));
    r.after_each_look(&[Some(r.older(1, 2))]);
    let out = r.flush();
    assert_no_conflict(&out);
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(r.looks(), 2);
    assert_eq!(r.bucket_log(), Some(r.local_log()));
    assert!(!r.owes_log(), "{:?}", r.owed());
}

#[test]
fn a_copy_gone_at_the_second_look_is_written_anew() {
    let r = Race::new();
    r.put_bucket_log(&r.older(1, 1));
    r.after_each_look(&[None]);
    let out = r.flush();
    assert_no_conflict(&out);
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(r.looks(), 2 + REPEATED);
    assert_eq!(r.bucket_log(), Some(r.local_log()));
    assert!(!r.owes_log(), "{:?}", r.owed());
}

#[test]
fn a_second_copy_that_diverged_is_a_conflict_and_stays_as_it_is() {
    let r = Race::new();
    let diverged = r.diverged();
    r.put_bucket_log(&r.older(1, 2));
    r.after_each_look(&[Some(diverged.clone())]);
    assert_conflict(&r.flush());
    assert_eq!(r.looks(), 2);
    assert_eq!(r.bucket_log(), Some(diverged));
    assert!(r.owes_log(), "{:?}", r.owed());
}

// -- the last look --

/// The copies that make every try but the last lose to a copy the push
/// extends, and the last one lose to `last`.
fn until_the_last_look(r: &Race, last: Option<Vec<u8>>) -> Vec<Option<Vec<u8>>> {
    let mut copies: Vec<Option<Vec<u8>>> = (2..TRIES).map(|mark| Some(r.older(1, mark))).collect();
    copies.push(last);
    copies
}

#[test]
fn a_copy_that_changes_under_every_try_leaves_the_push_owed_and_the_next_one_carries_it() {
    let r = Race::new();
    r.ok(&["session", "flush", "s"]);
    // The key's own upload comes before the log's, so the copy changes
    // between the command's first look at the session and its push.
    let ctx_key = r.log_key.replace("koto-s.state.jsonl", "ctx/note");
    r.s3.put_after("PUT", &ctx_key, &r.log_key, &r.older(1, 1));
    let last = r.older(1, TRIES + 1);
    r.s3.put_in_turn("GET", &r.log_key, &{
        let mut copies: Vec<_> = (2..=TRIES).map(|mark| Some(r.older(1, mark))).collect();
        copies.push(Some(last.clone()));
        copies
    });
    r.s3.clear_requests();
    let out = r.koto(&["context", "add", "s", "note", "--from-file", "note.txt"]);
    assert_no_conflict(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["reason"], "unreachable", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("kept changing"),
        "{}",
        describe(&out)
    );
    assert_eq!(r.looks(), TRIES);
    assert_ne!(r.bucket_log(), Some(r.local_log()));
    assert!(r.owes_log(), "{:?}", r.owed());

    let next = r.flush();
    assert!(next.status.success(), "{}", describe(&next));
    assert_eq!(r.bucket_log(), Some(r.local_log()));
    assert!(!r.owes_log(), "{:?}", r.owed());
}

#[test]
fn a_last_copy_that_holds_the_whole_push_ends_it_as_done() {
    let r = Race::new();
    let longer = r.whole_and(&r.foreign_event());
    for last in [longer, r.local_log()] {
        r.put_bucket_log(&r.older(1, 1));
        r.after_each_look(&until_the_last_look(&r, Some(last.clone())));
        owed::mark(&r.root.join("home/.koto/sessions/s"), OwedClass::StateLog).unwrap();
        let out = r.flush();
        assert_no_conflict(&out);
        assert!(out.status.success(), "{}", describe(&out));
        assert_eq!(r.looks(), TRIES);
        assert_eq!(r.bucket_log(), Some(last));
        assert!(!r.owes_log(), "{:?}", r.owed());
    }
}

/// The copy holds some or all of the push's events, and an unfinished line
/// after them. That line is no event the push lacks.
#[test]
fn a_copy_that_ends_in_an_unfinished_line_is_replaced() {
    let r = Race::new();
    for events in [r.older(1, 1), r.local_log()] {
        r.put_bucket_log(&[events, b"{\"seq\":9,\"type\":\"caf".to_vec()].concat());
        owed::mark(&r.root.join("home/.koto/sessions/s"), OwedClass::StateLog).unwrap();
        let out = r.flush();
        assert_no_conflict(&out);
        assert!(out.status.success(), "{}", describe(&out));
        assert_eq!(r.bucket_log(), Some(r.local_log()));
        assert!(!r.owes_log(), "{:?}", r.owed());
    }
}

/// A copy with every event of the push and an unfinished line after them isn't
/// the log this machine has: the push stays owed, and the next one replaces it.
#[test]
fn a_last_copy_with_an_unfinished_line_leaves_the_push_owed() {
    let r = Race::new();
    let torn = [r.local_log(), b"{\"seq\":9,\"type\":\"caf".to_vec()].concat();
    r.put_bucket_log(&r.older(1, 1));
    r.after_each_look(&until_the_last_look(&r, Some(torn)));
    let out = r.flush();
    assert_no_conflict(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(r.owes_log(), "{:?}", r.owed());
    let next = r.flush();
    assert!(next.status.success(), "{}", describe(&next));
    assert_eq!(r.bucket_log(), Some(r.local_log()));
}

#[test]
fn a_copy_gone_at_the_last_look_leaves_the_push_owed() {
    let r = Race::new();
    r.put_bucket_log(&r.older(1, 1));
    r.after_each_look(&until_the_last_look(&r, None));
    let out = r.flush();
    assert_no_conflict(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(only_object(&out)["code"], "push_owed", "{}", describe(&out));
    assert_eq!(r.looks(), TRIES + REPEATED);
    assert!(r.owes_log(), "{:?}", r.owed());
}

#[test]
fn a_last_copy_that_diverged_is_a_conflict_and_stays_as_it_is() {
    let r = Race::new();
    let diverged = r.diverged();
    r.put_bucket_log(&r.older(1, 1));
    r.after_each_look(&until_the_last_look(&r, Some(diverged.clone())));
    assert_conflict(&r.flush());
    assert_eq!(r.looks(), TRIES);
    assert_eq!(r.bucket_log(), Some(diverged));
    assert!(r.owes_log(), "{:?}", r.owed());
}

// -- a session its successor fenced --

#[test]
fn a_fence_beside_an_event_the_bucket_lacks_refuses_the_push_as_superseded() {
    // At the first look and at the second.
    for looks in [1, 2] {
        let r = Race::new();
        let fenced = [r.older(1, 1), r.fence()].concat();
        if looks == 1 {
            r.put_bucket_log(&fenced);
        } else {
            r.put_bucket_log(&r.older(1, 2));
            r.after_each_look(&[Some(fenced.clone())]);
        }
        let out = r.flush();
        assert_no_conflict(&out);
        assert!(!out.status.success(), "look {looks}: {}", describe(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("session_superseded"),
            "look {looks}: {}",
            describe(&out)
        );
        assert_eq!(r.looks(), looks);
        assert_eq!(r.bucket_log(), Some(fenced));
        assert!(r.owes_log(), "{:?}", r.owed());
    }
}

#[test]
fn a_fence_after_the_whole_push_leaves_the_push_done() {
    // At the first look and at the second.
    for looks in [1, 2] {
        let r = Race::new();
        let fenced = r.whole_and(&r.fence());
        if looks == 1 {
            r.put_bucket_log(&fenced);
        } else {
            r.put_bucket_log(&r.older(1, 2));
            r.after_each_look(&[Some(fenced.clone())]);
        }
        let out = r.flush();
        assert_no_conflict(&out);
        assert!(out.status.success(), "look {looks}: {}", describe(&out));
        assert_eq!(r.looks(), looks);
        assert_eq!(r.bucket_log(), Some(fenced));
        assert!(!r.owes_log(), "{:?}", r.owed());
    }
}

// -- a copy that can't be read --

#[test]
fn a_copy_that_cannot_be_read_is_no_conflict_at_any_look() {
    // Read as usual this many times, then not at all.
    for read in 0..TRIES {
        let r = Race::new();
        r.put_bucket_log(&r.older(1, 1));
        let copies: Vec<_> = (2..2 + read).map(|mark| Some(r.older(1, mark))).collect();
        r.after_each_look(&copies);
        if read == 0 {
            r.s3.fail("GET", &r.log_key, 500);
        } else {
            r.s3.fail_later("GET", &r.log_key, 500, read);
        }
        let out = r.flush();
        assert_no_conflict(&out);
        assert!(!out.status.success(), "{}", describe(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("fetching it failed"),
            "{}",
            describe(&out)
        );
        assert_eq!(
            r.bucket_log(),
            Some(r.older(1, 1 + read)),
            "the copy was written over"
        );
        assert!(r.owes_log(), "{:?}", r.owed());
    }
}
