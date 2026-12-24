//! The version record, `version.json` (DESIGN-koto-cloud-write-integrity,
//! Decision 5), driven through the binary against the in-process endpoint
//! in `tests/support/fake_s3.rs`.
//!
//! Each session keeps `{version, last_sync_base, machine_id}` on this host
//! and in the bucket. The record is read, moved and pushed under its own
//! lock, so two commands on one host never lose an increment or conflict
//! with each other. A bucket version that can't be read is unknown, not
//! absent: the command applies its write here and sends nothing. The local
//! record is marked synced only once the bucket confirmed what it
//! describes.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/busy_add.rs"]
mod busy_add;
#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use koto::session::owed::{self, OwedClass, OwedObject};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

const BUCKET: &str = "koto-version-record";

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
    "KOTO_TEST_VERSION_LOCK_WAIT_MS",
    "KOTO_WRITE_WINDOW",
];

/// `start` stays on `stay` and moves to `done` on `go`.
const TEMPLATE: &str = r#"---
name: version-record-demo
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
      - target: done
        when:
          choice: go
      - target: start
        when:
          choice: stay
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#;

const STAY: &str = r#"{"choice":"stay"}"#;

struct Fixture {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    s3: FakeS3,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        let make = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let home = make(path.join("home"));
        let cache = make(path.join("cache"));
        let ws = make(path.join("ws"));
        std::fs::write(ws.join("demo.md"), TEMPLATE).unwrap();
        std::fs::write(ws.join("note.txt"), "note").unwrap();
        Fixture {
            _root: root,
            home,
            cache,
            ws,
            s3: FakeS3::start(BUCKET),
        }
    }

    fn command(&self, args: &[&str], extra: &[(&str, &str)]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(&self.ws)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "version-record-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "version-record-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.args(args);
        cmd
    }

    fn koto_with(&self, args: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        self.command(args, extra).output().unwrap()
    }

    fn koto(&self, args: &[&str]) -> std::process::Output {
        self.koto_with(args, &[])
    }

    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "demo.md"]);
    }

    fn next(&self, name: &str, data: &str) -> std::process::Output {
        self.koto(&["next", name, "--with-data", data])
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.home.join(".koto").join("sessions").join(name)
    }

    fn owed(&self, name: &str) -> Vec<OwedObject> {
        owed::owed(&self.session_dir(name))
    }

    fn local_log(&self, name: &str) -> Vec<u8> {
        std::fs::read(
            self.session_dir(name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap()
    }

    /// This host's version record of `name`.
    fn local_version(&self, name: &str) -> Value {
        let path = self.session_dir(name).join("version.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    }

    /// The bucket's version record of `name`.
    fn bucket_version(&self, name: &str) -> Option<Value> {
        self.s3
            .object(&self.key(name, "version.json"))
            .map(|b| serde_json::from_slice(&b).unwrap())
    }

    /// This workspace's prefix in the bucket, learned from a probe
    /// session's keys.
    fn prefix(&self) -> String {
        let find = || {
            self.s3.keys().iter().find_map(|k| {
                k.strip_suffix("/probe/koto-probe.state.jsonl")
                    .map(String::from)
            })
        };
        if let Some(p) = find() {
            return p;
        }
        self.init("probe");
        find().expect("the probe session's state log is in the bucket")
    }

    fn key(&self, name: &str, rest: &str) -> String {
        format!("{}/{name}/{rest}", self.prefix())
    }

    /// Every request since the last clear that wrote or removed an object.
    fn write_requests(&self) -> Vec<String> {
        self.s3
            .requests()
            .iter()
            .filter(|r| r.method == "PUT" || r.method == "DELETE" || r.method == "POST")
            .map(|r| format!("{} {}", r.method, r.key))
            .collect()
    }
}

fn describe(o: &std::process::Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// The one JSON object a command printed on stdout.
fn only_object(o: &std::process::Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one object on stdout: {}", describe(o));
    serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}: {}", describe(o)))
}

/// The required objects a push object's `owed` lists.
fn required_in(object: &Value) -> Vec<OwedObject> {
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    owed.into_iter().filter(|o| o.object.required()).collect()
}

fn version_record() -> OwedObject {
    OwedObject::class(OwedClass::VersionRecord)
}

/// Whether `record` is marked synced: its base is its version.
fn synced(record: &Value) -> bool {
    record["version"] == record["last_sync_base"]
}

/// Whether a `koto context add` said its write is kept on this host and not
/// yet confirmed in the bucket. A refused add can print that too
/// (`busy_add::refused`), but it kept nothing.
fn kept_but_unpushed(out: &std::process::Output) -> bool {
    out.status.code() == Some(3)
        && !busy_add::refused(out)
        && serde_json::from_slice::<Value>(&out.stdout)
            .is_ok_and(|v| v["code"] == "push_owed" && v["applied"] == true)
}

/// An add the busy machine kept off a lock past its wait is run again once
/// the others have ended (`support/busy_add.rs`), if nothing of it is found
/// on this host or in the bucket.
///
/// Until koto#1199 is fixed, an add can also answer `push_owed` because
/// another add's push was still pending. It says its write is kept here, so
/// its event must be on the log and its content on this host at once, and
/// its key in the bucket after the next tick. At least one add must still
/// succeed plainly: adds push one after another, so the last to finish has
/// no other add's push to wait for.
///
/// The adds that said their write was kept are counted before anything else
/// can fail the test, so a lost write is reported as one whatever else went
/// wrong. One gap remains: an add that saved its write, lost it and still
/// said nothing was written looks like a true refusal, and is run again.
#[test]
fn twenty_concurrent_context_adds_on_one_host_lose_no_increment() {
    let f = Fixture::new();
    f.init("s");
    let key = |i: usize| format!("k{i:02}.md");
    let add = |i: usize| {
        let mut cmd = f.command(
            &["context", "add", "s", &key(i), "--from-file", "note.txt"],
            &[],
        );
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        cmd
    };
    let children: Vec<_> = (0..20).map(|i| add(i).spawn().unwrap()).collect();
    let mut outs: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    let ctx = f.key("s", "ctx/");
    let local_log = || String::from_utf8(f.local_log("s")).unwrap();
    // The adds that said their write is kept here, and have no event on the
    // log. Asked before the reruns too, since a rerun syncs the log again.
    let kept_but_unlogged = |outs: &[std::process::Output]| -> Vec<String> {
        let log = local_log();
        (0..20)
            .filter(|&i| kept_but_unpushed(&outs[i]))
            .map(key)
            .filter(|k| busy_add::times_added(&log, k) == 0)
            .collect()
    };
    // The same adds, when this host doesn't hold what they added.
    let note = std::fs::read(f.ws.join("note.txt")).unwrap();
    let kept_but_not_here = |outs: &[std::process::Output]| -> Vec<String> {
        let ctx = f.session_dir("s").join("ctx");
        (0..20)
            .filter(|&i| kept_but_unpushed(&outs[i]))
            .map(key)
            .filter(|k| std::fs::read(ctx.join(k)).ok().as_ref() != Some(&note))
            .collect()
    };
    let mut unlogged = kept_but_unlogged(&outs);
    let mut not_here = kept_but_not_here(&outs);
    let refused_but_wrote = busy_add::rerun_refused(
        &mut outs,
        |i| {
            let local_ctx = f.session_dir("s").join("ctx");
            let named_in = |text: Option<Vec<u8>>| {
                text.is_some_and(|t| {
                    String::from_utf8_lossy(&t).contains(&format!("\"{}\"", key(i)))
                })
            };
            local_ctx.join(key(i)).exists()
                || f.s3.object(&format!("{ctx}{}", key(i))).is_some()
                || named_in(std::fs::read(local_ctx.join("manifest.json")).ok())
                || named_in(f.s3.object(&format!("{ctx}manifest.json")))
                || named_in(Some(f.local_log("s")))
                || named_in(f.s3.object(&f.key("s", "koto-s.state.jsonl")))
        },
        |i| add(i).output().unwrap(),
    );
    unlogged.extend(kept_but_unlogged(&outs));
    not_here.extend(kept_but_not_here(&outs));

    let next = f.next("s", STAY);
    let in_bucket: BTreeSet<String> =
        f.s3.keys_under(&ctx)
            .iter()
            .map(|k| k.strip_prefix(&ctx).unwrap().to_string())
            .filter(|k| k != "manifest.json")
            .collect();
    let mut logged: Vec<String> = local_log()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| e["type"] == "context_added")
        .map(|e| e["payload"]["key"].as_str().unwrap().to_string())
        .collect();
    logged.sort();
    let lost: Vec<String> = (0..20)
        .filter(|&i| outs[i].status.success() || kept_but_unpushed(&outs[i]))
        .map(key)
        .filter(|k| !in_bucket.contains(k) || !logged.contains(k))
        .collect();
    assert!(
        lost.is_empty(),
        "adds that said their write was kept are missing: {lost:?}\nbucket: {in_bucket:?}\n\
         log: {logged:?}\nthe koto next after the adds: {}",
        describe(&next)
    );
    assert!(
        unlogged.is_empty(),
        "adds that said their write was kept here had no event on the log: {unlogged:?}"
    );
    assert!(
        not_here.is_empty(),
        "adds that said their write was kept here left other content or none on this host: \
         {not_here:?}"
    );
    assert!(
        refused_but_wrote.is_empty(),
        "adds {refused_but_wrote:?} said nothing was written, and something was"
    );
    for (i, out) in outs.iter().enumerate() {
        assert!(
            out.status.success() || kept_but_unpushed(out),
            "context add {i} on one host failed: {}",
            describe(out)
        );
    }
    assert!(
        outs.iter().any(|out| out.status.success()),
        "every add answered push_owed, and none succeeded plainly"
    );
    assert!(
        next.status.success(),
        "the koto next after the adds failed: {}",
        describe(&next)
    );

    // Each key once, and no other.
    let all: Vec<String> = (0..20).map(key).collect();
    assert_eq!(in_bucket.into_iter().collect::<Vec<_>>(), all);
    assert_eq!(logged, all);
    let local = f.local_version("s");
    let bucket = f.bucket_version("s").expect("the bucket holds the record");
    assert_eq!(bucket["version"], local["version"], "{bucket} / {local}");
    assert!(synced(&local), "{local}");
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_failed_version_record_put_leaves_it_owed_and_unsynced() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "version.json"), 500);
    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert!(required_in(&object).contains(&version_record()), "{object}");
    assert!(!synced(&f.local_version("s")), "{}", f.local_version("s"));

    f.s3.clear_faults();
    let again = f.next("s", STAY);
    assert!(again.status.success(), "{}", describe(&again));
    assert_eq!(only_object(&again)["state"], "start");
    let local = f.local_version("s");
    assert!(synced(&local), "{local}");
    assert_eq!(
        f.bucket_version("s").expect("the record went up")["version"],
        local["version"]
    );
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_failed_context_object_leaves_the_version_unsynced() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "ctx/notes.md"), 500);
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(only_object(&out)["code"], "push_owed");
    assert!(!synced(&f.local_version("s")), "{}", f.local_version("s"));
}

