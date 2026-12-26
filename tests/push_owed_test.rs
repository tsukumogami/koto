//! A writing command whose push the bucket doesn't confirm
//! (DESIGN-koto-cloud-write-integrity, Decision 3), driven through the
//! binary against the in-process endpoint in `tests/support/fake_s3.rs`.
//!
//! The write lands on this host first. If the bucket then doesn't confirm a
//! required object, the command exits 3 with one JSON object on stdout in
//! place of its answer: `push_owed` (`koto session flush` pushes it later)
//! or `session_conflict` (`koto session resolve` settles it). A command
//! that finds something still owed from an earlier one pushes it before it
//! writes, and if that fails it changes nothing (`applied: false`).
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
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-push-owed";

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
    "KOTO_WRITE_WINDOW",
];

/// `start` moves to `middle` and `middle` to `done` on `go`; `stay` keeps
/// either where it is. `start` carries a gate that passes, for an override
/// to name.
const TEMPLATE: &str = r#"---
name: push-owed-demo
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      choice:
        type: enum
        required: true
        values: [go, stay]
    gates:
      ci:
        type: command
        command: 'true'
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
        values: [go, stay]
    transitions:
      - target: done
        when:
          choice: go
      - target: middle
        when:
          choice: stay
  done:
    terminal: true
---

## start

Start here.

## middle

Now the middle.

## done

Done.
"#;

const GO: &str = r#"{"choice":"go"}"#;
const STAY: &str = r#"{"choice":"stay"}"#;

/// An address nothing listens on: a connection to it is refused.
const REFUSING_ENDPOINT: &str = "http://127.0.0.1:9";

struct Host {
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
}

struct Fixture {
    _root: tempfile::TempDir,
    root: PathBuf,
    s3: FakeS3,
    host: Host,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        let s3 = FakeS3::start(BUCKET);
        let host = Self::host_at(&path, "a");
        Fixture {
            _root: root,
            root: path,
            s3,
            host,
        }
    }

    /// A host named `name`, working in the same workspace path as every
    /// other host here, so they share the session's bucket prefix.
    fn host_at(root: &Path, name: &str) -> Host {
        let make = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let host = Host {
            home: make(root.join(format!("home-{name}"))),
            cache: make(root.join(format!("cache-{name}"))),
            ws: make(root.join("ws")),
        };
        // Hosts stand for machines with the same home path, so a template
        // cached on one is at the same place on the others.
        let shared = make(root.join("cache-of-all"));
        if !host.cache.join("koto").exists() {
            std::os::unix::fs::symlink(shared, host.cache.join("koto")).unwrap();
        }
        std::fs::write(host.ws.join("demo.md"), TEMPLATE).unwrap();
        std::fs::write(host.ws.join("note.txt"), "note").unwrap();
        host
    }

    fn other_host(&self, name: &str) -> Host {
        Self::host_at(&self.root, name)
    }

    fn koto_on(&self, host: &Host, args: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        let mut cmd = koto_command::koto();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(&host.ws)
            .env("HOME", &host.home)
            .env("XDG_CACHE_HOME", &host.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "push-owed-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "push-owed-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.args(args).output().unwrap()
    }

    fn koto(&self, args: &[&str]) -> std::process::Output {
        self.koto_on(&self.host, args, &[])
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

    fn session_dir_on(host: &Host, name: &str) -> PathBuf {
        host.home.join(".koto").join("sessions").join(name)
    }

    fn owed(&self, name: &str) -> Vec<OwedObject> {
        owed::owed(&Self::session_dir_on(&self.host, name))
    }

    fn local_log(&self, name: &str) -> Vec<u8> {
        std::fs::read(
            Self::session_dir_on(&self.host, name).join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap()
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

    fn log_key(&self, name: &str) -> String {
        self.key(name, &format!("koto-{name}.state.jsonl"))
    }

    fn bucket_log(&self, name: &str) -> Option<Vec<u8>> {
        self.s3.object(&self.log_key(name))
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

fn class(c: OwedClass) -> OwedObject {
    OwedObject::class(c)
}

/// The one JSON object a command printed on stdout.
fn only_object(o: &std::process::Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one object on stdout: {}", describe(o));
    serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}: {}", describe(o)))
}

/// The required objects `owed` lists, as parsed from a push object.
fn required_in(object: &Value) -> Vec<OwedObject> {
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    owed.into_iter().filter(|o| o.object.required()).collect()
}

/// `o` exited 3 with a `push_owed` object: `applied` as given, a push
/// command, and exactly `required` among the owed objects.
fn assert_push_owed(o: &std::process::Output, applied: bool, required: &[OwedObject]) -> Value {
    assert_eq!(o.status.code(), Some(3), "{}", describe(o));
    let object = only_object(o);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], applied, "{object}");
    assert!(
        object["push_command"]
            .as_str()
            .is_some_and(|c| c.starts_with("koto session flush ")),
        "{object}"
    );
    let mut got = required_in(&object);
    got.sort();
    let mut want = required.to_vec();
    want.sort();
    assert_eq!(got, want, "{object}");
    object
}

fn log_and_version() -> Vec<OwedObject> {
    vec![class(OwedClass::StateLog), class(OwedClass::VersionRecord)]
}

#[test]
fn init_against_a_bucket_refusing_every_write_fails_with_what_is_owed() {
    let f = Fixture::new();
    f.prefix();
    f.s3.fail_writes(500);
    let out = f.koto(&["init", "s", "--template", "demo.md"]);
    let object = assert_push_owed(
        &out,
        true,
        &[
            class(OwedClass::StateLog),
            class(OwedClass::Template),
            class(OwedClass::VersionRecord),
        ],
    );
    assert_eq!(object["state"], "start", "{object}");
    assert_eq!(object["session"], "s", "{object}");
    // The session is there locally.
    assert!(Fixture::session_dir_on(&f.host, "s")
        .join("koto-s.state.jsonl")
        .is_file());
}

#[test]
fn init_whose_template_alone_fails_owes_the_template_and_version_record() {
    let f = Fixture::new();
    f.s3.fail("PUT", &f.key("s", "template.json"), 500);
    let out = f.koto(&["init", "s", "--template", "demo.md"]);
    assert_push_owed(
        &out,
        true,
        &[class(OwedClass::Template), class(OwedClass::VersionRecord)],
    );
}

#[test]
fn each_writing_verb_fails_when_its_state_log_push_fails() {
    // `koto next` with evidence.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "middle");
    assert!(String::from_utf8_lossy(&f.local_log("s")).contains("\"middle\""));

    // `koto rewind`, after a tick that went up.
    let f = Fixture::new();
    f.init("s");
    assert!(f.next("s", GO).status.success());
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let out = f.koto(&["rewind", "s"]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");

    // `koto cancel`.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&["cancel", "s"]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert!(object["state"].is_string(), "{object}");
    assert!(f.local_log("s").len() > before.len(), "the cancel is kept");

    // A decision record.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&[
        "decisions",
        "record",
        "s",
        "--with-data",
        r#"{"choice":"keep","rationale":"because"}"#,
    ]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");
    assert!(
        f.local_log("s").len() > before.len(),
        "the decision is kept"
    );

    // An override record.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let before = f.local_log("s");
    let out = f.koto(&[
        "overrides",
        "record",
        "s",
        "--gate",
        "ci",
        "--rationale",
        "checked by hand",
        "--by",
        "session",
    ]);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "start");
    assert!(
        f.local_log("s").len() > before.len(),
        "the override is kept"
    );
}

#[test]
fn context_writes_fail_when_their_objects_fail() {
    let f = Fixture::new();
    f.init("s");
    let owed = |key: &str| {
        vec![
            OwedObject::context(key),
            class(OwedClass::ContextManifest),
            class(OwedClass::VersionRecord),
        ]
    };
    f.s3.fail("PUT", &f.key("s", "ctx/notes.md"), 500);
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_push_owed(&out, true, &owed("notes.md"));

    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    f.s3.fail("DELETE", &f.key("s", "ctx/gone.md"), 500);
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    let out = f.koto(&["context", "remove", "s", "gone.md"]);
    let object = only_object(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(object["code"], "push_owed", "{object}");
    assert!(
        required_in(&object).contains(&class(OwedClass::ContextManifest)),
        "{object}"
    );
}

#[test]
fn a_tick_reports_why_its_push_failed() {
    // Refused connections.
    let f = Fixture::new();
    f.init("s");
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[("KOTO_SESSION_CLOUD_ENDPOINT", REFUSING_ENDPOINT)],
    );
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["reason"], "unreachable", "{object}");

    // A 403 on every write.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail_writes(403);
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["reason"], "credentials_rejected", "{object}");
}

