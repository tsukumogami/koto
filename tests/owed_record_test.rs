//! The owed record (DESIGN-koto-cloud-write-integrity, phase 4), driven
//! through the binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`.
//!
//! Each test fails one object's upload and reads what the session's copy
//! says the bucket is owed, with `koto::session::owed::owed`, from this
//! process: the record is a file in the session directory, so what a
//! command left behind is what a later process reads. A command whose
//! push of a required object fails exits 3 with `push_owed`
//! (`tests/push_owed_test.rs` covers that answer); these tests read the
//! record it leaves.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use koto::session::owed::{self, OwedClass, OwedObject, OWED_RECORD_FILE};
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-owed-record";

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
name: owed-demo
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

/// One host's home and cache, working in a workspace.
struct Host {
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
}

/// A test's scratch root, its bucket, and the host the tests write from.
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
        let host = Self::host_at(&path, "a", "ws");
        Fixture {
            _root: root,
            root: path,
            s3,
            host,
        }
    }

    /// A host named `name` working in workspace directory `ws`, both
    /// under the scratch root.
    fn host_at(root: &Path, name: &str, ws: &str) -> Host {
        let make = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let host = Host {
            home: make(root.join(format!("home-{name}"))),
            cache: make(root.join(format!("cache-{name}"))),
            ws: make(root.join(ws)),
        };
        std::fs::write(host.ws.join("demo.md"), TEMPLATE).unwrap();
        std::fs::write(host.ws.join("note.txt"), "note").unwrap();
        host
    }

    fn other_host(&self, name: &str, ws: &str) -> Host {
        Self::host_at(&self.root, name, ws)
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
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "owed-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "owed-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.args(args).output().unwrap()
    }

    fn koto(&self, args: &[&str]) -> std::process::Output {
        self.koto_on(&self.host, args, &[])
    }

    /// `args` run on the writing host, which must exit 0.
    fn ok(&self, args: &[&str]) {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "demo.md"]);
    }

    fn tick(&self, name: &str) {
        self.ok(&["next", name, "--with-data", r#"{"choice":"stay"}"#]);
    }

    /// `args` run on the writing host, whose push is expected to fail: the
    /// command exits 3 with `push_owed`.
    fn owed_exit(&self, args: &[&str]) {
        let out = self.koto(args);
        assert_eq!(
            out.status.code(),
            Some(3),
            "koto {args:?}: {}",
            describe(&out)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("\"push_owed\""),
            "koto {args:?}: {}",
            describe(&out)
        );
    }

    fn tick_failing(&self, name: &str) {
        self.owed_exit(&["next", name, "--with-data", r#"{"choice":"stay"}"#]);
    }

    fn add_key(&self, name: &str, key: &str) {
        self.ok(&["context", "add", name, key, "--from-file", "note.txt"]);
    }

    /// `koto context add` whose upload is expected to fail: the command
    /// refuses with exit 3 when the bucket doesn't take the key or the
    /// manifest, as it did before the record, so only that is checked.
    fn add_key_failing(&self, name: &str, key: &str) {
        let out = self.koto(&["context", "add", name, key, "--from-file", "note.txt"]);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    }

    fn session_dir_on(host: &Host, name: &str) -> PathBuf {
        host.home.join(".koto").join("sessions").join(name)
    }

    fn owed(&self, name: &str) -> Vec<OwedObject> {
        owed::owed(&Self::session_dir_on(&self.host, name))
    }

    /// This workspace's prefix in the bucket, learned from the keys a
    /// probe session's init wrote: koto derives it from the workspace, so
    /// it isn't known up front.
    fn prefix(&self) -> String {
        if !self
            .s3
            .keys()
            .iter()
            .any(|k| k.ends_with("/probe/koto-probe.state.jsonl"))
        {
            self.init("probe");
        }
        self.s3
            .keys()
            .iter()
            .find_map(|k| {
                k.strip_suffix("/probe/koto-probe.state.jsonl")
                    .map(String::from)
            })
            .expect("the probe session's state log is in the bucket")
    }

    /// The object key of `rest` in session `name`'s copy.
    fn key(&self, name: &str, rest: &str) -> String {
        format!("{}/{name}/{rest}", self.prefix())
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

/// `class` and the version record are both listed.
fn assert_owes(owed: &[OwedObject], expected: &OwedObject) {
    assert!(owed.contains(expected), "{expected:?} not in {owed:?}");
    assert!(
        owed.contains(&class(OwedClass::VersionRecord)),
        "no version record in {owed:?}"
    );
}

#[test]
fn a_state_log_upload_that_fails_leaves_the_state_log_owed() {
    let f = Fixture::new();
    f.init("s");
    assert!(f.owed("s").is_empty(), "{:?}", f.owed("s"));
    f.s3.fail("PUT", &f.key("s", "koto-s.state.jsonl"), 500);
    f.tick_failing("s");
    assert_owes(&f.owed("s"), &class(OwedClass::StateLog));
}

#[test]
fn a_template_upload_that_fails_leaves_exactly_the_template_and_version_record_owed() {
    let f = Fixture::new();
    f.s3.fail("PUT", &f.key("s", "template.json"), 500);
    f.owed_exit(&["init", "s", "--template", "demo.md"]);
    assert_eq!(
        f.owed("s"),
        [class(OwedClass::Template), class(OwedClass::VersionRecord)]
    );
}

#[test]
fn a_context_key_upload_that_fails_leaves_the_key_owed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "ctx/notes.md"), 500);
    f.add_key_failing("s", "notes.md");
    assert_owes(&f.owed("s"), &OwedObject::context("notes.md"));
}

#[test]
fn a_context_manifest_upload_that_fails_leaves_the_manifest_owed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "ctx/manifest.json"), 500);
    f.add_key_failing("s", "notes.md");
    assert_owes(&f.owed("s"), &class(OwedClass::ContextManifest));
}

