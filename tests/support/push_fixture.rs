//! A koto on a host of its own against the in-process bucket, and another
//! writer of the same session stood in for by its marks and locks, for the
//! tests of commands whose session owes its bucket a push.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed. A test crate that includes
//! this file also declares `fake_s3` and `koto_command`.

use crate::fake_s3::FakeS3;
use crate::koto_command;
use koto::session::owed::{self, OwedClass, OwedObject};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const BUCKET: &str = "koto-push-owed";

pub const CLEARED: &[&str] = &[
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
    "KOTO_CLASSIFIER_STABILITY",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
    "KOTO_TEST_PUSH_FAULT",
    "KOTO_TEST_LOG_SYNC_FAULT",
    "KOTO_WRITE_WINDOW",
];

/// `start` moves to `middle` and `middle` to `done` on `go`; `stay` keeps
/// either where it is. `start` carries a gate that passes, for an override
/// to name.
pub const TEMPLATE: &str = r#"---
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

pub const GO: &str = r#"{"choice":"go"}"#;

/// An address nothing listens on: a connection to it is refused.
pub const REFUSING_ENDPOINT: &str = "http://127.0.0.1:9";

pub struct Host {
    pub home: PathBuf,
    pub cache: PathBuf,
    pub ws: PathBuf,
}

pub struct Fixture {
    _root: tempfile::TempDir,
    pub root: PathBuf,
    pub s3: FakeS3,
    pub host: Host,
}

impl Fixture {
    pub fn new() -> Self {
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
    pub fn host_at(root: &Path, name: &str) -> Host {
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

    pub fn other_host(&self, name: &str) -> Host {
        Self::host_at(&self.root, name)
    }

    pub fn koto_on(
        &self,
        host: &Host,
        args: &[&str],
        extra: &[(&str, &str)],
    ) -> std::process::Output {
        self.command_on(host, args, extra).output().unwrap()
    }

    /// The command [`Fixture::koto_on`] runs, not started yet.
    pub fn command_on(
        &self,
        host: &Host,
        args: &[&str],
        extra: &[(&str, &str)],
    ) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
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
        cmd.args(args);
        cmd
    }

    pub fn koto(&self, args: &[&str]) -> std::process::Output {
        self.koto_on(&self.host, args, &[])
    }

    pub fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    pub fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "demo.md"]);
    }

    pub fn next(&self, name: &str, data: &str) -> std::process::Output {
        self.koto(&["next", name, "--with-data", data])
    }

    pub fn session_dir_on(host: &Host, name: &str) -> PathBuf {
        host.home.join(".koto").join("sessions").join(name)
    }

    pub fn owed(&self, name: &str) -> Vec<OwedObject> {
        owed::owed(&Self::session_dir_on(&self.host, name))
    }

    pub fn local_log(&self, name: &str) -> Vec<u8> {
        std::fs::read(
            Self::session_dir_on(&self.host, name).join(format!("koto-{name}.state.jsonl")),
        )
        .unwrap()
    }

    /// This workspace's prefix in the bucket, learned from a probe
    /// session's keys.
    pub fn prefix(&self) -> String {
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

    pub fn key(&self, name: &str, rest: &str) -> String {
        format!("{}/{name}/{rest}", self.prefix())
    }

    pub fn log_key(&self, name: &str) -> String {
        self.key(name, &format!("koto-{name}.state.jsonl"))
    }

    pub fn bucket_log(&self, name: &str) -> Option<Vec<u8>> {
        self.s3.object(&self.log_key(name))
    }

    /// Every request since the last clear that wrote or removed an object.
    pub fn write_requests(&self) -> Vec<String> {
        self.s3
            .requests()
            .iter()
            .filter(|r| r.method == "PUT" || r.method == "DELETE" || r.method == "POST")
            .map(|r| format!("{} {}", r.method, r.key))
            .collect()
    }
}

pub fn describe(o: &std::process::Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// The one JSON object a command printed on stdout.
pub fn only_object(o: &std::process::Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one object on stdout: {}", describe(o));
    serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}: {}", describe(o)))
}

/// Another command writing the session on this host, as the ones here see
/// it: it holds the writers lock, and has marked its context write owed
/// while its push is still on the way.
pub struct OtherWriter {
    _hold: owed::WriterHold,
}

/// The key [`OtherWriter`] is adding.
pub const OTHER_KEY: &str = "other.md";

impl OtherWriter {
    pub fn start(f: &Fixture, name: &str) -> Self {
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
    pub fn owes() -> Vec<OwedObject> {
        vec![
            OwedObject::context(OTHER_KEY),
            OwedObject::class(OwedClass::ContextManifest),
            OwedObject::class(OwedClass::VersionRecord),
        ]
    }
}

/// An exclusive `flock` on `path`, held until the file is dropped.
pub fn hold_exclusive(path: &Path) -> std::fs::File {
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
pub fn owed_line(name: &str) -> String {
    format!("koto: session '{name}' still owes its bucket a push; run koto session flush {name}")
}

/// `o` says on stderr that the session `name` still owes a push: once, and
/// after everything else, so the first line stays the command's own cause.
pub fn assert_owed_line_last(o: &std::process::Output, name: &str) {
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