#[test]
fn a_tick_meeting_another_hosts_write_fails_with_a_conflict() {
    let f = Fixture::new();
    f.init("s");
    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", STAY], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert!(
        object["resolve_command"]
            .as_str()
            .is_some_and(|c| c.starts_with("koto session resolve s")),
        "{object}"
    );
}

#[test]
fn a_failed_tick_is_flushed_later_and_not_applied_twice() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let failed = f.next("s", GO);
    assert_push_owed(&failed, true, &log_and_version());

    f.s3.clear_faults();
    let flush = f.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&flush)["flushed"], true);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));

    // No evidence: the state the failed tick reached answers.
    let again = f.ok(&["next", "s"]);
    assert_eq!(only_object(&again)["state"], "middle");
    // The same evidence again is taken in the reached state.
    let second = f.ok(&["next", "s", "--with-data", STAY]);
    assert_eq!(only_object(&second)["state"], "middle");
    let third = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&third)["state"], "done");
}

#[test]
fn a_later_write_settles_what_a_failed_tick_left_owed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());

    // Still failing: nothing is applied.
    let before = f.local_log("s");
    let out = f.next("s", GO);
    assert_push_owed(&out, false, &log_and_version());
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");

    // Restored: the settle pushes the earlier tick, then this one goes up.
    f.s3.clear_faults();
    let out = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&out)["state"], "middle");
    let log = f.bucket_log("s").expect("the bucket holds the log");
    assert_eq!(log, f.local_log("s"));
    let text = String::from_utf8_lossy(&log);
    assert!(
        text.matches("\"transitioned\"").count() >= 2,
        "both transitions are in the bucket's log: {text}"
    );
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_write_after_another_host_advanced_the_bucket_fails_with_a_conflict() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_faults();

    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", GO], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert!(
        object["resolve_command"]
            .as_str()
            .is_some_and(|c| c.contains("koto session resolve")),
        "{object}"
    );
}

#[test]
fn flush_fails_while_anything_is_owed_and_says_when_nothing_was() {
    let f = Fixture::new();
    f.init("s");
    let clean = f.ok(&["session", "flush", "s"]);
    assert_eq!(only_object(&clean)["flushed"], false);

    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    let out = f.koto(&["session", "flush", "s"]);
    assert_push_owed(&out, false, &log_and_version());

    // An optional class alone still fails the flush.
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "summary.json"), 500);
    assert!(f.next("s", STAY).status.success());
    let out = f.koto(&["session", "flush", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{object}");
    assert!(required_in(&object).is_empty(), "{object}");
}

#[test]
fn status_lists_what_is_owed_and_writes_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_requests();
    let out = f.ok(&["status", "s"]);
    let object = only_object(&out);
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
    assert!(f.write_requests().is_empty(), "{:?}", f.write_requests());
}

