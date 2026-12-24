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
//! `KOTO_SESSION_*` variables alone. Each simulated host is its own `HOME`;
//! the two hosts here share one workspace, so both derive the same bucket
//! prefix, and one template cache, as machines with the same home path
//! have it at the same place.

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

/// One simulated host: its own `HOME`, a workspace with the template cache
/// beside it, and the shared bucket.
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
    /// shares, so both derive the same bucket prefix and use one cache.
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
            cache: mk(ws.parent().unwrap().join("cache")),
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

// ---- a batch an older koto started, converted on a host with no copies ----

/// [`PARENT_TEMPLATE`] behind an `intake` state, so a rewind out of `plan`
/// has somewhere to go.
fn parent_with_intake() -> String {
    PARENT_TEMPLATE
        .replace("initial_state: plan", "initial_state: intake")
        .replace(
            "states:\n  plan:",
            "states:\n  intake:\n    accepts:\n      go:\n        type: enum\n        \
             required: true\n        values: [yes]\n    transitions:\n      - target: plan\n        \
             when:\n          go: yes\n  plan:",
        )
        .replace("## plan\n", "## intake\n\nStart.\n\n## plan\n")
}

/// The bucket key of `name`'s state log.
fn log_key(ws: &Path, name: &str) -> String {
    format!("{}/{}/koto-{}.state.jsonl", prefix_of(ws), name, name)
}

/// The bucket's copy of `name`'s log, one JSON value a line.
fn remote_log(s3: &FakeS3, ws: &Path, name: &str) -> Vec<serde_json::Value> {
    let key = log_key(ws, name);
    lines_of(
        &s3.object(&key)
            .unwrap_or_else(|| panic!("the bucket holds no {}", key)),
    )
}

/// Take the child list out of the bucket's copy of the parent's log, as a
/// koto from before the list would have written it.
fn strip_remote_child_list(s3: &FakeS3, ws: &Path) {
    let mut out = String::new();
    for (seq, mut line) in remote_log(s3, ws, "parent")
        .into_iter()
        .filter(|l| l["type"] != "child_registered" && l["type"] != "child_list_begun")
        .enumerate()
    {
        if seq > 0 {
            line["seq"] = serde_json::json!(seq);
        }
        out.push_str(&format!("{}\n", line));
    }
    s3.put(&log_key(ws, "parent"), out.as_bytes());
}

/// `(name, task, session id, epoch)` of each registration in `log`, sorted.
fn registrations(log: &[serde_json::Value]) -> Vec<(String, String, String, u64)> {
    let mut found: Vec<_> = log
        .iter()
        .filter(|l| l["type"] == "child_registered")
        .map(|l| {
            let p = &l["payload"];
            let text = |k: &str| p[k].as_str().unwrap().to_string();
            (
                text("name"),
                text("task_name"),
                text("session_id"),
                p["epoch"].as_u64().unwrap(),
            )
        })
        .collect();
    found.sort();
    found
}

fn count(log: &[serde_json::Value], kind: &str) -> usize {
    log.iter().filter(|l| l["type"] == kind).count()
}

