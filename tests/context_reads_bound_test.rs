//! The bound of the read spool, `context-reads.jsonl` beside a session
//! (koto#1240): the visit end that journals its reads takes them out, reads
//! older than the visit are journaled as late, and a file that grew past
//! 8 MB within a visit is summed in place.
//!
//! Every test drives the real binary in a scratch `HOME` and adds up what
//! the run journal says against the reads that were made. The unit tests in
//! `src/session/read_spool.rs` and `src/telemetry/context_reads.rs` cover the
//! orders a test can't arrange from outside.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/migration_carrier.rs"]
mod migration_carrier;

use std::io::Write;
use std::path::{Path, PathBuf};

use fake_s3::FakeS3;
use migration_carrier::{project_trust, Cloud, Host};
use serde_json::Value;
use tempfile::TempDir;

const SPOOL: &str = "context-reads.jsonl";
const JOURNAL: &str = "_run_journal.jsonl";
/// The size an append takes the file past before its lines are summed.
const SUM_AT: u64 = 8 * 1024 * 1024;

/// Two states that hand over to each other, so a session has as many visits
/// as a test wants.
const TEMPLATE: &str = r#"---
name: two-states
version: "1.0"
initial_state: a
states:
  a:
    accepts:
      go:
        type: enum
        required: true
        values: [on]
    transitions:
      - target: b
        when:
          go: on
  b:
    accepts:
      go:
        type: enum
        required: true
        values: [on]
    transitions:
      - target: a
        when:
          go: on
---

## a

First.

## b

Second.
"#;

/// A session `s` of [`TEMPLATE`] in a scratch home on the local store, in
/// state `a`, holding the key `note`.
struct Env {
    tmp: TempDir,
}