#[test]
fn an_owed_summary_never_fails_a_command() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "summary.json"), 500);
    assert!(f.next("s", STAY).status.success());
    let status = f.ok(&["status", "s"]);
    let owed: Vec<OwedObject> =
        serde_json::from_value(only_object(&status)["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::Summary)), "{owed:?}");
    assert!(f.next("s", STAY).status.success());
    f.s3.clear_faults();
    f.ok(&["session", "flush", "s"]);
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
}

#[test]
fn a_last_tick_whose_push_failed_keeps_the_session_and_deletes_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["next", "s", "--with-data", GO]);
    f.s3.fail("PUT", &f.log_key("s"), 500);
    f.s3.clear_requests();
    let out = f.next("s", GO);
    let object = assert_push_owed(&out, true, &log_and_version());
    assert_eq!(object["state"], "done");
    assert!(Fixture::session_dir_on(&f.host, "s")
        .join("koto-s.state.jsonl")
        .is_file());
    let deletes: Vec<String> =
        f.s3.requests()
            .iter()
            .filter(|r| r.method == "DELETE" && !r.key.ends_with("batch-open.json"))
            .map(|r| r.key.clone())
            .collect();
    assert!(deletes.is_empty(), "{deletes:?}");
}

/// Every request since the last clear, as `METHOD key`.
fn all_requests(s3: &FakeS3) -> Vec<String> {
    s3.requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.key))
        .collect()
}

/// The `store_exception_recorded` events in a log, by payload.
fn exception_events(log: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(log)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["type"] == "store_exception_recorded")
        .map(|e| e["payload"].clone())
        .collect()
}

#[test]
fn an_offline_tick_writes_here_only_and_sends_nothing() {
    let f = Fixture::new();
    f.init("s");
    f.s3.clear_requests();
    let out = f.koto(&["--offline", "next", "s", "--with-data", GO]);
    assert!(out.status.success(), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["state"], "middle", "{object}");
    assert_eq!(object["store"]["local_only"], true, "{object}");
    assert_eq!(object["store"]["exception"], "offline", "{object}");
    let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
    assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
    assert_eq!(f.owed("s"), owed);
    let events = exception_events(&f.local_log("s"));
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "offline");
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    // The answer lists what is owed, so stderr doesn't say it again.
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("still owes its bucket a push"),
        "{}",
        describe(&out)
    );
}

#[test]
fn offline_init_creates_the_session_here_with_everything_owed() {
    let f = Fixture::new();
    f.prefix();
    f.s3.fail_all(500);
    f.s3.clear_requests();
    let out = f.koto(&["--offline", "init", "s", "--template", "demo.md"]);
    assert!(out.status.success(), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["store"]["exception"], "offline", "{object}");
    // No request at all, the existence check included.
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    let mut required: Vec<OwedObject> = f
        .owed("s")
        .into_iter()
        .filter(|o| o.object.required())
        .collect();
    required.sort();
    assert_eq!(
        required,
        vec![
            class(OwedClass::StateLog),
            class(OwedClass::Template),
            class(OwedClass::VersionRecord),
        ]
    );
    let events = exception_events(&f.local_log("s"));
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["kind"], "offline");

    // The next command without the flag pushes all of it.
    f.s3.clear_faults();
    f.ok(&["next", "s", "--with-data", STAY]);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(f.s3.object(&f.key("s", "template.json")).is_some());
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
}

#[test]
fn offline_ticks_go_up_with_the_next_normal_tick() {
    let f = Fixture::new();
    f.init("s");
    f.s3.clear_requests();
    for _ in 0..2 {
        let out = f.koto(&["--offline", "next", "s", "--with-data", STAY]);
        assert!(out.status.success(), "{}", describe(&out));
    }
    assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
    assert_eq!(exception_events(&f.local_log("s")).len(), 2);

    let out = f.ok(&["next", "s", "--with-data", GO]);
    assert_eq!(only_object(&out)["state"], "middle");
    assert!(only_object(&out).get("store").is_none());
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
}

#[test]
fn an_offline_tick_behind_another_hosts_write_meets_a_conflict_that_resolve_settles() {
    let f = Fixture::new();
    f.init("s");
    let out = f.koto(&["--offline", "next", "s", "--with-data", STAY]);
    assert!(out.status.success(), "{}", describe(&out));

    let other = f.other_host("b");
    let pulled = f.koto_on(
        &other,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(pulled.status.success(), "{}", describe(&pulled));
    let moved = f.koto_on(&other, &["next", "s", "--with-data", GO], &[]);
    assert!(moved.status.success(), "{}", describe(&moved));

    let out = f.next("s", GO);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");

    // Keeping this host's copy settles it: the bucket holds it, and
    // nothing required is owed.
    f.ok(&["session", "resolve", "s", "--keep", "local"]);
    assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    assert!(
        !f.owed("s").iter().any(|o| o.object.required()),
        "{:?}",
        f.owed("s")
    );
    f.ok(&["next", "s", "--with-data", GO]);
}

#[test]
fn the_flags_in_configuration_or_environment_change_nothing() {
    let f = Fixture::new();
    f.init("s");
    // A user configuration naming both, at the top and under `[session]`.
    let config_dir = f.host.home.join(".koto");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    let before = std::fs::read_to_string(&config).unwrap_or_default();
    std::fs::write(
        &config,
        format!(
            "offline = true\nallow_store_mismatch = true\n{before}\n[session]\noffline = true\n\
             allow_store_mismatch = true\n"
        ),
    )
    .unwrap();
    f.s3.fail_writes(500);
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[
            ("KOTO_OFFLINE", "1"),
            ("KOTO_ALLOW_STORE_MISMATCH", "1"),
            ("KOTO_SESSION_OFFLINE", "1"),
            ("KOTO_SESSION_ALLOW_STORE_MISMATCH", "1"),
        ],
    );
    // The loader ignores keys it doesn't know, so the command fails as it
    // does with no flag.
    let object = assert_push_owed(&out, true, &log_and_version());
    assert!(object.get("store").is_none(), "{object}");
    assert!(exception_events(&f.local_log("s")).is_empty());
}

