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