#[test]
fn an_unreadable_bucket_version_withholds_every_write() {
    let f = Fixture::new();
    f.init("s");
    // The first tick puts the record the next one reads.
    f.ok(&["next", "s", "--with-data", STAY]);
    assert!(f.bucket_version("s").is_some(), "the bucket holds a record");
    let before = f.local_log("s");
    f.s3.fail("GET", &f.key("s", "version.json"), 500);
    f.s3.clear_requests();
    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["reason"], "unreachable", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert!(
        f.local_log("s").len() > before.len(),
        "the tick is kept here"
    );
    assert_eq!(f.write_requests(), Vec::<String>::new());
}

#[test]
fn a_bucket_version_that_answers_404_is_a_first_push() {
    let f = Fixture::new();
    f.init("s");
    // Listed, so the record's GET is sent, and answers 404.
    f.ok(&["next", "s", "--with-data", STAY]);
    f.s3.fail("GET", &f.key("s", "version.json"), 404);
    f.s3.clear_requests();
    let out = f.next("s", STAY);
    assert!(out.status.success(), "{}", describe(&out));
    assert!(
        f.s3.requests()
            .iter()
            .any(|r| r.method == "GET" && r.key.ends_with("/version.json")),
        "the record's GET was sent"
    );
    assert!(synced(&f.local_version("s")), "{}", f.local_version("s"));
}