#[test]
fn a_version_record_upload_that_fails_leaves_the_version_record_owed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "version.json"), 500);
    // A write that pushes at once: everything else went up.
    f.owed_exit(&["context", "add", "s", "notes.md", "--from-file", "note.txt"]);
    assert_eq!(f.owed("s"), [class(OwedClass::VersionRecord)]);
}

#[test]
fn a_tick_whose_version_record_fails_owes_it_with_the_open_batch() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "version.json"), 500);
    f.tick_failing("s");
    // The batch stays open until a flush gets all the way through, and an
    // open batch's log counts as owed: the next flush pushes it again.
    assert_eq!(
        f.owed("s"),
        [class(OwedClass::StateLog), class(OwedClass::VersionRecord)]
    );
}

#[test]
fn runs_the_bucket_takes_leave_nothing_owed_and_upload_no_record() {
    let f = Fixture::new();
    f.init("s");
    assert!(f.owed("s").is_empty(), "after init: {:?}", f.owed("s"));
    f.add_key("s", "notes.md");
    assert!(
        f.owed("s").is_empty(),
        "after context add: {:?}",
        f.owed("s")
    );
    f.tick("s");
    assert!(f.owed("s").is_empty(), "after a tick: {:?}", f.owed("s"));
    // The record never leaves the host.
    let keys = f.s3.keys();
    assert!(
        keys.iter().all(|k| !k.ends_with(OWED_RECORD_FILE)),
        "{keys:?}"
    );
    assert!(
        f.s3.requests()
            .iter()
            .all(|r| !r.key.ends_with(OWED_RECORD_FILE)),
        "a request named the record"
    );
}

