//! `koto status` and the other commands that only read a session's template,
//! on a machine that didn't create the session (koto#1170).
//!
//! A log records its compiled template at a path in the creating machine's
//! koto home. Two homes on one machine hide what happens when that path is
//! missing, so these tests delete the creating machine's directory first.
#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use fake_s3::FakeS3;
use serde_json::Value;
use tempfile::TempDir;

const BUCKET: &str = "koto-second-machine";

const TEMPLATE: &str = r#"---
name: second-machine
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: middle
        when:
          go: "yes"
  middle:
    gates:
      ready:
        type: context-exists
        key: ready.md
        override_default: {exists: true, error: ""}
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
          gates.ready.exists: true
  done:
    terminal: true
---

## start

Start.

## middle

Middle of the work.

## done

Done.
"#;

/// Two machines, `a` and `b`, with a koto home each and one bucket. The
/// workspace directory is shared.
struct Machines {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    ws: PathBuf,
}

impl Machines {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("work.md"), TEMPLATE).unwrap();
        for m in ["a", "b"] {
            for d in ["home", "koto-home", "cache", "workflows"] {
                std::fs::create_dir_all(root.join(m).join(d)).unwrap();
            }
            std::fs::write(
                root.join(m).join("koto-home/config.toml"),
                format!("[session]\nbackend = \"cloud\"\n\n[machine]\nid = \"machine-{m}\"\n"),
            )
            .unwrap();
        }
        Machines {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            ws,
        }
    }

    fn cmd(&self, m: &str) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            let n = name.to_string_lossy();
            if n.starts_with("KOTO_") || n.starts_with("AWS_") {
                cmd.env_remove(&name);
            }
        }
        let own = self.root.join(m);
        cmd.current_dir(&self.ws)
            .env("HOME", own.join("home"))
            .env("KOTO_HOME", own.join("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", own.join("workflows"))
            .env("XDG_CACHE_HOME", own.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .timeout(Duration::from_secs(60));
        cmd
    }

    fn run(&self, m: &str, args: &[&str]) -> Output {
        self.cmd(m).args(args).output().unwrap()
    }

    /// Run `args` on `m`, which must succeed, and parse what it prints.
    fn ok(&self, m: &str, args: &[&str]) -> Value {
        let out = self.run(m, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn submit_go(&self, name: &str) {
        self.ok(
            "a",
            &[
                "next",
                name,
                "--no-cleanup",
                "--with-data",
                r#"{"go":"yes"}"#,
            ],
        );
    }

    /// Take `name` from `start` to `done` on machine a.
    fn finish(&self, name: &str) {
        self.submit_go(name);
        let out = self
            .cmd("a")
            .args(["context", "add", name, "ready.md"])
            .write_stdin("ready")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        self.submit_go(name);
    }

    /// Session `solo`, created on machine a and standing in `middle`.
    fn with_solo() -> Self {
        let m = Self::new();
        m.ok("a", &["init", "solo", "--template", "work.md"]);
        m.submit_go("solo");
        m
    }

    /// Machine a is another computer: none of its files are on this one.
    fn lose_a(&self) {
        std::fs::remove_dir_all(self.root.join("a")).unwrap();
    }

    /// The bucket key holding `name`'s template.
    fn template_key(&self, name: &str) -> String {
        let suffix = format!("/{name}/template.json");
        let keys = self.s3.keys();
        keys.iter()
            .find(|k| k.ends_with(&suffix))
            .unwrap_or_else(|| panic!("no template for {name} in {keys:?}"))
            .clone()
    }

    fn bucket(&self) -> BTreeMap<String, Vec<u8>> {
        let keys = self.s3.keys();
        keys.into_iter()
            .map(|k| (k.clone(), self.s3.object(&k).unwrap()))
            .collect()
    }

    /// Every file on machine b whose bytes are `bytes`.
    fn copies_on_b(&self, bytes: &[u8]) -> Vec<PathBuf> {
        fn walk(dir: &Path, bytes: &[u8], out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, bytes, out);
                } else if std::fs::read(&path).is_ok_and(|b| b == bytes) {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root.join("b"), bytes, &mut out);
        out
    }
}

fn text(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const PARENT: &str = r#"---
name: second-machine-parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks:
        type: tasks
        required: true
      finalize:
        type: enum
        required: false
        values: ["yes"]
    gates:
      done:
        type: children-complete
    materialize_children:
      from_field: tasks
      default_template: work.md
    transitions:
      - target: summarize
        when:
          finalize: "yes"
  summarize:
    terminal: true
---

## plan

Plan.

## summarize

Summarize.
"#;

#[test]
fn status_prints_the_state_where_the_recorded_template_is_missing() {
    let m = Machines::with_solo();
    let there = m.ok("a", &["status", "solo"]);
    m.lose_a();

    let here = m.ok("b", &["status", "solo"]);
    assert_eq!(here["current_state"], "middle");
    assert_eq!(here["is_terminal"], false);
    assert_eq!(here["directive"], "Middle of the work.");
    assert_eq!(here, there, "both machines report the same session");
}

#[test]
fn status_reports_a_finished_session_as_terminal_there_too() {
    let m = Machines::new();
    m.ok("a", &["init", "solo", "--template", "work.md"]);
    m.finish("solo");
    let there = m.ok("a", &["status", "solo"]);
    m.lose_a();

    let here = m.ok("b", &["status", "solo"]);
    assert_eq!(here["is_terminal"], true);
    assert_eq!(here, there);
}

/// The template holds the commands `koto next` runs, so a read that fetched
/// it must not leave it where `next` would load it.
#[test]
fn status_keeps_no_copy_and_next_still_refuses_the_buckets_template() {
    let m = Machines::with_solo();
    let template = m.s3.object(&m.template_key("solo")).unwrap();
    m.lose_a();
    let before = m.bucket();

    m.ok("b", &["status", "solo"]);
    assert_eq!(m.copies_on_b(&template), Vec::<PathBuf>::new());
    assert_eq!(m.bucket(), before, "status writes nothing to the bucket");

    let next = m.run("b", &["next", "solo", "--no-cleanup"]);
    assert_eq!(next.status.code(), Some(3), "{}", text(&next));
    let err: Value = serde_json::from_slice(&next.stdout).unwrap();
    assert_eq!(err["error"]["code"], "template_error");
}

#[test]
fn a_template_that_does_not_match_the_logs_hash_is_refused() {
    let m = Machines::with_solo();
    let key = m.template_key("solo");
    let altered = String::from_utf8(m.s3.object(&key).unwrap())
        .unwrap()
        .replace("Middle of the work.", "Something else.");
    m.s3.put(&key, altered.as_bytes());
    m.lose_a();

    for args in [
        &["status", "solo"][..],
        &["cancel", "solo"],
        &["decisions", "record", "solo", "--with-data", DECISION],
    ] {
        let out = m.run("b", args);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {}", text(&out));
        let shown = text(&out);
        assert!(shown.contains("failed to read template"), "{shown}");
        assert!(shown.contains("but the session records"), "{shown}");
        assert!(!shown.contains("Something else."), "{shown}");
    }
}

/// With nothing to fall back to, or a bucket that won't give it, the error
/// is still about the file the log names.
#[test]
fn status_still_fails_when_the_bucket_cannot_supply_the_template() {
    let m = Machines::with_solo();
    let key = m.template_key("solo");
    let template = m.s3.object(&key).unwrap();
    m.lose_a();

    m.s3.remove(&key);
    let absent = m.run("b", &["status", "solo"]);
    assert_eq!(absent.status.code(), Some(3), "{}", text(&absent));
    assert!(text(&absent).contains("No such file or directory"));
    assert!(text(&absent).contains(&format!("the bucket has no {key}")));

    m.s3.put(&key, &template);
    m.s3.fail("GET", &key, 403);
    let denied = m.run("b", &["status", "solo"]);
    assert_eq!(denied.status.code(), Some(3), "{}", text(&denied));
    assert!(text(&denied).contains("the session's copy in the bucket can't be used"));
}

/// The recorded path can be in a home this user can't enter, such as root's.
/// (Run as root, nothing is out of reach and the file is simply read.)
#[cfg(unix)]
#[test]
fn a_recorded_template_in_a_home_this_user_cannot_enter_is_read_from_the_bucket() {
    use std::os::unix::fs::PermissionsExt;
    let m = Machines::with_solo();
    let here = m.ok("a", &["status", "solo"])["current_state"].clone();
    let home = m.root.join("a");
    let mode = |mode| {
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(mode)).unwrap();
    };

    mode(0o000);
    let out = m.run("b", &["status", "solo"]);
    mode(0o700);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["current_state"], here);
}

