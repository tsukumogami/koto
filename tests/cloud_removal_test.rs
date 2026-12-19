//! Removing a cloud session, and looking one up before creating it
//! (DESIGN-koto-cloud-write-integrity, Decision 6), driven through the
//! binary against the in-process endpoint in `tests/support/fake_s3.rs`.
//!
//! A removal deletes this host's copy only after nothing required is owed
//! and the bucket confirmed its delete; when either doesn't hold,
//! `koto session cleanup` and `koto session prune` exit 3 with one JSON
//! object whose `code` is `removal_unconfirmed` and keep the local copy,
//! and a last tick reports the session retained. `koto init` and
//! `koto session start` refuse with `session_lookup_failed` when the
//! existence check can't finish, instead of reading it as "absent".
//! `koto session resolve --keep remote`, `koto session update --execution-dir` and the
//! rename a `koto rewind` makes name the objects they couldn't move.
//!
//! Every command starts from a disposable `HOME` and workspace with every
//! `KOTO_SESSION_*` and `AWS_*` variable removed; no test reaches a real
//! bucket or the host's koto home.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/migration_carrier.rs"]
mod migration_carrier;

use fake_s3::FakeS3;
use migration_carrier::prefix_of;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

const BUCKET: &str = "koto-cloud-removal";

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
    "KOTO_DISPATCHER_ANCHOR",
    "KOTO_DECIDER",
    "KOTO_DECIDER_API_KEY",
    "KOTO_DECIDER_ENDPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "KOTO_WORKFLOWS_DIR",
    "KOTO_TEST_PUSH_FAULT",
    "KOTO_TEST_IMPORT_FAULT",
    "KOTO_WRITE_WINDOW",
    "KOTO_RETENTION_KEEP",
    "KOTO_RETENTION_IDLE_PERIOD",
    "KOTO_RETENTION_STALE_AFTER",
];

/// `start` moves to `middle` and `middle` to `done` on `go`; `stay` keeps
/// either where it is. `done` is a non-failure terminal, so the tick that
/// reaches it removes the session.
const TEMPLATE: &str = r#"---
name: cloud-removal-demo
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

/// A parent whose `plan` state materializes children from `tasks`.
const PARENT_TEMPLATE: &str = r#"---
name: removal-parent
version: "1.0"
initial_state: gather
states:
  gather:
    transitions:
      - target: plan
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      finalize:
        type: enum
        required: false
        values: [yes]
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: child.md
    transitions:
      - target: summarize
        when:
          finalize: yes
  summarize:
    terminal: true
---

## gather

Gather requirements.

## plan

Plan the batch.

## summarize

Summarize results.
"#;

const CHILD_TEMPLATE: &str = r#"---
name: removal-child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      marker:
        type: string
        required: true
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do the work.

## done

Done.
"#;

/// A retention short enough that a session finished a second ago is due.
const SHORT_RETENTION: [(&str, &str); 3] = [
    ("KOTO_RETENTION_KEEP", "1s"),
    ("KOTO_RETENTION_IDLE_PERIOD", "1h"),
    ("KOTO_RETENTION_STALE_AFTER", "2h"),
];

const GO: &str = r#"{"choice":"go"}"#;
const STAY: &str = r#"{"choice":"stay"}"#;

/// One `HOME`, its template cache and a workspace.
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