/// `koto` on `f`'s host with every cloud setting removed: a process that
/// resolves the local store.
fn koto_local(f: &Fixture, args: &[&str]) -> std::process::Output {
    let mut cmd = koto_command::koto();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    cmd.current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn allow_store_mismatch_writes_this_hosts_copy_and_records_both_stores() {
    const OTHER: &str = "koto-push-owed-other";
    for second_bucket in [false, true] {
        let f = Fixture::new();
        f.init("s");
        let other = FakeS3::start(OTHER);
        let run = |args: &[&str]| {
            if second_bucket {
                f.koto_on(
                    &f.host,
                    args,
                    &[
                        ("KOTO_SESSION_CLOUD_ENDPOINT", &other.endpoint()),
                        ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
                    ],
                )
            } else {
                koto_local(&f, args)
            }
        };
        let resolved = if second_bucket {
            serde_json::json!({"kind": "cloud", "bucket": OTHER})
        } else {
            serde_json::json!({"kind": "local"})
        };
        let recorded = serde_json::json!({"kind": "cloud", "bucket": BUCKET});

        // `--offline` alone doesn't let a mismatch through.
        let before = f.local_log("s");
        let refused = run(&["--offline", "next", "s", "--with-data", GO]);
        assert_eq!(refused.status.code(), Some(3), "{}", describe(&refused));
        assert_eq!(only_object(&refused)["code"], "store_mismatch");
        assert_eq!(f.local_log("s"), before);

        f.s3.clear_requests();
        other.clear_requests();
        let out = run(&["--allow-store-mismatch", "next", "s", "--with-data", GO]);
        assert!(out.status.success(), "{}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["state"], "middle", "{object}");
        assert_eq!(object["store"]["local_only"], true, "{object}");
        assert_eq!(object["store"]["exception"], "store_mismatch", "{object}");
        assert_eq!(object["store"]["recorded"], recorded, "{object}");
        assert_eq!(object["store"]["resolved"], resolved, "{object}");
        let owed: Vec<OwedObject> = serde_json::from_value(object["owed"].clone()).unwrap();
        assert!(owed.contains(&class(OwedClass::StateLog)), "{object}");
        let events = exception_events(&f.local_log("s"));
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["kind"], "store_mismatch");
        assert_eq!(events[0]["recorded"], recorded);
        assert_eq!(events[0]["resolved"], resolved);
        assert!(all_requests(&f.s3).is_empty(), "{:#?}", all_requests(&f.s3));
        assert!(
            all_requests(&other).is_empty(),
            "{:#?}",
            all_requests(&other)
        );

        // The session's own store pushes it with its next write.
        f.ok(&["next", "s", "--with-data", STAY]);
        assert_eq!(f.bucket_log("s"), Some(f.local_log("s")));
    }
}

#[test]
fn a_mismatched_store_named_in_configuration_or_environment_is_still_refused() {
    let f = Fixture::new();
    f.init("s");
    let config_dir = f.host.home.join(".koto");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    let before = std::fs::read_to_string(&config).unwrap_or_default();
    std::fs::write(
        &config,
        format!("allow_store_mismatch = true\n{before}\n[session]\nallow_store_mismatch = true\n"),
    )
    .unwrap();
    let mut cmd = koto_command::koto();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    let out = cmd
        .current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .env("KOTO_ALLOW_STORE_MISMATCH", "1")
        .env("KOTO_OFFLINE", "1")
        .args(["next", "s", "--with-data", GO])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("store_mismatch"),
        "{}",
        describe(&out)
    );
}