/// The bucket's sessions named `parent.*`.
fn remote_children(s3: &FakeS3, ws: &Path) -> Vec<String> {
    let mut names: Vec<String> = s3
        .keys_under(&format!("{}/parent.", prefix_of(ws)))
        .iter()
        .filter_map(|k| k.split('/').nth(1).map(str::to_string))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// A batch of `alpha` (finished) and `beta` (running) host A ran under a
/// koto with no child list, and host B, which holds a copy of none of it.
struct OlderBatch {
    s3: FakeS3,
    a: Host,
    b: Host,
    /// The registrations a conversion owes, from the children's own headers.
    owed: Vec<(String, String, String, u64)>,
}

impl OlderBatch {
    fn start() -> Self {
        let s3 = FakeS3::start(BUCKET);
        let a = Host::new(&s3);
        std::fs::write(a.ws.join("parent.md"), parent_with_intake()).unwrap();
        std::fs::write(a.ws.join("child.md"), CHILD_TEMPLATE).unwrap();
        let done = r#"{"marker":"done"}"#;
        let tasks = r#"{"tasks":[{"name":"alpha"},{"name":"beta"}]}"#;
        for args in [
            vec!["init", "parent", "--template", "parent.md"],
            vec!["next", "parent", "--with-data", r#"{"go":"yes"}"#],
            vec!["next", "parent", "--with-data", tasks],
            vec!["next", "parent.alpha", "--with-data", done],
        ] {
            let out = a.koto(&args);
            assert!(out.ok(), "{:?}: {}", args, out.describe());
        }
        let owed = ["alpha", "beta"]
            .iter()
            .map(|task| {
                let name = format!("parent.{}", task);
                let id = remote_log(&s3, &a.ws, &name)[0]["session_id"]
                    .as_str()
                    .unwrap()
                    .to_string();
                (name, task.to_string(), id, 0)
            })
            .collect();
        strip_remote_child_list(&s3, &a.ws);
        let b = Host::sharing(&s3, &a.ws);
        OlderBatch { s3, a, b, owed }
    }

    fn parent_log(&self) -> Vec<serde_json::Value> {
        remote_log(&self.s3, &self.b.ws, "parent")
    }

    /// The children are the two the batch started, and the parent's log
    /// registers exactly those, once.
    fn assert_converted(&self) {
        let log = self.parent_log();
        assert_eq!(registrations(&log), self.owed);
        assert_eq!(count(&log, "child_list_begun"), 1);
        assert_eq!(
            remote_children(&self.s3, &self.b.ws),
            vec!["parent.alpha", "parent.beta"],
            "a child was started again"
        );
    }

    /// Neither copy of the parent's log says anything about its children,
    /// and no child was started.
    fn assert_not_converted(&self) {
        let mut logs = vec![self.parent_log()];
        if self.b.session_dir("parent").exists() {
            logs.push(self.b.log("parent"));
        }
        for log in logs {
            assert_eq!(registrations(&log), vec![]);
            assert_eq!(count(&log, "child_list_begun"), 0);
            assert_eq!(count(&log, "rewound"), 0);
        }
        assert!(
            !remote_children(&self.s3, &self.b.ws)
                .iter()
                .any(|n| n.ends_with("-2")),
            "a child was started again"
        );
    }
}

/// The first advance on a host with no copies registers the children the
/// batch has, under their own names and ids, starts none of them again, and
/// records the finished one's result.
#[test]
fn an_older_batch_converts_on_a_host_without_its_children() {
    let t = OlderBatch::start();
    let out = t.b.koto(&["next", "parent"]);
    assert!(out.ok(), "B's first advance: {}", out.describe());
    t.assert_converted();
    let alpha = t.owed[0].2.clone();
    assert_eq!(
        completions(&t.parent_log()),
        vec![("alpha".to_string(), Some(alpha))]
    );

    let out = t.b.koto(&["next", "parent"]);
    assert!(out.ok(), "B's second advance: {}", out.describe());
    t.assert_converted();
}

/// A rewind that opens a new epoch registers them first, in the epoch they
/// belong to.
#[test]
fn a_rewind_on_a_host_without_the_children_registers_them_first() {
    let t = OlderBatch::start();
    let out = t.b.koto(&["rewind", "parent"]);
    assert!(out.ok(), "B's rewind: {}", out.describe());
    t.assert_converted();
    let log = t.parent_log();
    let at = |kind: &str| log.iter().position(|l| l["type"] == kind).unwrap();
    assert!(at("child_list_begun") < at("rewound"));
    assert_eq!(log[at("rewound")]["payload"]["opens_epoch"], true);
}

/// Where the parent's template is missing, a rewind can't read whether the
/// state it leaves materializes children, and the log's own records decide:
/// the children are registered first, and the batch run next is a new
/// epoch's.
#[test]
fn a_rewind_without_the_template_registers_the_children_and_opens_an_epoch() {
    let t = OlderBatch::start();
    let away = t.a.cache.with_file_name("cache-away");
    std::fs::rename(&t.a.cache, &away).unwrap();
    std::fs::create_dir(&t.a.cache).unwrap();
    let out = t.b.koto(&["next", "parent"]);
    assert_eq!(out.code, Some(3), "{}", out.describe());
    assert!(
        out.stdout.contains("failed to read template"),
        "{}",
        out.describe()
    );

    let out = t.b.koto(&["rewind", "parent"]);
    assert!(out.ok(), "B's rewind: {}", out.describe());
    t.assert_converted();
    let log = t.parent_log();
    let at = |kind: &str| log.iter().position(|l| l["type"] == kind).unwrap();
    assert!(at("child_list_begun") < at("rewound"));
    assert!(log[at("rewound")]["payload"]["opens_epoch"].is_null());

    std::fs::remove_dir_all(&t.a.cache).unwrap();
    std::fs::rename(&away, &t.a.cache).unwrap();
    for data in [
        r#"{"go":"yes"}"#,
        r#"{"tasks":[{"name":"alpha"},{"name":"beta"}]}"#,
    ] {
        let out = t.b.koto(&["next", "parent", "--with-data", data]);
        assert!(out.ok(), "{data}: {}", out.describe());
    }
    let epochs: Vec<_> = registrations(&t.parent_log())
        .into_iter()
        .map(|(_, task, _, epoch)| (task, epoch))
        .collect();
    let mut expected = Vec::new();
    for task in ["alpha", "beta"] {
        expected.extend([(task.to_string(), 0), (task.to_string(), 1)]);
    }
    assert_eq!(epochs, expected);
}

/// A child whose header the bucket won't serve fails the advance and the
/// rewind with nothing recorded and nothing started; once the bucket
/// answers, the next advance converts the batch.
#[test]
fn an_unreadable_child_stops_the_conversion_and_the_next_advance_makes_it() {
    let t = OlderBatch::start();
    t.s3.fail("GET", &log_key(&t.b.ws, "parent.beta"), 500);
    for args in [["next", "parent"], ["rewind", "parent"]] {
        let out = t.b.koto(&args);
        assert!(!out.ok(), "{:?} went on: {}", args, out.describe());
        assert!(
            out.describe().contains("parent.beta")
                && out.describe().contains("run the command again"),
            "{:?} doesn't name the child and the way on: {}",
            args,
            out.describe()
        );
        t.assert_not_converted();
    }
    t.s3.clear_faults();
    let out = t.b.koto(&["next", "parent"]);
    assert!(out.ok(), "the advance after it: {}", out.describe());
    t.assert_converted();
}

/// A listing the bucket can't answer says nothing about which children
/// exist, so it stops the conversion the same way.
#[test]
fn a_failed_listing_stops_the_conversion() {
    let t = OlderBatch::start();
    t.s3.garble_listing(&format!("{}/", prefix_of(&t.b.ws)));
    for args in [["next", "parent"], ["rewind", "parent"]] {
        let out = t.b.koto(&args);
        assert!(!out.ok(), "{:?} went on: {}", args, out.describe());
        t.assert_not_converted();
    }
    t.s3.clear_faults();
    let out = t.b.koto(&["next", "parent"]);
    assert!(out.ok(), "the advance after it: {}", out.describe());
    t.assert_converted();
}

/// Names under the parent's prefix that aren't its children are left out: a
/// session whose header names another parent, one with none, and what a
/// removed session left in the bucket with no log.
#[test]
fn a_name_under_the_parents_that_is_not_its_child_is_not_registered() {
    let t = OlderBatch::start();
    let beta = t.s3.object(&log_key(&t.a.ws, "parent.beta")).unwrap();
    for (name, parent) in [
        ("parent.theirs", serde_json::json!("someone-else")),
        ("parent.nobodys", serde_json::Value::Null),
    ] {
        let mut lines = lines_of(&beta);
        lines[0]["workflow"] = serde_json::json!(name);
        lines[0]["parent_workflow"] = parent;
        lines[0]["session_id"] = serde_json::json!(format!("id-of-{}", name));
        let text: String = lines.iter().map(|l| format!("{}\n", l)).collect();
        t.s3.put(&log_key(&t.a.ws, name), text.as_bytes());
    }
    t.s3.put(
        &format!("{}/parent.gone/ctx/notes.md", prefix_of(&t.a.ws)),
        b"left behind",
    );
    let out = t.b.koto(&["next", "parent"]);
    assert!(out.ok(), "B's first advance: {}", out.describe());
    let log = t.parent_log();
    assert_eq!(registrations(&log), t.owed);
    assert_eq!(count(&log, "child_list_begun"), 1);
}

/// Under `--offline` the bucket can't say which children exist, so an older
/// batch isn't converted there. A parent that started no batch still gets a
/// child.
#[test]
fn an_offline_command_converts_no_older_batch_and_still_makes_a_first_child() {
    let t = OlderBatch::start();
    let out = t.b.koto(&["status", "parent"]);
    assert!(out.ok(), "B's read of the parent: {}", out.describe());
    let out = t.b.koto(&["--offline", "next", "parent"]);
    assert!(!out.ok(), "the advance went on: {}", out.describe());
    assert!(
        out.describe().contains("without --offline"),
        "{}",
        out.describe()
    );
    t.assert_not_converted();

    for args in [
        vec!["--offline", "init", "solo", "--template", "parent.md"],
        vec![
            "--offline",
            "init",
            "helper",
            "--parent",
            "solo",
            "--template",
            "child.md",
        ],
    ] {
        let out = t.b.koto(&args);
        assert!(out.ok(), "{:?}: {}", args, out.describe());
    }
    assert_eq!(registrations(&t.b.log("solo")).len(), 1);
}