#[test]
fn a_failed_push_uploads_no_record_either() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.key("s", "version.json"), 500);
    f.tick_failing("s");
    assert!(!f.owed("s").is_empty());
    f.s3.clear_requests();
    // The next tick pushes again, and fails again; the record goes nowhere.
    f.owed_exit(&["next", "s", "--with-data", r#"{"choice":"stay"}"#]);
    assert!(f
        .s3
        .requests()
        .iter()
        .all(|r| !r.key.ends_with(OWED_RECORD_FILE)));
}

#[test]
fn a_summary_upload_that_fails_owes_only_the_summary() {
    let f = Fixture::new();
    f.s3.fail("PUT", &f.key("s", "summary.json"), 500);
    f.init("s");
    assert_eq!(f.owed("s"), [class(OwedClass::Summary)]);
}

#[test]
fn a_name_index_entry_that_fails_owes_only_the_name_index() {
    let f = Fixture::new();
    let prefix = f.prefix();
    // A refusal on a bucket that declares no index: the push goes on
    // without the entry, so nothing else is owed.
    f.s3.fail("PUT", &format!("koto-names/s/{prefix}"), 403);
    f.init("s");
    assert_eq!(f.owed("s"), [class(OwedClass::NameIndex)]);
}

#[test]
fn a_process_killed_before_its_push_leaves_what_it_wrote_owed() {
    let f = Fixture::new();
    let out = f.koto_on(
        &f.host,
        &["init", "s", "--template", "demo.md"],
        &[("KOTO_TEST_PUSH_FAULT", "before_push")],
    );
    assert_eq!(out.status.code(), Some(86), "{}", describe(&out));
    // Read by this process, after the one that wrote it died.
    let owed = f.owed("s");
    assert_owes(&owed, &class(OwedClass::StateLog));
    assert!(owed.contains(&class(OwedClass::Template)), "{owed:?}");

    // A tick killed the same way leaves its log owed too.
    let f = Fixture::new();
    f.init("s");
    let out = f.koto_on(
        &f.host,
        &["next", "s", "--with-data", r#"{"choice":"stay"}"#],
        &[("KOTO_TEST_PUSH_FAULT", "before_push")],
    );
    assert_eq!(out.status.code(), Some(86), "{}", describe(&out));
    assert_owes(&f.owed("s"), &class(OwedClass::StateLog));
}

#[test]
fn a_record_that_does_not_parse_owes_every_required_class() {
    let f = Fixture::new();
    f.init("s");
    let dir = Fixture::session_dir_on(&f.host, "s");
    std::fs::write(dir.join(OWED_RECORD_FILE), b"{not json").unwrap();
    let owed = f.owed("s");
    for c in OwedClass::REQUIRED {
        if c == OwedClass::Context {
            continue;
        }
        assert!(owed.contains(&class(c)), "{c:?} not in {owed:?}");
    }
    assert!(
        owed.iter().all(|o| o.object.required()),
        "an optional class listed: {owed:?}"
    );
}

#[test]
fn a_pull_and_an_import_never_write_a_record() {
    let f = Fixture::new();
    f.init("s");
    f.add_key("s", "notes.md");
    // A stray object at the record's name, which no koto writes: neither
    // command may take it.
    f.s3.put(
        &f.key("s", OWED_RECORD_FILE),
        br#"{"owed":{"state_log":1}}"#,
    );

    let puller = f.other_host("b", "ws");
    let out = f.koto_on(
        &puller,
        &["session", "resolve", "s", "--keep", "remote"],
        &[],
    );
    assert!(out.status.success(), "pull: {}", describe(&out));
    let pulled = Fixture::session_dir_on(&puller, "s");
    assert!(pulled.join("koto-s.state.jsonl").is_file());
    assert!(!pulled.join(OWED_RECORD_FILE).exists());
    assert!(owed::owed(&pulled).is_empty(), "{:?}", owed::owed(&pulled));

    let importer = f.other_host("c", "ws-c");
    let out = f.koto_on(&importer, &["template", "compile", "demo.md"], &[]);
    assert!(out.status.success(), "compile: {}", describe(&out));
    let from = f.host.ws.display().to_string();
    let out = f.koto_on(&importer, &["session", "import", "s", "--from", &from], &[]);
    assert!(out.status.success(), "import: {}", describe(&out));
    let imported = Fixture::session_dir_on(&importer, "s");
    assert!(imported.join("koto-s.state.jsonl").is_file());
    assert!(!imported.join(OWED_RECORD_FILE).exists());
}