/// Every file under `dir`, by relative path, with its bytes.
fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                out.insert(rel, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// Either flag on a verb that doesn't take it is a usage error, exit 2, and
/// changes nothing here or in the bucket. `koto session prune` takes
/// `--allow-store-mismatch` (it judges a candidate on another store under
/// it) and refuses `--offline`, since its removals need the bucket.
#[test]
fn the_flags_on_a_verb_that_doesnt_take_them_are_a_usage_error() {
    let f = Fixture::new();
    f.init("s");
    // Something owed, so a flush or resolve that ran would change things.
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.clear_faults();
    let dir = Fixture::session_dir_on(&f.host, "s");
    let verbs: &[&[&str]] = &[
        &["status", "s"],
        &["context", "list", "s"],
        &["session", "cleanup", "s"],
        &["session", "flush", "s"],
        &["session", "resolve", "s", "--keep", "local"],
    ];
    for flag in ["--offline", "--allow-store-mismatch"] {
        for verb in verbs {
            let before = snapshot(&dir);
            let keys = f.s3.keys();
            let mut args = vec![flag];
            args.extend_from_slice(verb);
            let out = f.koto(&args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", describe(&out));
            let object = only_object(&out);
            assert_eq!(object["code"], "invalid_usage", "{args:?}: {object}");
            assert_eq!(snapshot(&dir), before, "{args:?} changed the local copy");
            assert_eq!(f.s3.keys(), keys, "{args:?} changed the bucket");
        }
    }
    // Prune: `--offline` refused, `--allow-store-mismatch` taken.
    let before = snapshot(&dir);
    let out = f.koto(&["--offline", "session", "prune", "--all"]);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    assert_eq!(only_object(&out)["code"], "invalid_usage");
    assert_eq!(snapshot(&dir), before);
    let out = f.koto(&["--allow-store-mismatch", "session", "prune", "--all"]);
    assert_ne!(out.status.code(), Some(2), "{}", describe(&out));
}

/// Asserts `out`'s stdout, one failure object with `code`, carries nothing
/// credential-shaped (an access key id, a secret, a signed query's parts, a
/// URL with user info) and names neither exception flag as a next step.
fn assert_no_credentials(what: &str, out: &std::process::Output, code: &str) {
    assert_eq!(out.status.code(), Some(3), "{what}: {}", describe(out));
    let object = only_object(out);
    assert_eq!(object["code"], code, "{what}: {}", describe(out));
    let text = String::from_utf8_lossy(&out.stdout);
    let shapes = [
        r"AKIA[0-9A-Z]{12,}",
        r"(?i)secret",
        r"(?i)access-key",
        r"Signature=",
        r"Credential=",
        r"(?i)x-amz-",
        r#"://[^/\s"]*@"#,
        r"--offline",
        r"--allow-store-mismatch",
    ];
    for shape in shapes {
        let re = regex::Regex::new(shape).unwrap();
        assert!(
            !re.is_match(&text),
            "{what}: stdout matches {shape:?}: {text}"
        );
    }
}

/// The `push_owed`, `session_conflict` and `store_mismatch` objects carry no
/// credential-shaped string, whatever went wrong with the bucket: a 403, a
/// reply that never comes, a TLS failure, a name that doesn't resolve, and
/// an endpoint URL that carries credentials of its own. The cause goes to
/// stderr; stdout is fixed text and the session's own fields.
///
/// A conflict needs a bucket that answers, so `session_conflict` is checked
/// on the endpoints that do: the plain one and the one whose URL carries
/// credentials.
#[test]
fn the_failure_objects_carry_no_credentials() {
    const OTHER: &str = "koto-push-owed-other";
    let f = Fixture::new();
    let plain = f.s3.endpoint();
    let port = plain.rsplit(':').next().unwrap().to_string();
    let credentialed = format!(
        "http://AKIAIOSFODNN7EXAMPLE:wJalrXUtnFEMIK7MDENGbPxRfiCYsecretKEY@127.0.0.1:{port}"
    );
    let tls = plain.replacen("http://", "https://", 1);
    let unresolvable = "http://koto-push-owed.invalid:9000".to_string();

    // Each mode: a name, the endpoint, and the fault the bucket shows.
    type Fault = fn(&Fixture, &str);
    let modes: Vec<(&str, String, Fault)> = vec![
        ("a 403", plain.clone(), |f, _| f.s3.fail_writes(403)),
        ("a timeout", plain.clone(), |f, name| {
            f.s3.stall("PUT", &f.log_key(name), std::time::Duration::from_secs(120))
        }),
        ("a TLS failure", tls, |_, _| {}),
        ("a name that doesn't resolve", unresolvable, |_, _| {}),
        (
            "an endpoint with credentials",
            credentialed.clone(),
            |f, _| f.s3.fail_writes(500),
        ),
    ];
    for (i, (what, endpoint, fault)) in modes.into_iter().enumerate() {
        let name = format!("c{i}");
        f.init(&name);
        fault(&f, &name);
        let env = [("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str())];
        let out = f.koto_on(&f.host, &["next", &name, "--with-data", GO], &env);
        assert_no_credentials(what, &out, "push_owed");

        // The same endpoint, with another bucket: refused before any
        // request.
        let out = f.koto_on(
            &f.host,
            &["next", &name, "--with-data", GO],
            &[
                ("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str()),
                ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
            ],
        );
        assert_no_credentials(what, &out, "store_mismatch");
        f.s3.clear_faults();
    }

    for (what, endpoint) in [
        ("the plain endpoint", plain),
        ("an endpoint with credentials", credentialed),
    ] {
        let name = format!("k{}", what.len());
        f.init(&name);
        let other = f.other_host(&format!("b{}", what.len()));
        let pulled = f.koto_on(
            &other,
            &["session", "resolve", &name, "--keep", "remote"],
            &[],
        );
        assert!(pulled.status.success(), "{}", describe(&pulled));
        let moved = f.koto_on(&other, &["next", &name, "--with-data", STAY], &[]);
        assert!(moved.status.success(), "{}", describe(&moved));
        let out = f.koto_on(
            &f.host,
            &["next", &name, "--with-data", GO],
            &[("KOTO_SESSION_CLOUD_ENDPOINT", endpoint.as_str())],
        );
        assert_no_credentials(what, &out, "session_conflict");
    }
}

/// A last tick under either exception flag reaches a terminal koto would
/// remove the session after. Nothing is sent, so the bucket's copy can't be
/// deleted, and the tick's own transition is owed: this host's copy is the
/// only whole one, so it is kept and the answer says the removal wasn't
/// confirmed. The session's own store finishes it later.
#[test]
fn a_last_tick_under_an_exception_flag_keeps_the_session() {
    const OTHER: &str = "koto-push-owed-other";
    for flag in ["--offline", "--allow-store-mismatch"] {
        let f = Fixture::new();
        f.prefix();
        f.init("s");
        f.ok(&["next", "s", "--with-data", GO]);
        let other = FakeS3::start(OTHER);
        let other_endpoint = other.endpoint();
        let extra: Vec<(&str, &str)> = if flag == "--allow-store-mismatch" {
            vec![
                ("KOTO_SESSION_CLOUD_ENDPOINT", other_endpoint.as_str()),
                ("KOTO_SESSION_CLOUD_BUCKET", OTHER),
            ]
        } else {
            Vec::new()
        };
        f.s3.clear_requests();
        let out = f.koto_on(&f.host, &[flag, "next", "s", "--with-data", GO], &extra);
        assert!(out.status.success(), "{flag}: {}", describe(&out));
        let object = only_object(&out);
        assert_eq!(object["state"], "done", "{flag}: {object}");
        assert_eq!(
            object["retention"],
            serde_json::json!({"retained": true, "reason": "removal_unconfirmed"}),
            "{flag}: {object}"
        );
        let dir = Fixture::session_dir_on(&f.host, "s");
        assert!(dir.join("koto-s.state.jsonl").is_file(), "{flag}: removed");
        assert!(
            f.owed("s").contains(&class(OwedClass::StateLog)),
            "{flag}: {:?}",
            f.owed("s")
        );
        assert!(f.bucket_log("s").is_some(), "{flag}");
        assert!(
            all_requests(&f.s3).is_empty(),
            "{flag}: {:#?}",
            f.s3.requests()
        );
        assert!(
            all_requests(&other).is_empty(),
            "{flag}: {:#?}",
            all_requests(&other)
        );

        // The session's own store pushes what is owed, then removes it.
        let flushed = f.koto(&["session", "flush", "s"]);
        assert!(flushed.status.success(), "{flag}: {}", describe(&flushed));
        assert_eq!(f.bucket_log("s"), Some(f.local_log("s")), "{flag}");
    }
}

/// A tick whose push finds the session imported elsewhere since the tick
/// read it: the bucket refuses the push, so the write is never confirmed and
/// the command fails with the refusal's code instead of its answer.
#[test]
fn a_tick_whose_push_finds_a_migration_marker_fails_with_the_refusal() {
    let f = Fixture::new();
    f.init("s");
    let listing = format!("{}/s/", f.prefix());
    f.s3.put_after(
        "LIST",
        &listing,
        &f.key("s", "migrated.json"),
        br#"{"target":{"prefix":"elsewhere","session":"s","workspace":"/elsewhere"}}"#,
    );
    let out = f.next("s", STAY);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("session_migrated: session 's' was migrated to 's' in /elsewhere"),
        "{}",
        describe(&out)
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("\"state\":\"start\""),
        "the answer printed as if the write were confirmed: {}",
        describe(&out)
    );
}

/// A context removal whose manifest the bucket doesn't confirm keeps the
/// version record owed: the bucket's record must not say this host's
/// version is synced while its manifest still names the removed key.
#[test]
fn a_context_remove_whose_manifest_fails_keeps_the_version_record_owed() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    let version_before = f.s3.object(&f.key("s", "version.json"));
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    f.s3.clear_requests();
    let out = f.koto(&["context", "remove", "s", "gone.md"]);
    assert_push_owed(
        &out,
        true,
        &[
            class(OwedClass::ContextManifest),
            class(OwedClass::VersionRecord),
        ],
    );
    let version_puts: Vec<String> = all_requests(&f.s3)
        .into_iter()
        .filter(|r| r.starts_with("PUT ") && r.ends_with("/version.json"))
        .collect();
    assert!(version_puts.is_empty(), "{version_puts:?}");
    assert_eq!(f.s3.object(&f.key("s", "version.json")), version_before);
}

/// A context removal stopped after the key left this host and before its
/// manifest went up still owes the manifest: the mark is made before the
/// local removal, as an add's is before its write.
#[test]
fn a_context_remove_stopped_before_its_manifest_push_leaves_the_manifest_owed() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "gone.md", "--from-file", "note.txt"]);
    let object_key = f.key("s", "ctx/gone.md");
    f.s3.hold("DELETE", &object_key, std::time::Duration::from_secs(30));
    let mut cmd = koto_command::koto_std();
    for k in CLEARED {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .current_dir(&f.host.ws)
        .env("HOME", &f.host.home)
        .env("XDG_CACHE_HOME", &f.host.cache)
        .env("KOTO_SESSION_BACKEND", "cloud")
        .env("KOTO_SESSION_CLOUD_ENDPOINT", f.s3.endpoint())
        .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
        .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
        .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
        .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "push-owed-access-key")
        .env("KOTO_SESSION_CLOUD_SECRET_KEY", "push-owed-secret-key")
        .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
        .args(["context", "remove", "s", "gone.md"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !f
        .s3
        .requests()
        .iter()
        .any(|r| r.method == "DELETE" && r.key == object_key)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the removal never sent its DELETE"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let dir = Fixture::session_dir_on(&f.host, "s");
    assert!(
        !dir.join("ctx").join("gone.md").exists(),
        "not removed here"
    );
    assert!(
        f.owed("s").contains(&class(OwedClass::ContextManifest)),
        "{:?}",
        f.owed("s")
    );
}

/// A version record in the bucket that doesn't parse is unknown, not
/// absent: the write is kept here, owed, and the record isn't overwritten.
#[test]
fn an_unparseable_bucket_version_record_is_unknown_and_never_overwritten() {
    let f = Fixture::new();
    f.init("s");
    let version_key = f.key("s", "version.json");
    f.s3.put(&version_key, b"not a version record");
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    let object = only_object(&out);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    assert_eq!(object["code"], "push_owed", "{object}");
    assert_eq!(object["applied"], true, "{object}");
    assert_eq!(object["reason"], "unreachable", "{object}");
    assert_eq!(
        f.s3.object(&version_key).as_deref(),
        Some(&b"not a version record"[..])
    );
}

// ---------------------------------------------------------------------
// A command that fails while another writer of the session still owes
// ---------------------------------------------------------------------

/// Another command writing the session on this host, as the ones here see
/// it: it holds the writers lock, and has marked its context write owed
/// while its push is still on the way.
struct OtherWriter {
    _hold: owed::WriterHold,
}

/// The key [`OtherWriter`] is adding.
const OTHER_KEY: &str = "other.md";

impl OtherWriter {
    fn start(f: &Fixture, name: &str) -> Self {
        let dir = Fixture::session_dir_on(&f.host, name);
        let (hold, _alone) = owed::hold_writer(&dir).expect("the writers lock");
        hold.share();
        koto::session::sync_stamp::mark_owed(&dir, OTHER_KEY, &"0".repeat(64)).unwrap();
        for owes in [OwedClass::ContextManifest, OwedClass::VersionRecord] {
            owed::mark(&dir, owes).unwrap();
        }
        OtherWriter { _hold: hold }
    }

    /// What it still owes the bucket.
    fn owes() -> Vec<OwedObject> {
        vec![
            OwedObject::context(OTHER_KEY),
            class(OwedClass::ContextManifest),
            class(OwedClass::VersionRecord),
        ]
    }
}

/// An exclusive `flock` on `path`, held until the file is dropped.
fn hold_exclusive(path: &Path) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    // SAFETY: flock on a descriptor `file` owns.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

/// The stderr line that says a session still owes its bucket a push.
fn owed_line(name: &str) -> String {
    format!("koto: session '{name}' still owes its bucket a push; run koto session flush {name}")
}

/// `o` says on stderr that the session `name` still owes a push: once, and
/// after everything else, so the first line stays the command's own cause.
fn assert_owed_line_last(o: &std::process::Output, name: &str) {
    let stderr = String::from_utf8_lossy(&o.stderr);
    let line = owed_line(name);
    assert_eq!(
        stderr.lines().filter(|l| *l == line).count(),
        1,
        "{}",
        describe(o)
    );
    assert_eq!(
        stderr.lines().last(),
        Some(line.as_str()),
        "{}",
        describe(o)
    );
}

/// `o` is the refusal of `command` itself: exit 3 and one object naming the
/// command, with `text` in its error and nothing about a push.
fn assert_own_refusal(o: &std::process::Output, command: &str, text: &str) {
    assert_eq!(o.status.code(), Some(3), "{}", describe(o));
    let object = only_object(o);
    assert_eq!(object["command"], command, "{}", describe(o));
    let error = object["error"].as_str().unwrap_or_default();
    assert!(error.contains(text), "{}", describe(o));
    assert!(
        error.ends_with("; nothing was written, run the command again"),
        "{}",
        describe(o)
    );
    for absent in ["applied", "code", "owed", "push_command"] {
        assert!(object.get(absent).is_none(), "{absent}: {}", describe(o));
    }
}

/// Nothing of context key `key` is in session `name`, on this host or in
/// the bucket: no file, manifest entry, log event, owed key or object.
fn assert_nothing_of(f: &Fixture, name: &str, key: &str) {
    let dir = Fixture::session_dir_on(&f.host, name);
    assert!(!dir.join("ctx").join(key).exists(), "{key} is stored here");
    let names_key = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(key);
    let manifest = std::fs::read(dir.join("ctx").join("manifest.json")).unwrap_or_default();
    assert!(!names_key(&manifest), "{key} is in the manifest here");
    assert!(!names_key(&f.local_log(name)), "{key} is in the log here");
    assert!(
        !f.owed(name).contains(&OwedObject::context(key)),
        "{key} is owed: {:?}",
        f.owed(name)
    );
    assert!(
        f.s3.object(&f.key(name, &format!("ctx/{key}"))).is_none(),
        "{key} is in the bucket"
    );
    let manifest = f.s3.object(&f.key(name, "ctx/manifest.json"));
    assert!(
        !names_key(&manifest.unwrap_or_default()),
        "{key} is in the bucket's manifest"
    );
    assert!(
        !names_key(&f.bucket_log(name).unwrap_or_default()),
        "{key} is in the bucket's log"
    );
}

/// A `context add` that never got the session's version record wrote
/// nothing: it says so in its own words, whatever another writer of the
/// session still owes.
#[test]
fn a_refused_context_add_reports_its_own_error_not_another_writers_push() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    let _other = OtherWriter::start(&f, "s");
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("version.lock"));
    let out = f.koto_on(
        &f.host,
        &["context", "add", "s", "notes.md", "--from-file", "note.txt"],
        &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "200")],
    );
    assert_own_refusal(
        &out,
        "context add",
        "the session's version record is locked: another koto process holds",
    );
    assert_owed_line_last(&out, "s");
    assert_nothing_of(&f, "s", "notes.md");
    let mut owed = f.owed("s");
    owed.sort();
    let mut others = OtherWriter::owes();
    others.sort();
    assert_eq!(owed, others, "only the other writer owes anything");
}

