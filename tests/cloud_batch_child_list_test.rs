//! A batch parent on the cloud backend reads a registered child that exists
//! only in the bucket (DESIGN-parent-child-list.md, Test Plan item 7).
//!
//! The parent reads each registered, uncollected child by name. On the
//! cloud backend a read of a session this host has no copy of pulls it from
//! the workspace's own prefix first, so a parent advanced on a host that
//! never ran the child still collects its result.
//!
//! Every test drives the koto binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`, with the backend chosen through
//! `KOTO_SESSION_*` variables alone. Each simulated host is its own `HOME`
//! and cache; the two hosts here share one workspace, so both derive the
//! same bucket prefix.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use assert_cmd::Command;
use fake_s3::FakeS3;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const BUCKET: &str = "koto-child-list";

/// A system `PATH` after the directory holding the koto under test.
const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// A parent that materializes children on `plan` and carries a
/// `children-complete` gate there. It leaves `plan` only on `finalize`.
const PARENT_TEMPLATE: &str = r#"---
name: batch-parent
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

## plan

Plan the batch.

## summarize

Summarize results.
"#;

/// A child with a success terminal.
const CHILD_TEMPLATE: &str = r#"---
name: batch-child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      marker:
        type: enum
        required: true
        values: [done]
    transitions:
      - target: done
        when:
          marker: done
  done:
    terminal: true
---

## work

Do the work.

## done

Done.
"#;

fn koto_dir() -> PathBuf {
    koto_command::koto_bin().parent().unwrap().to_path_buf()
}

/// The remote prefix koto derives for a workspace.
fn prefix_of(dir: &Path) -> String {
    let canonical = std::fs::canonicalize(dir).unwrap();
    hex::encode(Sha256::digest(canonical.to_string_lossy().as_bytes()))[..16].to_string()
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    fn json(&self) -> serde_json::Value {
        let line = self
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        serde_json::from_str(line).unwrap_or(serde_json::Value::Null)
    }

    fn describe(&self) -> String {
        format!(
            "exit {:?}; stdout: {}; stderr: {}",
            self.code,
            self.stdout.trim(),
            self.stderr.trim()
        )
    }
}

/// One simulated host: its own `HOME` and template cache, a workspace, and
/// the shared bucket.
struct Host {
    _root: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
    ws: PathBuf,
    endpoint: String,
}

impl Host {
    fn new(s3: &FakeS3) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let ws = root.path().join("ws");
        Self::with_workspace(s3, root, ws)
    }

    /// A host with its own `HOME` working in `ws`, which another host
    /// shares, so both derive the same bucket prefix.
    fn sharing(s3: &FakeS3, ws: &Path) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        Self::with_workspace(s3, root, ws.to_path_buf())
    }

    fn with_workspace(s3: &FakeS3, root: tempfile::TempDir, ws: PathBuf) -> Self {
        let mk = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        Host {
            home: mk(root.path().join("home")),
            cache: mk(root.path().join("cache")),
            ws: mk(ws),
            _root: root,
            endpoint: s3.endpoint(),
        }
    }

    /// A koto with nothing inherited from the test process.
    fn koto(&self, args: &[&str]) -> Out {
        let mut cmd = Command::from_std(koto_command::koto_std());
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{}", koto_dir().display(), SYSTEM_PATH))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        let o = cmd.output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn session_dir(&self, name: &str) -> PathBuf {
        self.home.join(".koto").join("sessions").join(name)
    }

    /// This host's local copy of `name`'s log, one JSON value a line.
    fn log(&self, name: &str) -> Vec<serde_json::Value> {
        let path = self
            .session_dir(name)
            .join(format!("koto-{}.state.jsonl", name));
        lines_of(&std::fs::read(path).unwrap())
    }
}

fn lines_of(bytes: &[u8]) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The `(task, session_id)` of each `child_completed` in `log`.
fn completions(log: &[serde_json::Value]) -> Vec<(String, Option<String>)> {
    log.iter()
        .filter(|l| l["type"] == "child_completed")
        .map(|l| {
            (
                l["payload"]["task_name"].as_str().unwrap().to_string(),
                l["payload"]["session_id"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// Host A spawns a three-child batch and finishes `alpha`. Host B, sharing
/// the workspace but holding no local copy of any session, advances the
/// parent: it reads `alpha` from the bucket by its registered name and
/// records its result with alpha's registered id, in its own copy and in
/// the bucket's. The other two children are read the same way, still
/// running, and none is reported unreadable.
#[test]
fn a_parent_on_a_host_without_the_child_reads_it_from_the_bucket() {
    let s3 = FakeS3::start(BUCKET);
    let a = Host::new(&s3);
    std::fs::write(a.ws.join("parent.md"), PARENT_TEMPLATE).unwrap();
    std::fs::write(a.ws.join("child.md"), CHILD_TEMPLATE).unwrap();

    let out = a.koto(&["init", "parent", "--template", "parent.md"]);
    assert!(out.ok(), "parent init: {}", out.describe());
    let entries: Vec<serde_json::Value> = ["alpha", "beta", "gamma"]
        .iter()
        .map(|t| serde_json::json!({"name": t, "waits_on": [], "vars": {}}))
        .collect();
    let tasks = serde_json::json!({ "tasks": entries });
    let out = a.koto(&["next", "parent", "--with-data", &tasks.to_string()]);
    assert!(out.ok(), "batch submission: {}", out.describe());
    let out = a.koto(&[
        "next",
        "parent.alpha",
        "--with-data",
        r#"{"marker":"done"}"#,
    ]);
    assert!(out.ok(), "alpha's finish: {}", out.describe());
    let alpha_id = a.log("parent.alpha")[0]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        completions(&a.log("parent")).is_empty(),
        "the child's tick writes nothing to the parent"
    );

    let b = Host::sharing(&s3, &a.ws);
    assert_eq!(prefix_of(&a.ws), prefix_of(&b.ws));
    for name in ["parent", "parent.alpha"] {
        assert!(!b.session_dir(name).exists(), "B has no copy of {}", name);
    }

    let out = b.koto(&["next", "parent"]);
    assert!(out.ok(), "B's advance of the parent: {}", out.describe());

    let expected = vec![("alpha".to_string(), Some(alpha_id))];
    assert_eq!(completions(&b.log("parent")), expected);
    let key = format!("{}/parent/koto-parent.state.jsonl", prefix_of(&b.ws));
    let remote = s3.object(&key).expect("the bucket holds the parent's log");
    assert_eq!(completions(&lines_of(&remote)), expected);

    let out = b.koto(&["next", "parent"]);
    assert!(out.ok(), "B's second advance: {}", out.describe());
    let json = out.json();
    let gate = json["blocking_conditions"]
        .as_array()
        .and_then(|c| c.iter().find(|g| g["type"] == "children-complete"))
        .map(|g| g["output"].clone())
        .unwrap_or_else(|| panic!("no children-complete gate: {}", json));
    let children = gate["children"].as_array().expect("gate children");
    let entry = |name: &str| {
        children
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("no entry for {}: {}", name, gate))
            .clone()
    };
    assert_eq!(entry("parent.alpha")["outcome"], "success", "{}", gate);
    for name in ["parent.beta", "parent.gamma"] {
        let e = entry(name);
        assert_eq!(e["state"], "work", "{}", e);
        assert!(e.get("unreadable").is_none(), "{}", e);
    }
    assert!(
        children.iter().all(|c| c.get("unreadable").is_none()),
        "{}",
        gate
    );
}
