//! A session name becomes a folder or an object's name only when it is one
//! koto gives a session, driven through the binary against the in-process
//! endpoint in `tests/support/fake_s3.rs`.
//!
//! A name can come from a log or from a listing of the bucket. A command
//! that needs the session a log names refuses, naming the session whose log
//! it is, the place in it and the name. A listing leaves the name out with
//! one warning and shows the sessions beside it.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_*` and `AWS_*` variable the tests know removed.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use fake_s3::FakeS3;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Output;

const BUCKET: &str = "koto-session-names";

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

const TEMPLATE: &str = r#"---
name: session-names-demo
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

struct Fixture {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    /// A folder outside koto's own, which nothing here may write in.
    outside: PathBuf,
    s3: FakeS3,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        let make = |name: &str| {
            let p = path.join(name);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let f = Fixture {
            home: make("home"),
            cache: make("cache"),
            ws: make("ws"),
            outside: make("outside"),
            s3: FakeS3::start(BUCKET),
            _root: root,
        };
        std::fs::write(f.ws.join("demo.md"), TEMPLATE).unwrap();
        f
    }

    fn koto(&self, args: &[&str]) -> Output {
        let mut cmd = koto_command::koto();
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
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "session-names-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "session-names-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", said(&out));
        out
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "demo.md"]);
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.home.join(".koto/sessions").join(name)
    }

    fn log_key(&self, name: &str) -> String {
        let end = format!("/{name}/koto-{name}.state.jsonl");
        self.s3
            .keys()
            .into_iter()
            .find(|k| k.ends_with(&end))
            .expect("the session's log is in the bucket")
    }

    /// This workspace's part of the bucket, from `name`'s log.
    fn prefix(&self, name: &str) -> String {
        let key = self.log_key(name);
        let end = format!("/{name}/koto-{name}.state.jsonl");
        key.strip_suffix(&end).unwrap().to_string()
    }

    /// Change each line of `name`'s log in the bucket, and drop this host's
    /// copy, so the next command starts from the bucket's.
    fn rewrite(&self, name: &str, change: impl Fn(&mut Vec<Value>)) {
        let key = self.log_key(name);
        let log = String::from_utf8(self.s3.object(&key).unwrap()).unwrap();
        let mut lines: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        change(&mut lines);
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.s3.put(&key, text.as_bytes());
        std::fs::remove_dir_all(self.dir(name)).unwrap();
        self.s3.clear_requests();
    }

    /// The name used for a session elsewhere: a path in `outside`.
    fn elsewhere(&self) -> String {
        self.outside.join("x").to_str().unwrap().to_string()
    }

    /// Put what a session named [`Self::elsewhere`] would hold in the
    /// bucket, at each object name a client could make of it.
    fn put_elsewhere(&self, prefix: &str, rest: &str, bytes: &[u8]) {
        let name = self.elsewhere();
        for sep in ["/", ""] {
            self.s3.put(&format!("{prefix}{sep}{name}/{rest}"), bytes);
        }
    }

    /// Nothing is in `outside`, and no request names it.
    fn assert_untouched(&self, out: &Output) {
        assert_eq!(files(&self.outside), Vec::<PathBuf>::new(), "{}", said(out));
        let place = self.outside.to_str().unwrap();
        for r in self.s3.requests() {
            let of = r.list_prefix.clone().unwrap_or_default();
            assert!(
                !r.key.contains(place) && !of.contains(place),
                "{} {} {of}",
                r.method,
                r.key
            );
        }
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(d) = left.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                left.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn said(o: &Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// `out` refused, naming `session`, `place` and `name`, with the way out.
fn assert_refused(out: &Output, session: &str, place: &str, name: &str) {
    let text = said(out);
    assert!(!out.status.success(), "{text}");
    for part in [
        format!("session '{session}'"),
        place.to_string(),
        format!("'{name}'"),
        "start a new one for the work".to_string(),
        "who can write to the store".to_string(),
    ] {
        assert!(text.contains(&part), "no {part:?} in {text}");
    }
}

const START_KID: &[&str] = &[
    "session",
    "start",
    "kid",
    "--parent",
    "root",
    "--needs-agent",
    "--role",
    "worker",
    "--template",
    "demo.md",
    "--inputs",
    "{}",
];

#[test]
fn a_folder_the_bucket_lists_under_no_sessions_name_is_left_out_with_one_warning() {
    let f = Fixture::new();
    f.init("root");
    let prefix = f.prefix("root");
    let log = f.s3.object(&f.log_key("root")).unwrap();
    f.s3.put(&format!("{prefix}/../koto-...state.jsonl"), &log);
    f.s3.put("koto-...state.jsonl", &log);
    f.s3.put(&format!("{prefix}/a b/koto-a b.state.jsonl"), &log);
    // Held in the bucket alone, beside the ones left out.
    let beside = String::from_utf8(log.clone())
        .unwrap()
        .replace("\"root\"", "\"beside\"");
    f.s3.put(
        &format!("{prefix}/beside/koto-beside.state.jsonl"),
        beside.as_bytes(),
    );
    f.s3.clear_requests();
    let koto_home = f.home.join(".koto");
    let top = |dir: &Path| {
        files(dir)
            .into_iter()
            .filter(|p| p.parent() == Some(dir))
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.contains("state.jsonl") || name == "cloud-sync.json" || name == "append.lock"
            })
            .collect::<Vec<_>>()
    };

    let out = f.ok(START_KID);
    assert_eq!(top(&koto_home), Vec::<PathBuf>::new(), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(err.matches("were left out").count(), 1, "{err}");
    assert!(err.contains("'..'") && err.contains("'a b'"), "{err}");

    let out = f.ok(&["session", "list"]);
    let text = said(&out);
    assert!(text.contains("beside") && text.contains("root"), "{text}");
    assert_eq!(text.matches("were left out").count(), 1, "{text}");
    for r in f.s3.requests() {
        assert!(!r.key.contains("..state"), "{} {}", r.method, r.key);
    }
}

/// Leave the object koto's check for create-only puts writes in the bucket,
/// as a delete that didn't work does. The name is spelled out here, not
/// taken from koto, because buckets already hold it.
fn leave_a_probe_object(f: &Fixture, prefix: &str) {
    f.s3.put(
        &format!("{prefix}/.koto-probe/decisions-0123456789abcdef"),
        b"probe",
    );
}

#[test]
fn kotos_own_probe_folder_is_left_out_without_a_warning() {
    let f = Fixture::new();
    f.init("root");
    f.init("other");
    // `other` is in the bucket alone, so only the bucket's listing shows it.
    std::fs::remove_dir_all(f.dir("other")).unwrap();
    let before = f.ok(&["session", "list"]);
    leave_a_probe_object(&f, &f.prefix("root"));

    let after = f.ok(&["session", "list"]);
    let text = said(&after);
    assert!(!text.contains("cloud sync"), "{text}");
    assert_eq!(before.stdout, after.stdout, "{text}");
    assert!(text.contains("root") && text.contains("other"), "{text}");
}

#[test]
fn a_name_beside_kotos_own_probe_folder_is_the_only_one_warned_about() {
    let f = Fixture::new();
    f.init("root");
    let prefix = f.prefix("root");
    leave_a_probe_object(&f, &prefix);
    f.s3.put(&format!("{prefix}/a b/x"), b"x");

    let text = said(&f.ok(&["session", "list"]));
    assert!(text.contains("the bucket lists 'a b' beside"), "{text}");
    assert_eq!(text.matches("were left out").count(), 1, "{text}");
    assert!(text.contains("root"), "{text}");
}

#[test]
fn a_name_that_only_begins_like_kotos_own_probe_folder_is_warned_about() {
    let f = Fixture::new();
    f.init("root");
    let prefix = f.prefix("root");
    leave_a_probe_object(&f, &prefix);
    f.s3.put(&format!("{prefix}/.koto-probe2/x"), b"x");

    let text = said(&f.ok(&["session", "list"]));
    assert!(
        text.contains("the bucket lists '.koto-probe2' beside"),
        "{text}"
    );
    assert_eq!(text.matches("were left out").count(), 1, "{text}");
}

#[test]
fn starting_a_session_refuses_a_recorded_parent_that_isnt_a_sessions_name() {
    let f = Fixture::new();
    f.init("root");
    let prefix = f.prefix("root");
    let name = f.elsewhere();
    f.put_elsewhere(
        &prefix,
        &format!("koto-{name}.state.jsonl"),
        b"not a session's log\n",
    );
    f.rewrite("root", |l| l[0]["parent_workflow"] = json!(name));
    let out = f.koto(START_KID);
    assert_refused(&out, "root", "parent_workflow", &name);
    f.assert_untouched(&out);
    assert!(!f.dir("kid").exists(), "{}", said(&out));
}

#[test]
fn a_tick_refuses_a_recorded_parent_that_isnt_a_sessions_name() {
    let f = Fixture::new();
    f.init("root");
    let name = f.elsewhere();
    f.rewrite("root", |l| l[0]["parent_workflow"] = json!(name));
    let out = f.koto(&["next", "root", "--with-data", r#"{"choice":"go"}"#]);
    assert_refused(&out, "root", "parent_workflow", &name);
    f.assert_untouched(&out);
}

/// Add a registered child named `name` to a log's lines.
fn register(lines: &mut Vec<Value>, name: &str) {
    let seq = lines.last().unwrap()["seq"].as_u64().unwrap() + 1;
    lines.push(json!({
        "seq": seq,
        "timestamp": "2026-01-01T00:00:00Z",
        "type": "child_registered",
        "payload": {
            "session_id": "11111111-0000-4000-8000-000000000000",
            "name": name,
            "task_name": "a",
            "epoch": 1,
        },
    }));
}

#[test]
fn a_tick_refuses_a_registered_child_that_isnt_a_sessions_name() {
    for name in ["..", "", "a/b", "."] {
        let f = Fixture::new();
        f.init("root");
        f.rewrite("root", |l| register(l, name));
        let out = f.koto(&["next", "root"]);
        assert_refused(&out, "root", "name of a registered child", name);
        f.assert_untouched(&out);
    }
    let f = Fixture::new();
    f.init("root");
    let name = f.elsewhere();
    let prefix = f.prefix("root");
    f.put_elsewhere(
        &prefix,
        &format!("koto-{name}.state.jsonl"),
        b"not a session's log\n",
    );
    f.rewrite("root", |l| register(l, &name));
    let out = f.koto(&["next", "root"]);
    assert_refused(&out, "root", "name of a registered child", &name);
    f.assert_untouched(&out);
}

#[test]
fn status_and_the_child_listing_warn_of_such_a_child_and_show_the_rest() {
    let f = Fixture::new();
    f.init("root");
    let name = format!("{}\u{1b}[31m", f.elsewhere());
    f.rewrite("root", |l| register(l, &name));
    for args in [
        &["status", "root"][..],
        &["workflows", "--children", "root"][..],
    ] {
        let out = f.ok(args);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            err.matches("name of a registered child").count(),
            1,
            "{err}"
        );
        assert!(!err.contains('\u{1b}'), "{err:?}");
        f.assert_untouched(&out);
    }
}

#[test]
fn cleanup_warns_of_a_recorded_parent_that_isnt_a_sessions_name_and_removes_the_session() {
    let f = Fixture::new();
    f.init("root");
    f.ok(&[
        "next",
        "root",
        "--with-data",
        r#"{"choice":"go"}"#,
        "--no-cleanup",
    ]);
    let name = f.elsewhere();
    f.rewrite("root", |l| l[0]["parent_workflow"] = json!(name));
    f.ok(&["status", "root"]);
    let out = f.ok(&["session", "cleanup", "root"]);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        err.contains("parent_workflow") && err.contains(&name),
        "{err}"
    );
    f.assert_untouched(&out);
    assert!(!f.dir("root").exists(), "{}", said(&out));
}

#[test]
fn observing_refuses_a_recorded_predecessor_that_isnt_a_sessions_name() {
    let f = Fixture::new();
    f.ok(&[
        "session",
        "anchor",
        "open",
        "--harness-session=h1",
        "--source=startup",
    ]);
    let anchor = "anchor-h1";
    let prefix = f.prefix(anchor);
    let name = f.elsewhere();
    let body = br#"{"v":1,"key":"k1","at":"2026-01-01T00:00:00Z"}"#;
    let manifest = json!({"keys": {"koto/anchor/observed": {
        "created_at": "2026-01-01T00:00:00Z",
        "size": body.len(),
        "hash": koto::cache::sha256_hex(body),
    }}});
    f.put_elsewhere(&prefix, "ctx/koto/anchor/observed", body);
    f.put_elsewhere(
        &prefix,
        "ctx/manifest.json",
        manifest.to_string().as_bytes(),
    );
    f.rewrite(anchor, |lines| {
        for l in lines {
            if l["type"] == "anchor_started" {
                l["payload"]["predecessor"] = json!(name);
            }
        }
    });
    f.ok(&["status", anchor]);
    f.s3.clear_requests();
    let out = f.koto(&[
        "session",
        "anchor",
        "observe",
        "--anchor",
        anchor,
        "--inherit",
    ]);
    assert_refused(&out, anchor, "anchor_started.predecessor", &name);
    f.assert_untouched(&out);
}

/// koto puts `~` in the names of copies it moves aside, which a person can't
/// choose. A session so named is listed, read and pulled like any other.
#[test]
fn a_copy_koto_named_with_a_tilde_is_read_from_the_bucket_as_before() {
    let f = Fixture::new();
    f.init("root");
    let prefix = f.prefix("root");
    let log = String::from_utf8(f.s3.object(&f.log_key("root")).unwrap()).unwrap();
    let aside = log.replace("\"root\"", "\"root~1\"");
    f.s3.put(
        &format!("{prefix}/root~1/koto-root~1.state.jsonl"),
        aside.as_bytes(),
    );
    f.rewrite("root", |l| l[0]["parent_workflow"] = json!("root~1"));
    let out = f.ok(START_KID);
    assert!(!said(&out).contains("were left out"), "{}", said(&out));
    let text = said(&f.ok(&["session", "list"]));
    assert!(text.contains("root~1"), "{text}");
}