impl Env {
    fn new() -> Env {
        let env = Env {
            tmp: TempDir::new().unwrap(),
        };
        std::fs::create_dir_all(env.sessions()).unwrap();
        std::fs::write(env.dir().join("t.md"), TEMPLATE).unwrap();
        env.ok(&["init", "s", "--template", "t.md"]);
        env.ok(&["next", "s"]);
        std::fs::write(env.dir().join("v.txt"), "one").unwrap();
        env.ok(&["context", "add", "s", "note", "--from-file", "v.txt"]);
        env
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    fn sessions(&self) -> PathBuf {
        self.dir().join("sessions")
    }

    fn spool(&self) -> PathBuf {
        self.sessions().join("s").join(SPOOL)
    }

    fn cmd(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = std::process::Command::new(koto_command::koto_bin());
        cmd.args(args)
            .current_dir(self.dir())
            .env("HOME", self.dir())
            .env("KOTO_SESSIONS_BASE", self.sessions());
        for var in [
            "KOTO_HOME",
            "KOTO_ANCHOR",
            "KOTO_DISPATCHER_ANCHOR",
            "KOTO_TICK_SESSION",
            "KOTO_SESSION_BACKEND",
            "KOTO_WORKFLOWS_DIR",
            "CLAUDE_CODE_SESSION_ID",
        ] {
            cmd.env_remove(var);
        }
        cmd
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "koto {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn read_note(&self) {
        self.ok(&["context", "get", "s", "note"]);
    }

    /// End the visit the session is in by going on to the other state.
    fn go(&self) {
        self.ok(&["next", "s", "--with-data", r#"{"go":"on"}"#]);
    }

    /// The time of the event that opened the visit the session is in.
    fn opened_at(&self) -> String {
        let log = self.sessions().join("s").join("koto-s.state.jsonl");
        opened_at(&std::fs::read_to_string(log).unwrap())
    }

    fn journaled(&self) -> Vec<Value> {
        journaled(&self.sessions().join(JOURNAL), "s")
    }
}

fn opened_at(log: &str) -> String {
    log.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .rfind(|e| e["type"] == "transitioned")
        .unwrap()["timestamp"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The `context_reads` records of `session` in the journal at `path`.
fn journaled(path: &Path, session: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["kind"] == "context_reads" && r["session"] == session)
        .collect()
}

fn is_late(record: &Value) -> bool {
    record.get("koto.context.late").is_some()
}

fn count(record: &Value) -> u64 {
    record["koto.context.read_count"].as_u64().unwrap()
}

/// The reads the file holds, summed lines counted for what they sum.
fn held(spool: &Path) -> u64 {
    std::fs::read_to_string(spool)
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            match v["type"].as_str().unwrap() {
                "context_read" => 1,
                "context_reads_sum" => v["payload"]["reads"].as_u64().unwrap(),
                other => panic!("the side file holds a {other}"),
            }
        })
        .sum()
}

/// One line of the file: a read of `key` in `state` at `at` that found the
/// value whose hash is `hash`, or nothing.
fn line(at: &str, state: &str, key: &str, hash: Option<&str>) -> String {
    let hash = hash.map_or(String::new(), |h| format!(r#","hash":"{h}""#));
    let present = !hash.is_empty();
    format!(
        concat!(
            r#"{{"timestamp":"{}","type":"context_read","payload":"#,
            r#"{{"key":"{}","reader":"cli","state":"{}","present":{}{},"access":"content"}}}}"#,
            "\n"
        ),
        at, key, state, present, hash
    )
}

fn append(spool: &Path, text: &str) {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(spool)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

const EARLIER: &str = "2026-01-01T00:00:00.000Z";

/// A visit's end journals its reads as before and takes them out of the
/// file, visit after visit, and none of them is late.
#[test]
fn the_end_of_a_visit_takes_its_reads_out_of_the_file() {
    let env = Env::new();
    for reads in [3u64, 2] {
        for _ in 0..reads {
            env.read_note();
        }
        assert_eq!(
            held(&env.spool()),
            reads,
            "the visit's reads are in the file"
        );
        env.go();
        assert_eq!(
            held(&env.spool()),
            0,
            "That file has no limit and is never pruned: the ended visit's reads are still in it"
        );
    }
    let records = env.journaled();
    let shown: Vec<_> = records
        .iter()
        .map(|r| (r["koto.state"].as_str().unwrap(), count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [("a", 3, false), ("b", 2, false)]);
    for r in &records {
        assert!(
            r["koto.seq"].is_u64() && r["koto.visit.seq"].is_u64(),
            "{r}"
        );
    }
}

/// Lines older than the visit are written once, before the visit's own, one
/// record per state and key, marked late and without a visit's numbers.
#[test]
fn reads_older_than_the_visit_are_journaled_once_as_late() {
    let env = Env::new();
    let (one, two) = ("1".repeat(64), "2".repeat(64));
    append(
        &env.spool(),
        &[
            line(EARLIER, "a", "note", None),
            line(EARLIER, "a", "note", Some(&one)),
            line(EARLIER, "b", "note", Some(&one)),
            line(EARLIER, "a", "note", Some(&two)),
        ]
        .concat(),
    );
    env.read_note();
    env.go();
    let records = env.journaled();
    assert_eq!(records.len(), 3, "{records:#?}");
    let shown: Vec<_> = records
        .iter()
        .map(|r| (r["koto.state"].as_str().unwrap(), count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [("a", 3, true), ("b", 1, true), ("a", 1, false)]);
    assert_eq!(records[0]["koto.context.late"], true);
    assert_eq!(records[0]["koto.context.present_count"], 2);
    assert_eq!(records[0]["koto.context.first_hash"], one.as_str());
    assert_eq!(records[0]["koto.context.last_hash"], two.as_str());
    for r in &records[..2] {
        assert!(r.get("koto.seq").is_none(), "{r}");
        assert!(r.get("koto.visit.seq").is_none(), "{r}");
    }

    env.go();
    assert_eq!(env.journaled().len(), 3, "written once");
}

/// A visit's end whose journal write fails leaves the lines, and the next
/// one writes them as late: nothing is lost, nothing is there twice.
#[test]
fn a_failed_journal_write_leaves_the_reads_for_the_next_visits_end() {
    let env = Env::new();
    let journal = env.sessions().join(JOURNAL);
    let aside = env.sessions().join("journal-aside");
    for _ in 0..3 {
        env.read_note();
    }
    std::fs::rename(&journal, &aside).unwrap();
    std::fs::create_dir(&journal).unwrap();
    env.go();
    assert_eq!(
        held(&env.spool()),
        3,
        "the reads stay while nothing holds them"
    );
    std::fs::remove_dir(&journal).unwrap();
    std::fs::rename(&aside, &journal).unwrap();

    env.read_note();
    env.go();
    let shown: Vec<_> = env
        .journaled()
        .iter()
        .map(|r| (count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [(3, true), (1, false)]);
    assert_eq!(held(&env.spool()), 0);
}

/// A crash after the journal write and before the lines are taken out
/// leaves the file as it was. The reads are then written a second time, as
/// late only: a late count can hold reads that were already counted, and a
/// visit's own never does.
#[test]
fn a_crash_before_the_reads_are_taken_out_repeats_them_as_late_only() {
    let env = Env::new();
    for _ in 0..3 {
        env.read_note();
    }
    let before = std::fs::read(env.spool()).unwrap();
    env.go();
    // What the crash would have left.
    std::fs::write(env.spool(), before).unwrap();
    env.read_note();
    env.go();
    let shown: Vec<_> = env
        .journaled()
        .iter()
        .map(|r| (count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [(3, false), (3, true), (1, false)]);
}

/// A read made after the event that ends a visit isn't that visit's, though
/// it reached the file before koto took the visit's reads out. It stays there
/// for the visit it was made in.
#[test]
fn a_read_made_after_the_visits_end_stays_for_the_next_visit() {
    let env = Env::new();
    env.read_note();
    append(
        &env.spool(),
        &line("2999-01-01T00:00:00.000Z", "b", "note", None),
    );
    env.go();
    let shown: Vec<_> = env
        .journaled()
        .iter()
        .map(|r| (r["koto.state"].as_str().unwrap().to_string(), count(r)))
        .collect();
    assert_eq!(shown, [("a".to_string(), 1)]);
    assert_eq!(held(&env.spool()), 1, "the later read stays");
}

/// Once an append takes the file past 8 MB, its lines are summed. The
/// visit's record says what it would have said without that, and so does the
/// late one.
#[test]
fn a_visit_past_8_mb_is_summed_and_its_record_is_the_same() {
    let env = Env::new();
    let opened = env.opened_at();
    let hashes = ["3".repeat(64), "4".repeat(64), "5".repeat(64)];
    let mut text = line(EARLIER, "b", "k0", Some(&hashes[2]));
    let mut made = 0u64;
    // Up to less than one line below the size, so the next read passes it.
    let longest = line(&opened, "a", "k0", Some(&hashes[0])).len() as u64;
    while text.len() as u64 + longest < SUM_AT {
        let hash = match made {
            0..=1 => None,
            2..=9999 => Some(hashes[0].as_str()),
            _ => Some(hashes[1].as_str()),
        };
        text += &line(&opened, "a", &format!("k{}", made % 2), hash);
        made += 1;
    }
    append(&env.spool(), &text);
    env.read_note();
    let size = std::fs::metadata(env.spool()).unwrap().len();
    assert!(size < 10_000, "the file has no limit: {size} bytes");
    assert_eq!(held(&env.spool()), made + 2, "every read is still counted");

    env.go();
    let records = env.journaled();
    let shown: Vec<_> = records
        .iter()
        .map(|r| {
            (
                r["koto.context.key"].as_str().unwrap(),
                count(r),
                r["koto.context.present_count"].as_u64().unwrap(),
                is_late(r),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("k0", 1, 1, true),
            ("k0", made.div_ceil(2), made.div_ceil(2) - 1, false),
            ("k1", made / 2, made / 2 - 1, false),
            ("note", 1, 1, false),
        ]
    );
    for r in &records[1..3] {
        assert_eq!(r["koto.context.first_hash"], hashes[0].as_str());
        assert_eq!(r["koto.context.last_hash"], hashes[1].as_str());
    }
    assert_eq!(held(&env.spool()), 0);
}

/// Several processes read while others end visits, with the file summed on
/// the way: every read is in the journal or still in the file, once.
#[test]
fn reads_made_while_the_file_is_summed_and_cleared_are_counted_once() {
    const READERS: u64 = 6;
    const EACH: u64 = 25;
    let env = Env::new();
    let opened = env.opened_at();
    let one = line(&opened, "a", "note", None);
    // Full enough that the first reads take it past the size.
    let filled = SUM_AT / one.len() as u64;
    append(&env.spool(), &one.repeat(filled as usize));
    std::thread::scope(|s| {
        for _ in 0..READERS {
            s.spawn(|| {
                for _ in 0..EACH {
                    env.read_note();
                }
            });
        }
        s.spawn(|| {
            for _ in 0..20 {
                env.go();
            }
        });
    });
    let made = filled + READERS * EACH;
    let written: u64 = env.journaled().iter().map(count).sum();
    assert_eq!(
        written + held(&env.spool()),
        made,
        "{written} written, {} still in the file",
        held(&env.spool())
    );
    env.go();
    assert_eq!(env.journaled().iter().map(count).sum::<u64>(), made);
    assert_eq!(held(&env.spool()), 0);
}

/// A process that holds the file while it takes lines out doesn't stop a
/// visit's end: that one leaves the reads, and the next one writes them.
#[test]
fn a_visits_end_that_cant_take_the_file_leaves_its_reads() {
    use std::os::unix::io::AsRawFd;
    let env = Env::new();
    env.read_note();
    let held_by_another = std::fs::File::open(env.sessions().join("s")).unwrap();
    // SAFETY: flock on a descriptor the test owns until it is dropped.
    assert_eq!(
        unsafe { libc::flock(held_by_another.as_raw_fd(), libc::LOCK_EX) },
        0
    );
    env.go();
    assert!(env.journaled().is_empty(), "{:#?}", env.journaled());
    // A read never waits for it.
    env.read_note();
    assert_eq!(held(&env.spool()), 2);
    drop(held_by_another);
    env.go();
    let shown: Vec<_> = env
        .journaled()
        .iter()
        .map(|r| (count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [(1, true), (1, false)]);
}

/// A read of a cancelled session belongs to no visit and gets no record, as
/// before. The next visit's end takes it out of the file all the same.
#[test]
fn a_read_after_a_cancel_is_taken_out_and_not_journaled() {
    let env = Env::new();
    // A rewind needs a state to go back to.
    env.go();
    env.read_note();
    env.ok(&["cancel", "s"]);
    env.read_note();
    assert_eq!(
        held(&env.spool()),
        1,
        "the visit's own read is gone already"
    );
    env.ok(&["rewind", "s"]);
    assert_eq!(held(&env.spool()), 0);
    let shown: Vec<_> = env
        .journaled()
        .iter()
        .map(|r| (count(r), is_late(r)))
        .collect();
    assert_eq!(shown, [(1, false)]);
}

/// With the run journal turned off nothing is written, and the file is
/// cleared all the same.
#[test]
fn with_the_journal_off_the_file_is_still_cleared() {
    let env = Env::new();
    std::fs::create_dir_all(env.dir().join(".koto")).unwrap();
    std::fs::write(
        env.dir().join(".koto").join("config.toml"),
        "[run_journal]\nenabled = false\n",
    )
    .unwrap();
    env.read_note();
    env.go();
    assert_eq!(held(&env.spool()), 0, "That file has no limit");
    assert!(env.journaled().is_empty());
}

/// Two hosts work on one session. The reads made on the host that didn't
/// end the visit are late in its own journal, once, at the next visit it
/// ends.
#[test]
fn reads_of_a_visit_another_host_ended_are_late_in_this_hosts_journal() {
    let s3 = FakeS3::start("koto-context-reads-bound");
    let root = TempDir::new().unwrap();
    let host = |label: &str| {
        Host::new(
            root.path(),
            label,
            &Cloud {
                endpoint: s3.endpoint(),
                bucket: "koto-context-reads-bound".to_string(),
                region: "us-east-1".to_string(),
                path_style: true,
                credentials: Some(("test-access-key".into(), "test-secret-key".into())),
            },
        )
    };
    // The same folders on both, so both find the session under one name in
    // the bucket and its compiled template at one path.
    let (a, mut b) = (host("a"), host("b"));
    b.ws = a.ws.clone();
    b.cache = a.cache.clone();
    project_trust::trust(&b.home.join(".koto"), &b.ws);
    std::fs::write(a.ws.join("t.md"), TEMPLATE).unwrap();
    std::fs::write(a.ws.join("v.txt"), "one").unwrap();
    let ok = |h: &Host, args: &[&str]| {
        let run = h.koto(args);
        assert!(run.ok(), "{args:?} on {}: {}", h.label, run.describe());
    };
    let go = r#"{"go":"on"}"#;
    ok(&a, &["init", "s", "--template", "t.md"]);
    ok(&a, &["next", "s"]);
    ok(&a, &["context", "add", "s", "note", "--from-file", "v.txt"]);
    // `b` reads twice in the visit to state a, and `a` ends it.
    ok(&b, &["context", "get", "s", "note"]);
    ok(&b, &["context", "get", "s", "note"]);
    ok(&a, &["next", "s", "--with-data", go]);
    // `b` ends the visit to state b, with one read of its own.
    ok(&b, &["next", "s"]);
    ok(&b, &["context", "get", "s", "note"]);
    ok(&b, &["next", "s", "--with-data", go]);
    ok(&b, &["next", "s", "--with-data", go]);

    let of = |h: &Host| -> Vec<(String, u64, bool)> {
        let sessions = h.session_dir("s").parent().unwrap().to_path_buf();
        [h.home.join(".koto").join(JOURNAL), sessions.join(JOURNAL)]
            .iter()
            .flat_map(|p| journaled(p, "s"))
            .map(|r| {
                (
                    r["koto.state"].as_str().unwrap().to_string(),
                    count(&r),
                    is_late(&r),
                )
            })
            .collect()
    };
    assert_eq!(of(&a), []);
    assert_eq!(of(&b), [("a".into(), 2, true), ("b".into(), 1, false)]);
}