/// The bucket stands in for a missing file, not for one that is broken: a
/// file that is there and can't be read is reported.
#[test]
fn a_recorded_template_that_is_there_but_unreadable_is_reported() {
    let m = Machines::with_solo();
    let recorded = m.ok("a", &["status", "solo"])["template_path"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::remove_file(&recorded).unwrap();
    std::fs::create_dir(&recorded).unwrap();

    let out = m.run("a", &["status", "solo"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(text(&out).contains("failed to read template: Is a directory"));
}

#[test]
fn an_unreachable_bucket_prints_no_endpoint_credentials() {
    let m = Machines::with_solo();
    m.lose_a();
    // Machine b holds the log; only the template is still to be fetched.
    m.ok("b", &["status", "solo"]);

    let out = m
        .cmd("b")
        .env(
            "KOTO_SESSION_CLOUD_ENDPOINT",
            "http://reader:hunter2-secret@127.0.0.1:1",
        )
        .args(["status", "solo"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(
        shown.contains("the session's copy in the bucket can't be used"),
        "{shown}"
    );
    assert!(!shown.contains("hunter2-secret"), "{shown}");
}

const DECISION: &str = r#"{"choice":"keep it","rationale":"it works"}"#;

#[test]
fn decisions_record_and_cancel_work_where_the_recorded_template_is_missing() {
    let m = Machines::with_solo();
    m.lose_a();

    let recorded = m.ok(
        "b",
        &["decisions", "record", "solo", "--with-data", DECISION],
    );
    assert_eq!(recorded["decisions_recorded"], 1);
    let cancelled = m.ok("b", &["cancel", "solo"]);
    assert_eq!(cancelled["cancelled"], true);
}

/// The terminal check `cancel` reads the template for still holds there.
#[test]
fn cancel_refuses_a_finished_session_where_the_recorded_template_is_missing() {
    let m = Machines::new();
    m.ok("a", &["init", "solo", "--template", "work.md"]);
    m.finish("solo");
    m.lose_a();

    let out = m.run("b", &["cancel", "solo"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("already in terminal state 'done'"));
}

/// A parent's view reads each child's template too. Without it a finished
/// child would be reported as pending, with exit 0.
#[test]
fn a_parents_batch_reads_the_same_where_the_childrens_templates_are_missing() {
    let m = Machines::new();
    std::fs::write(m.ws.join("parent.md"), PARENT).unwrap();
    m.ok("a", &["init", "par", "--template", "parent.md"]);
    let tasks = r#"{"tasks":[{"name":"a"},{"name":"b"}]}"#;
    m.ok("a", &["next", "par", "--no-cleanup", "--with-data", tasks]);
    m.finish("par.a");
    let status = m.ok("a", &["status", "par"]);
    let children = m.ok("a", &["workflows", "--children", "par"]);
    assert_eq!(status["batch"]["summary"]["success"], 1);
    assert_eq!(status["batch"]["ready"], serde_json::json!(["b"]));
    m.lose_a();

    assert_eq!(m.ok("b", &["status", "par"])["batch"], status["batch"]);
    assert_eq!(m.ok("b", &["workflows", "--children", "par"]), children);
}

/// A child whose template can't be used reads as pending, as it always has,
/// but not silently.
#[test]
fn a_child_whose_template_cannot_be_used_is_named_on_stderr() {
    let m = Machines::new();
    std::fs::write(m.ws.join("parent.md"), PARENT).unwrap();
    m.ok("a", &["init", "par", "--template", "parent.md"]);
    let tasks = r#"{"tasks":[{"name":"a"}]}"#;
    m.ok("a", &["next", "par", "--no-cleanup", "--with-data", tasks]);
    m.finish("par.a");
    m.lose_a();
    let key = m.template_key("par.a");
    let unusable = || {
        let out = m.run("b", &["status", "par"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let status: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(status["batch"]["tasks"][0]["outcome"], "pending");
        assert!(text(&out).contains("can't tell whether par.a has finished"));
    };

    m.s3.put(&key, b"{}");
    unusable();
    m.s3.remove(&key);
    unusable();
}

/// The local backend has no other copy, so nothing changes there.
#[test]
fn the_local_backend_still_fails_on_a_missing_template() {
    let m = Machines::new();
    let local = |args: &[&str]| {
        m.cmd("a")
            .env("KOTO_SESSION_BACKEND", "local")
            .args(args)
            .output()
            .unwrap()
    };
    std::fs::write(
        m.root.join("a/koto-home/config.toml"),
        "[session]\nbackend = \"local\"\n",
    )
    .unwrap();
    let init = local(&["init", "solo", "--template", "work.md"]);
    assert!(init.status.success(), "{}", text(&init));
    let status = local(&["status", "solo"]);
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    std::fs::remove_file(status["template_path"].as_str().unwrap()).unwrap();

    let out = local(&["status", "solo"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let err: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        err["error"],
        "failed to read template: No such file or directory (os error 2)"
    );
    assert_eq!(m.s3.keys(), Vec::<String>::new());
}