fn make(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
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

    /// A host named `name` working in `root/<ws>`; hosts sharing `ws` share
    /// the session's bucket prefix.
    fn host_at(root: &Path, name: &str, ws: &str) -> Host {
        let host = Host {
            home: make(root.join(format!("home-{name}"))),
            cache: make(root.join(format!("cache-{name}"))),
            ws: make(root.join(ws)),
        };
        std::fs::write(host.ws.join("demo.md"), TEMPLATE).unwrap();
        std::fs::write(host.ws.join("parent.md"), PARENT_TEMPLATE).unwrap();
        std::fs::write(host.ws.join("child.md"), CHILD_TEMPLATE).unwrap();
        std::fs::write(
            host.ws.join(migration_carrier::TEMPLATE_FILE),
            migration_carrier::TEMPLATE,
        )
        .unwrap();
        host
    }

    fn other_host(&self, name: &str) -> Host {
        Self::host_at(&self.root, name, "ws")
    }

    fn cmd_on(&self, host: &Host, dir: &Path, args: &[&str]) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for k in CLEARED {
            cmd.env_remove(k);
        }
        cmd.current_dir(dir)
            .env("HOME", &host.home)
            .env("XDG_CACHE_HOME", &host.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "cloud-removal-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "cloud-removal-secret-key")
            .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0");
        cmd.args(args);
        cmd
    }

    fn koto_on(&self, host: &Host, args: &[&str]) -> Output {
        self.cmd_on(host, &host.ws, args).output().unwrap()
    }

    fn koto_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd_on(&self.host, dir, args).output().unwrap()
    }

    fn koto(&self, args: &[&str]) -> Output {
        self.koto_on(&self.host, args)
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.koto(args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", "demo.md"]);
    }

    fn next(&self, name: &str, data: &str) -> Output {
        self.koto(&["next", name, "--with-data", data])
    }

    /// `koto context add <name> <key> --from-file` with `content`.
    fn add_on(&self, host: &Host, name: &str, key: &str, content: &str) {
        let file = self
            .root
            .join(format!("value-{}.txt", key.replace('/', "_")));
        std::fs::write(&file, content).unwrap();
        let out = self.koto_on(
            host,
            &[
                "context",
                "add",
                name,
                key,
                "--from-file",
                file.to_str().unwrap(),
            ],
        );
        assert!(
            out.status.success(),
            "context add {key}: {}",
            describe(&out)
        );
    }

    fn session_dir_on(host: &Host, name: &str) -> PathBuf {
        host.home.join(".koto").join("sessions").join(name)
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        Self::session_dir_on(&self.host, name)
    }

    /// This workspace's prefix in the bucket.
    fn prefix(&self) -> String {
        prefix_of(&self.host.ws)
    }

    /// The bucket prefix every object of `name` is under.
    fn session_prefix(&self, name: &str) -> String {
        format!("{}/{name}/", self.prefix())
    }

    fn key(&self, name: &str, rest: &str) -> String {
        format!("{}{rest}", self.session_prefix(name))
    }

    fn log_key(&self, name: &str) -> String {
        self.key(name, &format!("koto-{name}.state.jsonl"))
    }

    /// The keys and bytes under `prefix`.
    fn bucket_under(&self, prefix: &str) -> BTreeMap<String, Vec<u8>> {
        self.s3
            .keys_under(prefix)
            .into_iter()
            .filter_map(|k| self.s3.object(&k).map(|v| (k, v)))
            .collect()
    }

    /// The keys of the DELETE requests since the last clear.
    fn deletes(&self) -> Vec<String> {
        self.s3
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .map(|r| r.key.clone())
            .collect()
    }

    /// A session left finished in `done` with its local copy kept.
    fn finished_and_kept(&self, name: &str) {
        self.init(name);
        self.ok(&["next", name, "--with-data", GO]);
        self.ok(&["next", name, "--with-data", GO, "--no-cleanup"]);
        assert!(self.session_dir(name).is_dir());
    }

    fn prune_apply(&self) -> Output {
        self.prune_apply_in(&self.host.ws)
    }

    /// `koto session prune --apply --all` from `dir`, with a one-second
    /// retention so a session finished a moment ago is due.
    fn prune_apply_in(&self, dir: &Path) -> Output {
        std::thread::sleep(Duration::from_millis(1100));
        let mut cmd = self.cmd_on(
            &self.host,
            dir,
            &[
                "session",
                "prune",
                "--apply",
                "--all",
                "--confirm-short-retention",
            ],
        );
        for (k, v) in SHORT_RETENTION {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }
}

fn describe(o: &Output) -> String {
    format!(
        "exit {:?}; stdout: {}; stderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim(),
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

/// stdout as JSON: the whole of it, else its last non-empty line, else
/// `Null`. Lenient so a refusal assertion always gets to name its code.
fn json_of(o: &Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    if let Ok(v) = serde_json::from_str(text.trim()) {
        return v;
    }
    let last = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
    serde_json::from_str(last).unwrap_or(Value::Null)
}

/// `out` exited 3 with one JSON object whose `code` is `code` and whose
/// `applied` is false. The panic text always names `code`, so a failing
/// run says which refusal it expected even when stdout isn't JSON.
fn assert_refused(out: &Output, code: &str) -> Value {
    let v = json_of(out);
    assert!(
        out.status.code() == Some(3) && v["code"] == code && v["applied"] == false,
        "expected exit 3 with one JSON object whose code is {code} and applied false; got {}",
        describe(out)
    );
    v
}

/// `out` exited 3 with a `push_owed` object whose `owed` names the
/// context key `key`.
fn assert_push_owed_naming(out: &Output, key: &str) -> Value {
    let v = json_of(out);
    let names = v["owed"]
        .as_array()
        .is_some_and(|owed| owed.iter().any(|o| o["key"] == key));
    assert!(
        out.status.code() == Some(3) && v["code"] == "push_owed" && names,
        "expected exit 3 with one JSON object whose code is push_owed and whose owed names \
         {key}; got {}",
        describe(out)
    );
    v
}

// ---------------------------------------------------------------------------
// The existence check before creating a session
// ---------------------------------------------------------------------------

/// Make both requests the existence check of `name` can send fail.
fn fail_lookup(f: &Fixture, name: &str) {
    f.s3.fail("HEAD", &f.log_key(name), 503);
    f.s3.fail("LIST", &f.session_prefix(name), 503);
}

#[test]
fn init_refuses_when_the_existence_check_cant_finish() {
    let f = Fixture::new();
    let before = f.bucket_under(&f.session_prefix("s"));
    fail_lookup(&f, "s");
    let out = f.koto(&["init", "s", "--template", "demo.md"]);
    let object = assert_refused(&out, "session_lookup_failed");
    assert!(object["reason"].is_string(), "{object}");
    assert!(
        !f.session_dir("s").exists(),
        "a refused init left a session directory: {}",
        describe(&out)
    );
    f.s3.clear_faults();
    assert_eq!(f.bucket_under(&f.session_prefix("s")), before);
}

#[test]
fn session_start_refuses_when_the_existence_check_cant_finish() {
    let f = Fixture::new();
    f.init("parent");
    let before = f.bucket_under(&f.session_prefix("kid"));
    fail_lookup(&f, "kid");
    let out = f.koto(&[
        "session",
        "start",
        "kid",
        "--parent",
        "parent",
        "--needs-agent",
        "--role",
        "worker",
        "--template",
        "work-on",
        "--inputs",
        "{}",
    ]);
    let object = assert_refused(&out, "session_lookup_failed");
    assert!(object["reason"].is_string(), "{object}");
    assert!(
        !f.session_dir("kid").exists(),
        "a refused session start left a session directory: {}",
        describe(&out)
    );
    f.s3.clear_faults();
    assert_eq!(f.bucket_under(&f.session_prefix("kid")), before);
}

/// passes: a name the reachable bucket holds is refused as on v0.50.0.
#[test]
fn init_with_the_name_in_a_reachable_bucket_refuses_as_before() {
    let f = Fixture::new();
    f.init("s");
    let other = f.other_host("b");
    let out = f.koto_on(&other, &["init", "s", "--template", "demo.md"]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    let object = json_of(&out);
    assert_eq!(object["command"], "init", "{}", describe(&out));
    assert!(
        object["error"]
            .as_str()
            .is_some_and(|e| e.contains("'s' already exists")),
        "{}",
        describe(&out)
    );
}

/// passes: `koto --offline init` asks the bucket nothing.
#[test]
fn offline_init_sends_no_request_and_succeeds() {
    let f = Fixture::new();
    f.s3.fail_all(503);
    f.s3.clear_requests();
    let out = f.koto(&["--offline", "init", "s", "--template", "demo.md"]);
    assert!(out.status.success(), "{}", describe(&out));
    assert!(f.s3.requests().is_empty(), "{:#?}", f.s3.requests());
}

// ---------------------------------------------------------------------------
// The last tick
// ---------------------------------------------------------------------------

#[test]
fn a_last_tick_deletes_from_the_bucket_before_removing_the_local_copy() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["next", "s", "--with-data", GO]);
    let log_key = f.log_key("s");
    f.s3.hold("DELETE", &log_key, Duration::from_secs(2));
    f.s3.clear_requests();
    let mut child = f
        .cmd_on(&f.host, &f.host.ws, &["next", "s", "--with-data", GO])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = false;
    while Instant::now() < deadline {
        if f.s3
            .requests()
            .iter()
            .any(|r| r.method == "DELETE" && r.key == log_key)
        {
            seen = true;
            break;
        }
        if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let dir_present_at_delete = f.session_dir("s").is_dir();
    let out = child.wait_with_output().unwrap();
    assert!(
        seen,
        "the last tick never deleted {log_key}: {}",
        describe(&out)
    );
    assert!(
        dir_present_at_delete,
        "the local copy was removed before the bucket's delete was sent: {}",
        describe(&out)
    );
    assert!(out.status.success(), "{}", describe(&out));
    assert!(!f.session_dir("s").exists(), "{}", describe(&out));
}

#[test]
fn a_last_tick_whose_delete_fails_keeps_the_session_and_says_so() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["next", "s", "--with-data", GO]);
    f.s3.fail("DELETE", &f.log_key("s"), 500);
    let out = f.next("s", GO);
    assert!(out.status.success(), "{}", describe(&out));
    let v = json_of(&out);
    assert!(
        v["retention"]["retained"] == true && v["retention"]["reason"] == "removal_unconfirmed",
        "expected retention retained true with reason removal_unconfirmed; got {}",
        describe(&out)
    );
    assert!(
        f.session_dir("s").is_dir(),
        "the local copy is gone: {}",
        describe(&out)
    );
}

// ---------------------------------------------------------------------------
// koto session cleanup
// ---------------------------------------------------------------------------

/// passes: a confirmed delete removes both copies.
#[test]
fn cleanup_with_the_delete_succeeding_removes_both_copies() {
    let f = Fixture::new();
    f.init("s");
    let out = f.koto(&["session", "cleanup", "s"]);
    assert!(out.status.success(), "{}", describe(&out));
    assert!(!f.session_dir("s").exists(), "{}", describe(&out));
    let left: Vec<String> =
        f.s3.keys_under(&f.session_prefix("s"))
            .into_iter()
            .filter(|k| !k.ends_with("migrated.json") && !k.contains("/continues/"))
            .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn cleanup_whose_delete_fails_refuses_with_removal_unconfirmed() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("DELETE", &f.log_key("s"), 500);
    let out = f.koto(&["session", "cleanup", "s"]);
    assert_refused(&out, "removal_unconfirmed");
    assert!(
        f.session_dir("s").is_dir(),
        "the local copy is gone: {}",
        describe(&out)
    );
}

#[test]
fn cleanup_with_a_required_class_owed_refuses_before_any_delete() {
    let f = Fixture::new();
    f.init("s");
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let owed = f.next("s", STAY);
    assert_eq!(owed.status.code(), Some(3), "{}", describe(&owed));
    f.s3.clear_requests();
    let out = f.koto(&["session", "cleanup", "s"]);
    let object = assert_refused(&out, "removal_unconfirmed");
    assert!(
        object["owed"].as_array().is_some_and(|o| !o.is_empty()),
        "{object}"
    );
    let deletes = f.deletes();
    assert!(deletes.is_empty(), "{deletes:?}");
    assert!(f.session_dir("s").is_dir(), "{}", describe(&out));
}

// ---------------------------------------------------------------------------
// koto session prune
// ---------------------------------------------------------------------------

/// passes: prune removes the copy and the bucket's objects.
#[test]
fn prune_with_the_delete_succeeding_removes_the_copy_and_its_objects() {
    let f = Fixture::new();
    f.finished_and_kept("s");
    let out = f.prune_apply();
    assert!(out.status.success(), "{}", describe(&out));
    let v = json_of(&out);
    assert!(
        v["removed"]
            .as_array()
            .is_some_and(|r| r.iter().any(|e| e == "s" || e["name"] == "s")),
        "{}",
        describe(&out)
    );
    assert!(!f.session_dir("s").exists(), "{}", describe(&out));
    let left: Vec<String> =
        f.s3.keys_under(&f.session_prefix("s"))
            .into_iter()
            .filter(|k| !k.ends_with("migrated.json") && !k.contains("/continues/"))
            .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn prune_whose_delete_fails_refuses_with_removal_unconfirmed() {
    let f = Fixture::new();
    f.finished_and_kept("s");
    f.s3.fail("DELETE", &f.log_key("s"), 500);
    let out = f.prune_apply();
    assert_refused(&out, "removal_unconfirmed");
    assert!(f.session_dir("s").is_dir(), "{}", describe(&out));
}

#[test]
fn prune_with_a_required_class_owed_refuses_before_any_delete() {
    let f = Fixture::new();
    f.init("s");
    f.ok(&["next", "s", "--with-data", GO]);
    f.s3.fail("PUT", &f.log_key("s"), 500);
    let owed = f.koto(&["next", "s", "--with-data", GO, "--no-cleanup"]);
    assert_eq!(owed.status.code(), Some(3), "{}", describe(&owed));
    f.s3.clear_requests();
    let out = f.prune_apply();
    let object = assert_refused(&out, "removal_unconfirmed");
    let deletes: Vec<String> = f
        .deletes()
        .into_iter()
        .filter(|k| k.starts_with(&f.session_prefix("s")))
        .collect();
    assert!(deletes.is_empty(), "{deletes:?}; {object}");
    assert!(f.session_dir("s").is_dir(), "{}", describe(&out));
}

/// Every file under `dir` and its bytes, leaving out lock files.
fn local_files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if !p.to_string_lossy().ends_with(".lock") {
                out.insert(p.clone(), std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    out
}

#[test]
fn prune_in_the_first_workspace_leaves_a_same_host_import_alone() {
    const NAME: &str = "coord";
    let f = Fixture::new();
    let a = f.host.ws.clone();
    let b = Fixture::host_at(&f.root, "a", "ws-b").ws;
    let run = |dir: &Path, args: &[&str]| {
        let out = f.koto_in(dir, args);
        assert!(out.status.success(), "koto {args:?}: {}", describe(&out));
        out
    };
    run(
        &a,
        &["init", NAME, "--template", migration_carrier::TEMPLATE_FILE],
    );
    f.add_on(&f.host, NAME, "notes.md", "the notes\n");
    run(&a, &["next", NAME]);
    run(
        &b,
        &["session", "import", NAME, "--from", a.to_str().unwrap()],
    );
    for data in [r#"{"choice":"go"}"#, r#"{"verdict":"approve"}"#] {
        run(&b, &["next", NAME, "--with-data", data, "--no-cleanup"]);
    }

    let b_prefix = format!("{}/{NAME}/", prefix_of(&b));
    let a_prefix = format!("{}/{NAME}/", prefix_of(&a));
    let dir = f.session_dir(NAME);
    let local_before = local_files(&dir);
    let bucket_before = f.bucket_under(&b_prefix);
    assert!(!local_before.is_empty());
    assert!(!bucket_before.is_empty());

    f.s3.clear_requests();
    let out = f.prune_apply_in(&a);
    assert_eq!(
        local_files(&dir),
        local_before,
        "a prune from A changed the imported session's directory: {}",
        describe(&out)
    );
    assert_eq!(
        f.bucket_under(&b_prefix),
        bucket_before,
        "a prune from A changed the imported session's objects: {}",
        describe(&out)
    );
    let stray: Vec<String> = f
        .deletes()
        .into_iter()
        .filter(|k| k.contains(&format!("/{NAME}/")) && !k.starts_with(&a_prefix))
        .collect();
    assert!(
        stray.is_empty(),
        "a prune from A deleted outside A's own prefix {a_prefix}: {stray:?}"
    );
}

// ---------------------------------------------------------------------------
// resolve, a directory change and the rename a rewind makes
// ---------------------------------------------------------------------------

#[test]
fn resolve_keep_remote_with_one_fetch_failing_names_it() {
    let f = Fixture::new();
    f.init("s");
    f.add_on(&f.host, "s", "notes.md", "the notes");
    f.ok(&["next", "s", "--with-data", STAY]);
    // Another host on the same workspace path takes the bucket's copy,
    // and one object's fetch fails.
    let other = f.other_host("b");
    let version = Fixture::session_dir_on(&other, "s").join("version.json");
    let version_before = std::fs::read(&version).ok();
    f.s3.fail("GET", &f.key("s", "ctx/notes.md"), 500);

    let out = f.koto_on(&other, &["session", "resolve", "s", "--keep", "remote"]);
    assert!(
        out.status.code() == Some(3) && String::from_utf8_lossy(&out.stdout).contains("notes.md"),
        "expected exit 3 with stdout naming notes.md, the object whose fetch failed; got {}",
        describe(&out)
    );
    assert_eq!(
        std::fs::read(&version).ok(),
        version_before,
        "a resolve that couldn't fetch every object changed version.json: {}",
        describe(&out)
    );
}

/// Writes `marker.txt` where the tick runs; used for a session whose
/// directory changes.
const MARKER_TEMPLATE: &str = r#"---
name: marker
version: "1.0"
initial_state: mark
states:
  mark:
    default_action:
      command: "printf ok > marker.txt"
      requires_confirmation: true
    transitions:
      - target: done
  done:
    terminal: true
---

## mark

Write the marker.

## done

Done.
"#;

#[test]
fn a_directory_change_whose_push_fails_is_owed_to_the_session_s_own_copy() {
    use migration_carrier::{Cloud, Host as CarrierHost, Run};

    fn koto_in(host: &CarrierHost, dir: &Path, args: &[&str]) -> Run {
        let output = host.cmd().current_dir(dir).args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let json = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
            let last = stdout.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
            serde_json::from_str(last).unwrap_or(Value::Null)
        });
        Run {
            code: output.status.code(),
            stdout,
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            json,
        }
    }

    fn add_in(host: &CarrierHost, dir: &Path, name: &str, key: &str, content: &str) {
        let file = dir.join("value.txt");
        std::fs::write(&file, content).unwrap();
        let run = koto_in(
            host,
            dir,
            &[
                "context",
                "add",
                name,
                key,
                "--from-file",
                file.to_str().unwrap(),
            ],
        );
        assert!(run.ok(), "add {key}: {}", run.describe());
    }

    let s3 = FakeS3::start(BUCKET);
    let root = tempfile::TempDir::new().unwrap();
    let host = CarrierHost::new(
        root.path(),
        "host",
        &Cloud {
            endpoint: s3.endpoint(),
            bucket: s3.bucket().to_string(),
            region: "us-east-1".to_string(),
            path_style: true,
            credentials: Some(("test-access-key".to_string(), "test-secret-key".to_string())),
        },
    );
    let moved = root.path().join("host").join("moved");
    std::fs::create_dir_all(moved.join(".koto")).unwrap();
    std::fs::copy(
        host.ws.join(".koto").join("config.toml"),
        moved.join(".koto").join("config.toml"),
    )
    .unwrap();
    let moved = std::fs::canonicalize(&moved).unwrap();
    migration_carrier::project_trust::trust(&host.home.join(".koto"), &moved);

    // A session from before koto recorded its prefix.
    let name = "wf";
    let template = root.path().join("marker.md");
    std::fs::write(&template, MARKER_TEMPLATE).unwrap();
    let run = koto_in(
        &host,
        &host.ws,
        &["init", name, "--template", template.to_str().unwrap()],
    );
    assert!(run.ok(), "init: {}", run.describe());
    let state_key = format!("{}/{name}/koto-{name}.state.jsonl", prefix_of(&host.ws));
    let path = host.state_path(name);
    let text = std::fs::read_to_string(&path).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(first).unwrap();
    assert!(
        header["origin"]["store"]
            .as_object_mut()
            .unwrap()
            .remove("prefix")
            .is_some(),
        "a new session records its prefix"
    );
    let text = format!("{}\n{}", serde_json::to_string(&header).unwrap(), rest);
    std::fs::write(&path, &text).unwrap();
    s3.put(&state_key, text.as_bytes());

    let old = host.ws.clone();
    add_in(&host, &old, name, "record/run", "current");
    add_in(&host, &old, name, "record/plan", "plan");

    // The push of the session's own log fails. The change has finished on
    // this host and the log is owed to the session's own copy; nothing goes
    // under the new directory's prefix.
    s3.fail("PUT", &state_key, 500);
    let run = koto_in(
        &host,
        &moved,
        &[
            "session",
            "update",
            name,
            "--execution-dir",
            moved.to_str().unwrap(),
        ],
    );
    assert!(
        run.code == Some(3) && run.json["code"] == "push_owed",
        "expected exit 3 with one JSON object whose code is push_owed; got {}",
        run.describe()
    );
    let header: Value = serde_json::from_str(
        std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(header["execution_dir"], moved.to_str().unwrap());
    assert_eq!(
        header["origin"]["store"]["prefix"],
        prefix_of(&old),
        "the change records the prefix the session lives under"
    );
    let under_moved = format!("{}/{name}/", prefix_of(&moved));
    let pointer = format!("{under_moved}koto/home");
    assert!(
        s3.keys()
            .iter()
            .all(|k| !k.starts_with(&under_moved) || *k == pointer),
        "nothing but the home pointer goes under the new directory's prefix"
    );
}

#[test]
fn rewind_with_one_move_failing_reports_push_owed_naming_it() {
    let f = Fixture::new();
    f.ok(&["init", "orch", "--template", "parent.md"]);
    f.ok(&["next", "orch"]);
    let tasks = serde_json::json!({
        "tasks": [{"name": "task-a", "waits_on": [], "vars": {}}]
    })
    .to_string();
    f.ok(&["next", "orch", "--with-data", &tasks]);
    assert!(
        f.session_dir("orch.task-a").is_dir(),
        "the child wasn't materialized"
    );
    f.add_on(&f.host, "orch.task-a", "notes.md", "child notes");
    assert!(
        f.s3.object(&f.key("orch.task-a", "ctx/notes.md")).is_some(),
        "the child's key isn't in the bucket: {:?}",
        f.s3.keys()
    );

    f.s3.fail("PUT", &f.key("orch~1.task-a", "ctx/notes.md"), 500);
    let out = f.koto(&["rewind", "orch"]);
    assert_push_owed_naming(&out, "notes.md");
}

// ---------------------------------------------------------------------------
// The callers that once discarded a cleanup error
// ---------------------------------------------------------------------------

/// A batch child the scheduler finds half-initialised (its log holds a
/// header and no event) is removed so it can be spawned again. With the
/// bucket's delete failing, the tick reports the child kept, among its
/// errored tasks, and both copies stay: neither the answer nor the store
/// reads it as removed.
#[test]
fn a_half_initialised_batch_child_whose_delete_fails_is_reported_kept() {
    let f = Fixture::new();
    f.ok(&["init", "orch", "--template", "parent.md"]);
    f.ok(&["next", "orch"]);
    let tasks = serde_json::json!({
        "tasks": [{"name": "task-a", "waits_on": [], "vars": {}}]
    })
    .to_string();
    f.ok(&["next", "orch", "--with-data", &tasks]);
    let child = "orch.task-a";
    let log = f
        .session_dir(child)
        .join(format!("koto-{child}.state.jsonl"));
    assert!(log.is_file(), "the child wasn't materialized");

    // Both copies of the child's log cut back to the header: the position
    // a spawn that crashed after writing it leaves.
    let text = std::fs::read_to_string(&log).unwrap();
    let header = format!("{}\n", text.lines().next().unwrap());
    std::fs::write(&log, &header).unwrap();
    f.s3.put(&f.log_key(child), header.as_bytes());

    f.s3.fail("DELETE", &f.log_key(child), 500);
    let out = f.koto(&["next", "orch"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        text.contains(child) && text.contains("was kept"),
        "the tick must name the child it kept: {}",
        describe(&out)
    );
    assert!(
        !text.contains("removed"),
        "the tick must not report the child removed: {}",
        describe(&out)
    );
    assert!(
        f.deletes().contains(&f.log_key(child)),
        "the bucket's delete was never asked: {}",
        describe(&out)
    );
    assert!(
        log.is_file(),
        "the local copy was removed: {}",
        describe(&out)
    );
    assert!(
        f.s3.object(&f.log_key(child)).is_some(),
        "the bucket's copy was removed: {}",
        describe(&out)
    );
}

const SCOPE_TEMPLATE: &str = r#"---
name: scope
version: "1.0"
initial_state: work
variables:
  TOPIC:
    required: true
states:
  work:
    accepts:
      status:
        type: string
        required: true
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Scope {{TOPIC}}.

## done

Done.
"#;

/// `koto init --koto-leg` creates a session for the leg, then binds it; a
/// bind that loses the race removes the session it made. With the bucket's
/// delete failing, the refusal says the session was kept (`kept: true`)
/// and the session stays on this host and in the bucket.
#[test]
fn a_leg_init_whose_bind_and_removal_fail_reports_the_session_kept() {
    use std::os::unix::io::AsRawFd;

    let f = Fixture::new();
    std::fs::write(f.host.ws.join("scope.md"), SCOPE_TEMPLATE).unwrap();
    let legs = r#"[{"name":"scope","role":"scope","template":"scope.md","inputs":{"TOPIC":"t1"}}]"#;
    let envelope = json_of(&f.ok(&[
        "request",
        "create",
        "--with-data",
        &format!(r#"{{"legs":{legs}}}"#),
        "--requested-by",
        "deliver-a",
        "--coordinator-of-record",
        "deliver-a",
    ]));
    let id = envelope["request_id"].as_str().unwrap().to_string();
    let vars = f.host.ws.join("v.json");
    std::fs::write(&vars, r#"[["TOPIC","t1"]]"#).unwrap();

    // Holding the request's write lock puts the bind where losing a race
    // to a concurrent writer does.
    let lock_path = find_dir(&f.root, &id)
        .unwrap_or_else(|| panic!("no request directory for {id} under {:?}", f.root))
        .join("request.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let held = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(held, 0, "the test should hold the request lock");

    let name = "scope-t1";
    f.s3.fail("DELETE", &f.log_key(name), 500);
    let out = f.koto(&[
        "init",
        name,
        "--template",
        "scope.md",
        "--vars-file",
        vars.to_str().unwrap(),
        "--koto-leg",
        &format!("{id}:scope"),
    ]);
    drop(lock);

    let v = json_of(&out);
    assert_ne!(out.status.code(), Some(0), "{}", describe(&out));
    assert!(
        f.deletes().contains(&f.log_key(name)),
        "the bucket's delete was never asked: {}",
        describe(&out)
    );
    assert_eq!(v["kept"], true, "{}", describe(&out));
    assert!(
        v["error"].as_str().unwrap_or_default().contains("was kept"),
        "{}",
        describe(&out)
    );
    assert!(
        f.session_dir(name).is_dir(),
        "the local copy was removed: {}",
        describe(&out)
    );
    assert!(
        f.s3.object(&f.log_key(name)).is_some(),
        "the bucket's copy was removed: {}",
        describe(&out)
    );
}

/// The first directory named `name` under `root`, searched depth first.
fn find_dir(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if entry.file_name() == name {
            return Some(path);
        }
        if let Some(found) = find_dir(&path, name) {
            return Some(found);
        }
    }
    None
}

/// The existence check a create makes is one HEAD, no listing: a bucket
/// that answers it with an error is named as such (`check_failed`), not
/// as unreachable and not as a failed listing.
#[test]
fn init_names_a_check_the_bucket_answered_with_an_error() {
    let f = Fixture::new();
    for status in [503, 403] {
        f.s3.clear_faults();
        f.s3.fail("HEAD", &f.log_key("s"), status);
        let out = f.koto(&["init", "s", "--template", "demo.md"]);
        let object = assert_refused(&out, "session_lookup_failed");
        assert_eq!(object["reason"], "check_failed", "{status}: {object}");
        assert!(!f.session_dir("s").exists(), "{status}: {}", describe(&out));
    }
}