#[test]
fn a_bucket_version_ahead_and_not_derived_refuses_before_the_write() {
    let f = Fixture::new();
    f.init("s");
    let local = f.local_version("s");
    let ahead = serde_json::json!({
        "version": local["version"].as_u64().unwrap() + 5,
        "last_sync_base": local["version"].as_u64().unwrap() + 5,
        "machine_id": "another-host",
    });
    f.s3.put(
        &f.key("s", "version.json"),
        serde_json::to_vec(&ahead).unwrap().as_slice(),
    );
    let before = f.local_log("s");

    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert_eq!(f.local_log("s"), before, "nothing was written here");

    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert!(!f.session_dir("s").join("ctx").join("notes.md").exists());
}

#[test]
fn a_failing_migration_marker_listing_withholds_every_write() {
    let f = Fixture::new();
    f.init("s");
    // The session's listing is where a write looks for the marker before it
    // writes; the flush lists the marker's own key again later.
    f.s3.fail("LIST", &f.key("s", ""), 500);
    f.s3.fail("LIST", &f.key("s", "migrated.json"), 500);
    f.s3.clear_requests();
    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(only_object(&out)["code"], "push_owed");
    assert_eq!(
        f.write_requests(),
        Vec::<String>::new(),
        "{:#?}; {}",
        f.s3.requests()
            .iter()
            .map(|r| format!("{} {} {:?}", r.method, r.key, r.list_prefix))
            .collect::<Vec<_>>(),
        describe(&out)
    );
}