/// The same for an add that waited out the state log's lock. The wait has
/// no shorter setting, so this test takes its ten seconds.
#[test]
fn a_context_add_refused_by_a_busy_log_reports_its_own_error() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    let _other = OtherWriter::start(&f, "s");
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("append.lock"));
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_own_refusal(
        &out,
        "context add",
        "is busy: another koto process is writing it",
    );
    assert_owed_line_last(&out, "s");
    assert_nothing_of(&f, "s", "notes.md");
}

#[test]
fn a_refused_context_remove_reports_its_own_error() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["context", "add", "s", "kept.md", "--from-file", "note.txt"]);
    let _other = OtherWriter::start(&f, "s");
    let dir = Fixture::session_dir_on(&f.host, "s");
    let _lock = hold_exclusive(&dir.join("version.lock"));
    let before = f.local_log("s");
    let out = f.koto_on(
        &f.host,
        &["context", "remove", "s", "kept.md"],
        &[("KOTO_TEST_VERSION_LOCK_WAIT_MS", "200")],
    );
    assert_own_refusal(
        &out,
        "context remove",
        "the session's version record is locked: another koto process holds",
    );
    assert_owed_line_last(&out, "s");
    assert_eq!(
        std::fs::read(dir.join("ctx").join("kept.md")).unwrap(),
        b"note"
    );
    assert_eq!(f.local_log("s"), before, "the removal is not in the log");
}

/// A tick refused before it wrote anything prints its own envelope, with
/// the exit code of the envelope's error code.
#[test]
fn a_refused_tick_prints_its_own_envelope() {
    // Evidence the state doesn't take.
    let f = Fixture::new();
    f.init("s");
    let other = OtherWriter::start(&f, "s");
    let before = f.local_log("s");
    let out = f.next("s", r#"{"choice":"neither"}"#);
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["error"]["code"], "invalid_submission", "{object}");
    assert!(object.get("applied").is_none(), "{object}");
    assert_owed_line_last(&out, "s");
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");

    // A session another command is moving.
    let _lock = hold_exclusive(&Fixture::session_dir_on(&f.host, "s").join("tick.lock"));
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", GO],
        &[("KOTO_TEST_TICK_WAIT_MS", "200")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["error"]["code"], "concurrent_access", "{object}");
    assert!(object.get("applied").is_none(), "{object}");
    assert_owed_line_last(&out, "s");
    assert_eq!(f.local_log("s"), before, "the refused tick wrote nothing");
    drop(other);
}

/// A command that reports its failure on stderr keeps stdout empty and its
/// own exit code.
#[test]
fn a_refusal_on_stderr_stays_on_stderr() {
    let f = Fixture::new();
    f.init("s");
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(&[
        "session",
        "update",
        "s",
        "--execution-dir",
        "/no/such/directory",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(out.stdout.is_empty(), "{}", describe(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr
            .lines()
            .next()
            .is_some_and(|l| l.contains("no such directory on this machine")),
        "{}",
        describe(&out)
    );
    assert_owed_line_last(&out, "s");
}

/// A bucket another host moved on refuses the write before it lands, so
/// the conflict says nothing was applied, whatever else is still owed.
#[test]
fn another_hosts_version_refuses_a_write_with_other_marks_pending() {
    let f = Fixture::new();
    f.init("s");
    let key = f.key("s", "version.json");
    let local = Fixture::session_dir_on(&f.host, "s").join("version.json");
    let version: Value = serde_json::from_slice(&std::fs::read(local).unwrap()).unwrap();
    let ahead = version["version"].as_u64().unwrap() + 5;
    f.s3.put(
        &key,
        serde_json::json!({
            "version": ahead,
            "last_sync_base": ahead,
            "machine_id": "another-host",
        })
        .to_string()
        .as_bytes(),
    );
    let _other = OtherWriter::start(&f, "s");
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "session_conflict", "{object}");
    assert_eq!(object["applied"], false, "{object}");
    assert_nothing_of(&f, "s", "notes.md");
}

/// A command that settles an earlier write first and can't says
/// `applied: false`, and nothing of its own write is anywhere. Run again
/// once the bucket answers, it lands once.
#[test]
fn nothing_of_a_write_answered_applied_false_is_anywhere() {
    let f = Fixture::new();
    f.init("s");
    f.prefix();
    f.s3.fail("PUT", &f.log_key("s"), 500);
    assert_push_owed(&f.next("s", STAY), true, &log_and_version());
    f.s3.fail_writes(500);
    let add = ["context", "add", "s", "notes.md", "--from-file", "note.txt"];
    let out = f.koto(&add);
    assert_push_owed(&out, false, &log_and_version());
    assert_nothing_of(&f, "s", "notes.md");

    f.s3.clear_faults();
    f.ok(&["session", "flush", "s"]);
    assert_nothing_of(&f, "s", "notes.md");
    f.ok(&add);
    assert_eq!(
        f.s3.object(&f.key("s", "ctx/notes.md")).as_deref(),
        Some(&b"note"[..])
    );
    let log = f.local_log("s");
    assert_eq!(f.bucket_log("s"), Some(log.clone()));
    let added = String::from_utf8_lossy(&log)
        .lines()
        .filter(|l| l.contains("\"context_added\"") && l.contains("\"key\":\"notes.md\""))
        .count();
    assert_eq!(added, 1, "the add is in the log once");
}

/// A tick whose gate wrote and which then fails still answers for that
/// write: the tick can't tell what a command it ran wrote.
#[test]
fn an_error_after_a_gate_wrote_still_says_applied() {
    let f = Fixture::new();
    let koto = koto_command::koto_bin();
    let log = Fixture::session_dir_on(&f.host, "s").join("koto-s.state.jsonl");
    let template = format!(
        r#"---
name: gate-writes-demo
version: "1.0"
initial_state: start
states:
  start:
    gates:
      writes:
        type: command
        command: '{koto} context add s made.md --from-file note.txt && echo damaged >> {log}'
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Start here.

## done

Done.
"#,
        koto = koto.display(),
        log = log.display(),
    );
    std::fs::write(f.host.ws.join("writes.md"), template).unwrap();
    f.ok(&["init", "s", "--template", "writes.md"]);
    f.s3.fail_writes(500);
    let out = f.koto(&["next", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let object = only_object(&out);
    assert_eq!(object["code"], "push_owed", "{}", describe(&out));
    assert_eq!(object["applied"], true, "{}", describe(&out));
    assert!(
        required_in(&object).contains(&OwedObject::context("made.md")),
        "{}",
        describe(&out)
    );
}

/// A command that succeeded while another writer still owes exits 3 for
/// that push. The template is the one marked, since an add doesn't send it;
/// the version record then waits for it.
///
/// This is the part of koto#1199 that is still open: an add whose own writes
/// are confirmed is to exit 0. Whoever builds that changes this test.
#[test]
fn a_successful_add_still_answers_for_another_writers_push() {
    let f = Fixture::new();
    f.init("s");
    let _other = OtherWriter::start(&f, "s");
    owed::mark(&Fixture::session_dir_on(&f.host, "s"), OwedClass::Template).unwrap();
    let out = f.koto(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_push_owed(
        &out,
        true,
        &[class(OwedClass::Template), class(OwedClass::VersionRecord)],
    );
    assert_eq!(
        f.s3.object(&f.key("s", "ctx/notes.md")).as_deref(),
        Some(&b"note"[..]),
        "the add itself is in the bucket"
    );
}