#[test]
fn a_writer_waiting_on_the_version_lock_past_its_bound_fails_as_locked() {
    use std::os::fd::AsRawFd;

    let f = Fixture::new();
    f.init("s");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(f.session_dir("s").join("version.lock"))
        .unwrap();
    // SAFETY: flock on a file descriptor this test owns.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);

    let started = std::time::Instant::now();
    let out = f.koto_with(
        &["context", "add", "s", "notes.md", "--from-file", "note.txt"],
        &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "300")],
    );
    let took = started.elapsed();
    assert!(!out.status.success(), "{}", describe(&out));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("locked"), "{}", describe(&out));
    assert!(took < std::time::Duration::from_secs(20), "took {took:?}");
    drop(lock);
}

/// The number of requests a successful `koto next` with evidence made on
/// v0.50.0 (`tests/store_mismatch_test.rs` pins the list itself). The
/// version lock is local and the version and marker checks reuse what the
/// tick already reads, so the count doesn't grow.
const V0_50_TICK_REQUESTS: usize = 9;

#[test]
fn a_successful_tick_makes_no_more_requests_than_before() {
    let f = Fixture::new();
    f.init("s");
    f.s3.clear_requests();
    let out = f.next("s", STAY);
    assert!(out.status.success(), "{}", describe(&out));
    let made: Vec<String> =
        f.s3.requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.key))
            .collect();
    assert!(
        made.len() <= V0_50_TICK_REQUESTS,
        "{} requests against v0.50.0's {V0_50_TICK_REQUESTS}: {made:#?}",
        made.len()
    );
}
