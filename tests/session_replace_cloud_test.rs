//! `koto session replace` under the cloud backend
//! (DESIGN-session-replace.md, Decisions 1 to 4), through the real binary
//! against an in-process stand-in bucket (`support/fake_s3.rs`): every part
//! read from the bucket, the successor placed at its synthetic prefix with
//! its log pending, the seal one If-Match PUT on the log the run read, the
//! packs marker, the late records, the import check after the seal, the
//! release, and a re-run that finishes an interrupted attempt.
//!
//! Each test runs up to two hosts over one bucket: a scratch `HOME`,
//! `KOTO_HOME`, `KOTO_WORKFLOWS_DIR` and cache per host, so each has its own
//! store and its own machine id, and two workspace directories, W1 and W2,
//! so each has its own bucket prefix. Every inherited `KOTO_*` variable is
//! removed from each command before the cloud backend is set on the
//! stand-in, so no command reaches any other bucket or store.
//!
//! The floor a replace needs is the first release that reads one, which a
//! development build is below; every command here sets the debug-only
//! `KOTO_TEST_REPLACE_FLOOR` to a low release, and the bucket holds that
//! floor, backdated so it is in effect.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use fake_s3::FakeS3;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: replace-cloud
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
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## middle

Middle.

## done

Done.
"#;

/// A parent that spawns one `work.md` child per submitted task.
const PARENT_TEMPLATE: &str = r#"---
name: replace-cloud-parent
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

const BUCKET: &str = "koto-replace-cloud";

/// The floor every test's bucket holds, and the release the replaces here
/// are told they need.
const FLOOR_KEY: &str = "koto-floor.v1.0.1.0";
const FLOOR: &str = "0.1.0";

struct Hosts {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    w1: PathBuf,
    w2: PathBuf,
    template: PathBuf,
}

impl Hosts {
    fn new() -> Self {
        let hosts = Self::without_floor();
        hosts.floor_in_effect(FLOOR_KEY);
        hosts
    }

    fn without_floor() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let w1 = root.join("w1");
        let w2 = root.join("w2");
        for d in [&w1, &w2] {
            std::fs::create_dir_all(d).unwrap();
        }
        for host in 1..=2 {
            for d in ["home", "koto-home", "cache", "workflows"] {
                std::fs::create_dir_all(root.join(format!("{d}{host}"))).unwrap();
            }
            // Each host its own machine id: koto takes it from the hostname
            // when its config has none, and both run on this one.
            std::fs::write(
                root.join(format!("koto-home{host}/config.toml")),
                format!("[session]\nbackend = \"cloud\"\n\n[machine]\nid = \"host{host}000\"\n"),
            )
            .unwrap();
        }
        // The hosts stand for machines with the same home path, so a template
        // cached on one is at the same place on the others.
        let cache = root.join("koto-home1/cache");
        std::fs::create_dir_all(&cache).unwrap();
        for host in 2..=2 {
            let own = root.join(format!("koto-home{host}/cache"));
            std::os::unix::fs::symlink(&cache, own).unwrap();
        }
        let template = root.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let hosts = Hosts {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            w1,
            w2,
            template,
        };
        hosts.assert_scratch_store();
        hosts
    }

    /// Put a floor key in the bucket, raised long enough ago to be in effect.
    fn floor_in_effect(&self, key: &str) {
        self.s3.put(key, b"{}");
        self.s3
            .set_last_modified(key, SystemTime::now() - Duration::from_secs(3600));
    }

    /// koto resolves each host's root and workflows folder to scratch
    /// directories inside this test's temporary directory.
    fn assert_scratch_store(&self) {
        for host in 1..=2 {
            let out = self
                .cmd(host, &self.w1)
                .args(["session", "dir"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
            assert_eq!(resolved, self.root.join(format!("koto-home{host}")));
            assert!(self.workflows(host).starts_with(&self.root));
        }
    }

    fn workflows(&self, host: u8) -> PathBuf {
        self.root.join(format!("workflows{host}"))
    }

    fn sessions(&self, host: u8) -> PathBuf {
        self.root.join(format!("koto-home{host}")).join("sessions")
    }

    fn cmd(&self, host: u8, dir: &Path) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(dir)
            .env("HOME", self.root.join(format!("home{host}")))
            .env("KOTO_HOME", self.root.join(format!("koto-home{host}")))
            .env("KOTO_WORKFLOWS_DIR", self.workflows(host))
            .env("XDG_CACHE_HOME", self.root.join(format!("cache{host}")))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .env("KOTO_TEST_REPLACE_FLOOR", FLOOR)
            .timeout(Duration::from_secs(120));
        cmd
    }

    fn std_cmd(&self, host: u8, dir: &Path) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(dir)
            .env("HOME", self.root.join(format!("home{host}")))
            .env("KOTO_HOME", self.root.join(format!("koto-home{host}")))
            .env("KOTO_WORKFLOWS_DIR", self.workflows(host))
            .env("XDG_CACHE_HOME", self.root.join(format!("cache{host}")))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .env("KOTO_TEST_REPLACE_FLOOR", FLOOR);
        cmd
    }

    fn run(&self, host: u8, dir: &Path, args: &[&str]) -> std::process::Output {
        self.cmd(host, dir).args(args).output().unwrap()
    }

    fn ok(&self, host: u8, dir: &Path, args: &[&str]) -> std::process::Output {
        let out = self.run(host, dir, args);
        assert!(
            out.status.success(),
            "host {host}: koto {args:?}: {}",
            text(&out)
        );
        out
    }

    fn json(&self, host: u8, dir: &Path, args: &[&str]) -> Value {
        parse(&self.ok(host, dir, args))
    }

    fn init(&self, name: &str) {
        self.ok(
            1,
            &self.w1,
            &["init", name, "--template", self.template.to_str().unwrap()],
        );
    }

    fn advance(&self, host: u8, name: &str) {
        self.ok(
            host,
            &self.w1,
            &[
                "next",
                name,
                "--no-cleanup",
                "--with-data",
                r#"{"go":"yes"}"#,
            ],
        );
    }

    fn add(&self, name: &str, key: &str, value: &str) {
        let out = self
            .cmd(1, &self.w1)
            .args(["context", "add", name, key])
            .write_stdin(value.to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }

    fn get(&self, host: u8, name: &str, key: &str) -> String {
        String::from_utf8(
            self.ok(host, &self.w1, &["context", "get", name, key])
                .stdout,
        )
        .unwrap()
    }

    fn state(&self, host: u8, name: &str) -> String {
        self.json(host, &self.w1, &["status", name])["current_state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Record a session-decided judgment in `name`; returns its id.
    fn judgment(&self, name: &str, what: &str) -> String {
        let v = self.json(
            1,
            &self.w1,
            &[
                "decisions",
                "record",
                name,
                "--kind",
                "judgment",
                "--outcome",
                "settled",
                "--subject",
                &format!("what={what}"),
                "--by",
                "session",
                "--reason",
                "r",
            ],
        );
        v["decision"]["id"].as_str().unwrap().to_string()
    }

    fn listed(&self, host: u8, name: &str) -> Vec<Value> {
        let v = self.json(
            host,
            &self.w1,
            &["decisions", "list", name, "--format", "v1"],
        );
        v["decisions"].as_array().cloned().unwrap_or_default()
    }

    fn replace_in(&self, host: u8, dir: &Path, args: &[&str]) -> std::process::Output {
        let mut all = vec!["session", "replace"];
        all.extend_from_slice(args);
        self.run(host, dir, &all)
    }

    fn replace(&self, args: &[&str]) -> std::process::Output {
        self.replace_in(1, &self.w1, args)
    }

    fn replaced(&self, args: &[&str]) -> Value {
        let out = self.replace(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        parse(&out)
    }

    fn p(&self) -> String {
        prefix_of(&self.w1)
    }

    /// The bucket key of `name`'s log at `prefix`.
    fn log_key(prefix: &str, name: &str) -> String {
        format!("{prefix}/{name}/koto-{name}.state.jsonl")
    }

    fn lines(&self, key: &str) -> Vec<Value> {
        let bytes = self.s3.object(key).unwrap_or_else(|| panic!("no {key}"));
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn header_at(&self, key: &str) -> Value {
        self.lines(key).remove(0)
    }

    fn id(&self, name: &str) -> String {
        self.header_at(&Self::log_key(&self.p(), name))["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// The `session_superseded` events in the bucket's copy of N.
    fn fences(&self, name: &str) -> Vec<Value> {
        self.lines(&Self::log_key(&self.p(), name))
            .into_iter()
            .skip(1)
            .filter(|e| e["type"] == "session_superseded")
            .collect()
    }

    /// The attempt records under N's prefix.
    fn records(&self, name: &str) -> Vec<String> {
        self.s3.keys_under(&format!("{}/{name}/replace/", self.p()))
    }

    /// Every object key in the bucket, the floor left out.
    fn writes(&self) -> Vec<String> {
        let mut keys = self.s3.keys();
        keys.retain(|k| !k.starts_with("koto-floor."));
        keys.sort();
        keys
    }

    /// The bytes of every object in the bucket, for a nothing-written
    /// comparison.
    fn bucket(&self) -> Vec<(String, Vec<u8>)> {
        self.writes()
            .into_iter()
            .map(|k| {
                let b = self.s3.object(&k).unwrap_or_default();
                (k, b)
            })
            .collect()
    }

    /// A half-finished `n` in W1 on host 1: one transition, one key, one
    /// decision. Returns (its id, the decision's id).
    fn source(&self) -> (String, String) {
        self.init("n");
        self.advance(1, "n");
        self.add("n", "notes/a", "alpha");
        let d = self.judgment("n", "first");
        (self.id("n"), d)
    }
}

fn prefix_of(dir: &Path) -> String {
    let digest = Sha256::digest(dir.to_string_lossy().as_bytes());
    hex::encode(digest)[..16].to_string()
}

fn synthetic(sid: &str) -> String {
    hex::encode(Sha256::digest(sid.as_bytes()))[..16].to_string()
}

fn text(out: &std::process::Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn parse(out: &std::process::Output) -> Value {
    if let Ok(v) = serde_json::from_slice(&out.stdout) {
        return v;
    }
    let t = String::from_utf8_lossy(&out.stdout);
    t.lines()
        .last()
        .and_then(|l| l.find('{').and_then(|i| serde_json::from_str(&l[i..]).ok()))
        .unwrap_or_else(|| panic!("no JSON: {}", text(out)))
}

fn refusal(out: &std::process::Output, code: &str, exit: i32) -> Value {
    assert_eq!(out.status.code(), Some(exit), "{}", text(out));
    let v = parse(out);
    assert_eq!(v["error"]["code"], code, "{v:#}");
    v
}

/// Wait for `file` to appear (a pause point reached), up to 60 seconds.
fn wait_for(file: &Path) {
    let started = Instant::now();
    while !file.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{file:?} never appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_replace_places_the_successor_at_its_own_prefix_seals_the_source_and_releases() {
    let h = Hosts::new();
    let (old_id, decision) = h.source();
    let p = h.p();

    let v = h.replaced(&["n"]);
    assert_eq!(v["replaced"], true, "{v:#}");
    let new_id = v["successor"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_id, old_id);
    let pp = synthetic(&new_id);
    assert_eq!(
        v["successor"]["place"],
        json!({"prefix": pp, "name": "n"}),
        "{v:#}"
    );
    assert_eq!(v["source"]["id"], old_id.as_str(), "{v:#}");
    assert_eq!(v["resumed"], false, "{v:#}");

    // N sealed in the bucket.
    let fences = h.fences("n");
    assert_eq!(fences.len(), 1, "{fences:#?}");
    let f = &fences[0]["payload"];
    assert_eq!(f["replaced"], true, "{f:#}");
    assert_eq!(f["by_session_id"], new_id.as_str(), "{f:#}");
    assert_eq!(f["place"], json!({"prefix": pp, "name": "n"}), "{f:#}");
    assert!(f["root"].is_object(), "{f:#}");
    assert_eq!(f["attempt"], new_id.as_str(), "{f:#}");
    assert!(
        f["package"].as_str().unwrap().starts_with("sha256:"),
        "{f:#}"
    );
    assert!(h
        .s3
        .object(&format!("{p}/n/ctx/koto/packs/replaced"))
        .is_some());

    // The successor at P', released, naming its root and the absorbed id.
    let header = h.header_at(&Hosts::log_key(&pp, "n"));
    assert_eq!(header["schema_version"], 1, "{header:#}");
    assert_eq!(header["session_id"], new_id.as_str(), "{header:#}");
    assert!(header["root"].is_object(), "{header:#}");
    assert!(
        header["absorbed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["session_id"] == old_id.as_str()),
        "{header:#}"
    );
    assert!(
        h.s3.keys()
            .iter()
            .any(|k| k.starts_with("koto-names/") && k.contains("/n/") && k.ends_with(&pp)),
        "{:#?}",
        h.s3.keys()
    );
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));

    // The same host goes on from the same state with every key and decision.
    assert_eq!(h.state(1, "n"), "middle");
    assert_eq!(h.get(1, "n", "notes/a"), "alpha");
    assert!(
        h.listed(1, "n")
            .iter()
            .any(|e| e["id"] == decision.as_str() && e["status"] == "in-effect"),
        "{:#?}",
        h.listed(1, "n")
    );
    h.advance(1, "n");
    assert_eq!(h.state(1, "n"), "done");
    // The tick landed at P'.
    assert!(h
        .lines(&Hosts::log_key(&pp, "n"))
        .iter()
        .any(|e| e["type"] == "transitioned" && e["payload"]["to"] == "done"));
}

/// The successor id a run printed on stderr (`successor n <id> at ...`).
fn successor_on_stderr(out: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    err.lines()
        .find_map(|l| {
            let rest = l.strip_prefix("koto session replace: successor ")?;
            Some(rest.split(' ').nth(1)?.to_string())
        })
        .unwrap_or_else(|| panic!("no successor line: {}", text(out)))
}

#[test]
fn every_part_is_read_from_the_bucket_and_a_missing_or_changed_object_refuses() {
    let h = Hosts::new();
    h.source();
    let p = h.p();
    // This host's mirror says something else: the bucket's copy is the one
    // carried.
    let mirror = h.sessions(1).join("n/ctx/notes/a");
    assert!(mirror.is_file(), "{mirror:?}");
    std::fs::write(&mirror, "tampered").unwrap();
    let key = format!("{p}/n/ctx/notes/a");

    // A changed object refuses, naming the key; nothing sealed.
    let good = h.s3.object(&key).unwrap();
    h.s3.put(&key, b"changed in the bucket");
    let out = h.replace(&["n"]);
    let v = refusal(&out, "replace_unreadable", 3);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("notes/a"),
        "{v:#}"
    );
    assert!(h.fences("n").is_empty());

    // A missing object refuses the same way.
    h.s3.remove(&key);
    let out = h.replace(&["n"]);
    let v = refusal(&out, "replace_unreadable", 3);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("notes/a"),
        "{v:#}"
    );
    assert!(h.fences("n").is_empty());
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));

    // Put back, the replace carries the bucket's bytes, not the mirror's.
    h.s3.put(&key, &good);
    let v = h.replaced(&["n"]);
    let pp = v["successor"]["place"]["prefix"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        h.s3.object(&format!("{pp}/n/ctx/notes/a")).unwrap(),
        b"alpha".to_vec()
    );
    assert_eq!(h.get(1, "n", "notes/a"), "alpha");
}

#[test]
fn the_first_write_is_the_attempt_record_and_a_kill_at_each_point_is_finished_by_a_rerun() {
    for point in [
        "after-record",
        "during-copy",
        "after-pending",
        "after-seal",
        "after-carry",
    ] {
        let h = Hosts::new();
        let (old_id, _) = h.source();
        let p = h.p();
        let before = h.writes();
        h.s3.clear_requests();
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace", "n"])
            .env("KOTO_TEST_REPLACE_FAULT", point)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{point}: {}", text(&out));
        let sid = successor_on_stderr(&out);
        let pp = synthetic(&sid);

        // The first write is the create-only record, naming the machine,
        // the cut and the options.
        let first =
            h.s3.requests()
                .into_iter()
                .find(|r| r.method == "PUT" || r.method == "DELETE")
                .unwrap();
        assert_eq!(first.key, format!("{p}/n/replace/{sid}.json"), "{point}");
        assert_eq!(first.if_none_match.as_deref(), Some("*"), "{point}");
        let rec: Value = serde_json::from_slice(&h.s3.object(&first.key).unwrap()).unwrap();
        for field in ["machine", "through_seq", "events_sha256", "options"] {
            assert!(!rec[field].is_null(), "{point}: {field} in {rec:#}");
        }
        assert_eq!(rec["source_id"], old_id.as_str());
        if point == "after-record" {
            let mut now = h.writes();
            now.retain(|k| !before.contains(k));
            assert_eq!(now, vec![first.key.clone()], "{point}");
        }

        // The re-run on the same machine finishes the same attempt and
        // writes only what was missing.
        let placed: Vec<String> = h.s3.keys_under(&format!("{pp}/"));
        h.s3.clear_requests();
        let v = h.replaced(&["n"]);
        assert_eq!(v["successor"]["id"], sid.as_str(), "{point}: {v:#}");
        let sealed = matches!(point, "after-seal" | "after-carry");
        assert_eq!(v["resumed"], sealed, "{point}: {v:#}");
        let log = Hosts::log_key(&pp, "n");
        for r in h.s3.requests().iter().filter(|r| r.method == "PUT") {
            if r.key.starts_with(&format!("{pp}/")) && r.key != log {
                assert!(!placed.contains(&r.key), "{point}: {} PUT again", r.key);
            }
        }
        assert_eq!(h.fences("n").len(), 1, "{point}");
        assert!(h.records("n").is_empty(), "{point}: {:?}", h.records("n"));
        assert_eq!(h.header_at(&log)["schema_version"], 1, "{point}");
        assert_eq!(h.state(1, "n"), "middle", "{point}");
        assert_eq!(h.get(1, "n", "notes/a"), "alpha", "{point}");
    }
}

#[test]
fn a_lost_seal_answer_is_settled_from_the_log() {
    let h = Hosts::new();
    h.source();
    let log = Hosts::log_key(&h.p(), "n");
    h.s3.fail_after_storing(&log, 500);
    let v = h.replaced(&["n"]);
    h.s3.clear_faults();
    assert_eq!(h.fences("n").len(), 1);
    assert_eq!(
        h.fences("n")[0]["payload"]["attempt"],
        v["successor"]["id"],
        "{v:#}"
    );
    assert_eq!(h.state(1, "n"), "middle");
}

#[test]
fn an_event_after_the_cut_refuses_the_seal_and_deletes_the_attempt() {
    let h = Hosts::new();
    h.source();
    let pause = h.root.join("seal.pause");
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    h.add("n", "notes/b", "late");
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    let v = refusal(&out, "session_busy", 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nothing was sealed"),
        "{v:#}"
    );
    let sid = successor_on_stderr(&out);
    assert!(h.fences("n").is_empty());
    assert!(h.s3.keys_under(&format!("{}/", synthetic(&sid))).is_empty());
    assert!(h.records("n").is_empty());
    // The source goes on as it was.
    assert_eq!(h.get(1, "n", "notes/b"), "late");
}

#[test]
fn a_bucket_without_conditional_writes_refuses_and_writes_nothing_unconditionally() {
    let h = Hosts::new();
    h.source();
    let log = Hosts::log_key(&h.p(), "n");
    let before = h.s3.object(&log).unwrap();
    h.s3.fail("PUT", &log, 501);
    h.s3.clear_requests();
    let out = h.replace(&["n"]);
    refusal(&out, "replace_unsupported", 2);
    h.s3.clear_faults();
    assert_eq!(h.s3.object(&log).unwrap(), before);
    for r in
        h.s3.requests()
            .iter()
            .filter(|r| r.method == "PUT" && r.key == log)
    {
        assert!(
            r.if_match.is_some(),
            "an unconditional PUT of the log: {r:?}"
        );
    }
}

#[test]
fn two_hosts_replacing_at_once_land_one_seal() {
    // At the same cut the loser names the winner and exits 0.
    let h = Hosts::new();
    h.source();
    h.ok(2, &h.w1, &["status", "n"]);
    let pause = h.root.join("seal.pause");
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    let out2 = h.replace_in(2, &h.w1, &["n"]);
    assert_eq!(out2.status.code(), Some(0), "{}", text(&out2));
    let winner = parse(&out2)["successor"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::remove_file(&pause).unwrap();
    let out1 = child.wait_with_output().unwrap();
    assert_eq!(out1.status.code(), Some(0), "{}", text(&out1));
    let v = parse(&out1);
    assert_eq!(
        v["winner"]["id"],
        winner.as_str(),
        "{}\nhost 2: {}",
        text(&out1),
        text(&out2)
    );
    let loser = successor_on_stderr(&out1);
    assert_ne!(loser, winner);
    assert!(h
        .s3
        .keys_under(&format!("{}/", synthetic(&loser)))
        .is_empty());
    assert_eq!(h.fences("n").len(), 1);
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));

    // At different cuts the loser refuses, naming the successor.
    let h = Hosts::new();
    h.source();
    h.ok(2, &h.w1, &["status", "n"]);
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    let out = h
        .cmd(2, &h.w1)
        .args(["context", "add", "n", "notes/c"])
        .write_stdin("host two")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out2 = h.replace_in(2, &h.w1, &["n"]);
    assert_eq!(out2.status.code(), Some(0), "{}", text(&out2));
    let winner = parse(&out2)["successor"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::remove_file(&pause).unwrap();
    let out1 = child.wait_with_output().unwrap();
    let v = refusal(&out1, "replace_source_sealed", 2);
    assert!(
        v["error"]["message"].as_str().unwrap().contains(&winner),
        "{v:#}"
    );
    let loser = successor_on_stderr(&out1);
    assert!(h
        .s3
        .keys_under(&format!("{}/", synthetic(&loser)))
        .is_empty());
    assert_eq!(h.fences("n").len(), 1);
}

#[test]
fn replace_and_supersede_race_and_exactly_one_commits() {
    // The supersede lands while the replace waits to seal.
    let h = Hosts::new();
    h.source();
    let pause = h.root.join("seal.pause");
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    let t = h.template.to_str().unwrap().to_string();
    h.ok(
        1,
        &h.w2,
        &[
            "init",
            "s",
            "--template",
            &t,
            "--continues",
            "n",
            "--supersede",
        ],
    );
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    refusal(&out, "replace_source_superseded", 2);
    let fences = h.fences("n");
    assert_eq!(fences.len(), 1, "{fences:#?}");
    assert_ne!(fences[0]["payload"]["replaced"], true);
    let loser = successor_on_stderr(&out);
    assert!(h
        .s3
        .keys_under(&format!("{}/", synthetic(&loser)))
        .is_empty());

    // The replace lands first, and a supersede from a host holding the
    // copy from before it reports the replace.
    let h = Hosts::new();
    h.source();
    h.ok(2, &h.w1, &["status", "n"]);
    h.replaced(&["n"]);
    let t = h.template.to_str().unwrap().to_string();
    let out = h.run(
        2,
        &h.w2,
        &[
            "init",
            "s",
            "--template",
            &t,
            "--continues",
            "n",
            "--supersede",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("session_replaced"),
        "{}",
        text(&out)
    );
    assert_eq!(h.fences("n").len(), 1);
}

#[test]
fn an_import_refuses_before_anything_is_written_and_one_after_the_seal_revokes_it() {
    let p = |h: &Hosts| h.p();
    // migrated.json, a back-reference with no marker, a takeover directory.
    for case in ["marker", "back-reference", "takeover"] {
        let h = Hosts::new();
        h.source();
        match case {
            "marker" => h.s3.put(&format!("{}/n/migrated.json", p(&h)), b"{}"),
            "back-reference" => h.s3.put(
                &format!("{}/n/ctx/koto/continued-by/abcdef0123456789/m", p(&h)),
                b"{}",
            ),
            _ => std::fs::create_dir_all(h.sessions(1).join(".takeover-n")).unwrap(),
        }
        let before = h.bucket();
        let out = h.replace(&["n"]);
        let v = refusal(&out, "replace_source_migrated", 2);
        assert_eq!(v["error"]["import"], "unfinished", "{case}: {v:#}");
        assert_eq!(h.bucket(), before, "{case}: something was written");
    }

    // An import that lands right after the seal: the seal is withdrawn on
    // the sealed ETag and the successor deleted.
    let h = Hosts::new();
    h.source();
    let log = Hosts::log_key(&p(&h), "n");
    h.s3.put_after("PUT", &log, &format!("{}/n/migrated.json", p(&h)), b"{}");
    h.s3.clear_requests();
    let out = h.replace(&["n"]);
    let v = refusal(&out, "replace_source_migrated", 2);
    assert_eq!(v["error"]["import"], "unfinished", "{v:#}");
    let sid = successor_on_stderr(&out);
    let events = h.lines(&log);
    let last = events.last().unwrap();
    assert_eq!(last["type"], "seal_revoked", "{last:#}");
    assert_eq!(last["payload"]["by_session_id"], sid.as_str(), "{last:#}");
    let puts: Vec<_> =
        h.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && r.key == log)
            .collect();
    assert_eq!(puts.len(), 2, "{puts:#?}");
    assert!(puts[1].if_match.is_some(), "{puts:#?}");
    assert!(h.s3.keys_under(&format!("{}/", synthetic(&sid))).is_empty());
    assert!(h.records("n").is_empty());
    // Nothing points at the deleted successor: not the name index, and not
    // the packs marker the seal left on the source.
    let pp = synthetic(&sid);
    assert!(
        !h.s3
            .keys()
            .iter()
            .any(|k| k.starts_with("koto-names/") && k.ends_with(&pp)),
        "{:#?}",
        h.s3.keys()
    );
    assert!(h
        .s3
        .object(&format!("{}/n/ctx/koto/packs/replaced", h.p()))
        .is_none());
}

/// A withdrawn seal's successor that can't all be deleted is finished off by
/// the next run.
#[test]
fn a_withdrawn_successor_that_cant_all_be_deleted_is_swept_by_the_next_run() {
    let h = Hosts::new();
    h.source();
    let p = h.p();
    let place = format!("{p}/new/");
    let args = ["n", "--as", "new"];
    h.s3.put_after(
        "PUT",
        &Hosts::log_key(&p, "n"),
        &format!("{p}/n/migrated.json"),
        b"{}",
    );
    h.s3.fail("DELETE", &format!("{place}ctx/notes/a"), 403);
    let out = h.replace(&args);
    refusal(&out, "replace_source_migrated", 2);
    let said = text(&out);
    assert!(said.contains("couldn't all be deleted"), "{said}");
    assert!(!said.contains("the successor was deleted"), "{said}");
    assert_eq!(h.records("n").len(), 1);
    h.s3.clear_faults();
    refusal(&h.replace(&args), "replace_source_migrated", 2);
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));
    assert_eq!(h.s3.keys_under(&place), Vec::<String>::new());
}

#[test]
fn a_decision_record_written_before_the_seal_is_carried() {
    let h = Hosts::new();
    let (_, d) = h.source();
    let p = h.p();
    let area = format!("{p}/n/ctx/koto/decisions/");
    let existing =
        h.s3.keys_under(&area)
            .into_iter()
            .find(|k| k.contains(&d))
            .unwrap_or_else(|| panic!("{:#?}", h.s3.keys_under(&area)));
    let bytes = h.s3.object(&existing).unwrap();
    let late = existing.replace(&d, "late-record");
    let pause = h.root.join("seal.pause");
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    h.s3.put(&late, &bytes);
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let pp = synthetic(parse(&out)["successor"]["id"].as_str().unwrap());
    let carried = late.replacen(&format!("{p}/"), &format!("{pp}/"), 1);
    assert_eq!(h.s3.object(&carried), Some(bytes));
}

#[test]
fn a_late_record_that_cant_be_read_refuses_and_a_rerun_carries_it() {
    let h = Hosts::new();
    let (_, d) = h.source();
    let p = h.p();
    let area = format!("{p}/n/ctx/koto/decisions/");
    let existing =
        h.s3.keys_under(&area)
            .into_iter()
            .find(|k| k.contains(&d))
            .unwrap();
    let bytes = h.s3.object(&existing).unwrap();
    let late = existing.replace(&d, "late-record");
    // The record lands as the seal does, so only the carry reads it.
    h.s3.put_after("PUT", &Hosts::log_key(&p, "n"), &late, &bytes);
    h.s3.fail("GET", &late, 500);
    let out = h.replace(&["n"]);
    let v = refusal(&out, "replace_unreadable", 1);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("late-record"),
        "{v:#}"
    );
    let sid = successor_on_stderr(&out);
    let carried = late.replacen(&format!("{p}/"), &format!("{}/", synthetic(&sid)), 1);
    assert!(h.s3.object(&carried).is_none());

    h.s3.clear_faults();
    let v = h.replaced(&["n"]);
    assert_eq!(v["resumed"], true, "{v:#}");
    assert_eq!(v["successor"]["id"], sid.as_str(), "{v:#}");
    assert_eq!(h.s3.object(&carried), Some(bytes));
}

#[test]
fn a_read_the_network_fails_exits_1_and_a_refused_one_exits_3() {
    let h = Hosts::new();
    h.source();
    let p = h.p();
    let log = Hosts::log_key(&p, "n");
    let note = format!("{p}/n/ctx/notes/a");
    for (key, status, exit) in [
        (&log, 503, 1),
        (&log, 403, 3),
        (&note, 500, 1),
        (&note, 403, 3),
    ] {
        h.s3.fail("GET", key, status);
        let out = h.replace(&["n"]);
        refusal(&out, "replace_unreadable", exit);
        assert!(h.fences("n").is_empty(), "{key} {status}");
        h.s3.clear_faults();
    }
    let v = h.replaced(&["n"]);
    assert_eq!(v["replaced"], true, "{v:#}");
}

#[test]
fn as_new_claims_the_name_first_and_a_held_claim_refuses() {
    let h = Hosts::new();
    h.source();
    let p = h.p();
    let claim = format!("{p}/m/replace-target.json");
    h.s3.put(&claim, br#"{"v":1,"sid":"someone-else","source":"x"}"#);
    let out = h.replace(&["n", "--as", "m"]);
    refusal(&out, "replace_name_taken", 2);
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));
    h.s3.remove(&claim);

    h.s3.clear_requests();
    let v = h.replaced(&["n", "--as", "m"]);
    assert_eq!(
        v["successor"]["place"],
        json!({"prefix": p, "name": "m"}),
        "{v:#}"
    );
    let first_under_m =
        h.s3.requests()
            .into_iter()
            .find(|r| r.method == "PUT" && r.key.starts_with(&format!("{p}/m/")))
            .unwrap();
    assert_eq!(first_under_m.key, claim);
    assert_eq!(first_under_m.if_none_match.as_deref(), Some("*"));
    assert!(h.s3.object(&claim).is_none(), "the claim was left");
    assert_eq!(h.header_at(&Hosts::log_key(&p, "m"))["schema_version"], 1);
    assert_eq!(h.state(1, "m"), "middle");
}

#[test]
fn from_replaces_another_workspaces_copy_into_this_one() {
    let h = Hosts::new();
    h.source();
    let w1 = h.w1.to_str().unwrap().to_string();
    let p2 = prefix_of(&h.w2);

    // A session already named n in this workspace refuses.
    let t = h.template.to_str().unwrap().to_string();
    let other = Hosts::log_key(&p2, "n");
    h.s3.put(&other, b"{}\n");
    let out = h.replace_in(2, &h.w2, &["n", "--from", &w1]);
    refusal(&out, "replace_name_taken", 2);
    h.s3.remove(&other);
    let _ = t;

    let v = parse(&{
        let out = h.replace_in(2, &h.w2, &["n", "--from", &w1]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        out
    });
    assert_eq!(
        v["successor"]["place"],
        json!({"prefix": p2, "name": "n"}),
        "{v:#}"
    );
    assert_eq!(h.fences("n").len(), 1);
    assert_eq!(
        h.json(2, &h.w2, &["status", "n"])["current_state"],
        "middle"
    );
}

#[test]
fn trust_template_takes_the_compiled_template_from_the_bucket() {
    let h = Hosts::new();
    h.source();
    // Host 2 has never compiled the template, and neither its source nor
    // host 1's compiled copy can be read.
    std::fs::remove_file(&h.template).unwrap();
    let compiled = h
        .lines(&Hosts::log_key(&h.p(), "n"))
        .into_iter()
        .find(|e| e["type"] == "workflow_initialized")
        .and_then(|e| e["payload"]["template_path"].as_str().map(PathBuf::from))
        .unwrap();
    std::fs::remove_file(&compiled).unwrap();
    let out = h.replace_in(2, &h.w1, &["n"]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(h.fences("n").is_empty());
    let out = h.replace_in(2, &h.w1, &["n", "--trust-template"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(h.fences("n").len(), 1);
    // The bucket's compiled template, checked against the log's hash, is
    // now in host 2's cache.
    let from_bucket = h.s3.object(&format!("{}/n/template.json", h.p())).unwrap();
    let mut files = Vec::new();
    let mut stack = vec![h.root.join("koto-home2/cache")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                files.push(e.path());
            }
        }
    }
    assert!(
        files
            .iter()
            .any(|f| std::fs::read(f).ok().as_deref() == Some(&from_bucket[..])),
        "{files:#?}"
    );
}

#[test]
fn the_floor_then_the_uncarried_areas_are_read_last_and_an_unmet_floor_refuses() {
    for (case, key, in_effect) in [
        ("missing", None, false),
        ("too low", Some("koto-floor.v1.0.0.1"), true),
        ("pending", Some(FLOOR_KEY), false),
        ("unreadable", Some("koto-floor.v1.not-a-release"), false),
    ] {
        let h = Hosts::without_floor();
        h.source();
        if let Some(key) = key {
            if in_effect {
                h.floor_in_effect(key);
            } else {
                h.s3.put(key, b"{}");
            }
        }
        let out = h.replace(&["n"]);
        let v = refusal(&out, "replace_floor_unmet", 2);
        assert_eq!(v["error"]["sealed"], false, "{case}: {v:#}");
        assert!(h.fences("n").is_empty(), "{case}");
        let sid = successor_on_stderr(&out);
        assert_eq!(h.records("n").len(), 1, "{case}");

        // Raised and in effect, the same attempt resumes.
        if let Some(key) = key {
            h.s3.remove(key);
        }
        h.floor_in_effect(FLOOR_KEY);
        h.s3.clear_requests();
        let v = h.replaced(&["n"]);
        assert_eq!(v["successor"]["id"], sid.as_str(), "{case}: {v:#}");

        // The last requests before the seal's PUT are the floor's GET and
        // then the listing of the areas a replace doesn't carry.
        let log = Hosts::log_key(&h.p(), "n");
        let reqs = h.s3.requests();
        let seal = reqs
            .iter()
            .position(|r| r.method == "PUT" && r.key == log)
            .unwrap();
        assert_eq!(
            reqs[seal - 1].list_prefix.as_deref(),
            Some(format!("{}/n/ctx/koto/children", h.p()).as_str()),
            "{case}: {:#?}",
            &reqs[..seal]
        );
        assert_eq!(reqs[seal - 2].method, "GET", "{case}: {:#?}", &reqs[..seal]);
        assert_eq!(reqs[seal - 2].key, FLOOR_KEY, "{case}");
        assert_eq!(
            reqs[seal - 3].list_prefix.as_deref(),
            Some("koto-floor."),
            "{case}"
        );
    }
}

#[test]
fn replace_refuses_offline_and_allow_store_mismatch() {
    let h = Hosts::new();
    h.source();
    for flag in ["--offline", "--allow-store-mismatch"] {
        let before = h.bucket();
        let out = h.run(1, &h.w1, &[flag, "session", "replace", "n"]);
        assert_eq!(out.status.code(), Some(2), "{flag}: {}", text(&out));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(flag)
                || String::from_utf8_lossy(&out.stderr).contains(flag),
            "{flag}: {}",
            text(&out)
        );
        assert_eq!(h.bucket(), before, "{flag}");
    }
}

/// The requests of one `koto next` with evidence, by method and key, the
/// session's prefix written `<p>`.
fn tick(h: &Hosts, name: &str, prefix: &str) -> Vec<String> {
    h.s3.clear_requests();
    // No check window: a tick right after another command would otherwise
    // reuse that command's listing, which a steady tick has none of.
    let out = h
        .cmd(1, &h.w1)
        .args([
            "next",
            name,
            "--no-cleanup",
            "--with-data",
            r#"{"go":"yes"}"#,
        ])
        .env("KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    h.s3.requests()
        .into_iter()
        .map(|r| {
            let key = r.key.replacen(&format!("{prefix}/"), "<p>/", 1);
            match r.list_prefix {
                Some(lp) => format!("LIST {}", lp.replacen(&format!("{prefix}/"), "<p>/", 1)),
                None => format!("{} {key}", r.method),
            }
        })
        .collect()
}

#[test]
fn a_tick_at_the_synthetic_prefix_costs_what_one_at_a_workspace_prefix_does() {
    let h = Hosts::new();
    h.init("n");
    let v = h.replaced(&["n"]);
    let pp = v["successor"]["place"]["prefix"]
        .as_str()
        .unwrap()
        .to_string();
    // A fresh session at the workspace's own prefix, same template, same
    // state: its first tick after init is the pinned nine.
    h.init("o");
    let fresh = tick(&h, "o", &h.p());
    assert_eq!(fresh.len(), 9, "{fresh:#?}");
    let at_pp = tick(&h, "n", &pp);
    let renamed: Vec<String> = at_pp
        .iter()
        .map(|r| r.replace("/n/", "/o/").replace("koto-n.", "koto-o."))
        .collect();
    assert_eq!(renamed, fresh, "at P': {at_pp:#?}");
}

/// Host 2 starts the parent `par`, and host 1 reads it before it has
/// children, so host 1's mirror never gets a copy of one.
fn parent_on_host_2(h: &Hosts) {
    let parent = h.root.join("parent.md");
    std::fs::write(&parent, PARENT_TEMPLATE).unwrap();
    h.ok(
        2,
        &h.w1,
        &["init", "par", "--template", parent.to_str().unwrap()],
    );
    h.ok(1, &h.w1, &["status", "par"]);
}

/// [`parent_on_host_2`], with the children `tasks` started on host 2 and
/// each one in `finish` run to its end there.
fn batch_on_host_2(h: &Hosts, tasks: &[&str], finish: &[&str]) {
    parent_on_host_2(h);
    let entries: Vec<Value> = tasks.iter().map(|t| json!({"name": t})).collect();
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par",
            "--with-data",
            &json!({"tasks": entries}).to_string(),
        ],
    );
    for task in finish {
        h.advance(2, &format!("par.{task}"));
        h.advance(2, &format!("par.{task}"));
    }
    for task in tasks {
        assert!(
            !h.sessions(1).join(format!("par.{task}")).exists(),
            "host 1 has no copy of par.{task}"
        );
    }
}

/// The `(session, detail)` of each `child` tie in a refusal.
fn child_ties(v: &Value) -> Vec<(String, String)> {
    v["error"]["ties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["kind"] == "child")
        .map(|t| {
            (
                t["session"].as_str().unwrap().to_string(),
                t["detail"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn a_child_running_on_another_host_refuses_until_it_finishes() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a", "b"], &["a"]);
    let before = h.bucket();
    for args in [&["par"][..], &["par", "--restart"], &["par", "--as", "new"]] {
        let v = refusal(&h.replace(args), "replace_not_alone", 2);
        let ties = child_ties(&v);
        assert_eq!(ties.len(), 1, "only the running child: {v:#}");
        assert_eq!(ties[0].0, "par.b");
        assert!(ties[0].1.contains("'start'"), "{v:#}");
        assert_eq!(h.bucket(), before, "nothing was written");
    }

    h.advance(2, "par.b");
    h.advance(2, "par.b");
    h.replaced(&["par"]);
}

#[test]
fn a_child_that_cant_be_read_refuses() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a", "b"], &["a", "b"]);
    let before = h.bucket();
    let key = Hosts::log_key(&h.p(), "par.b");

    // A bucket that won't answer for it.
    h.s3.fail("GET", &key, 403);
    let v = refusal(&h.replace(&["par"]), "replace_unreadable", 3);
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("'par.b'"), "{v:#}");
    h.s3.clear_faults();

    // A bucket that fails on its side, which a later run can find working.
    h.s3.fail("GET", &key, 503);
    let v = refusal(&h.replace(&["par"]), "replace_unreadable", 1);
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("'par.b'"), "{v:#}");
    h.s3.clear_faults();

    // A log that doesn't parse.
    let log = h.s3.object(&key).unwrap();
    h.s3.put(&key, b"not a log\n");
    refusal(&h.replace(&["par"]), "replace_unreadable", 3);
    h.s3.put(&key, &log);

    assert_eq!(h.bucket(), before, "nothing was written");
    h.replaced(&["par"]);
}

#[test]
fn an_unreadable_child_is_listed_beside_a_running_one() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a", "b"], &["a"]);
    h.s3.fail("GET", &Hosts::log_key(&h.p(), "par.a"), 403);
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    let ties = child_ties(&v);
    let names: Vec<&str> = ties.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(names, ["par.a", "par.b"], "{v:#}");
    assert!(ties[0].1.contains("can't be read"), "{v:#}");
}

#[test]
fn a_replaced_parents_children_are_still_found() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &["a"]);
    let first = h.replaced(&["par"]);
    let at = first["successor"]["place"]["prefix"].as_str().unwrap();
    let header = h.header_at(&Hosts::log_key(at, "par"));
    assert_eq!(
        header["absorbed"][0]["store"]["prefix"],
        h.p(),
        "the entry names the place the earlier session lived at"
    );

    // Host 2 takes the child back out of its end, so it's running again.
    h.ok(2, &h.w1, &["rewind", "par.a"]);
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    let ties = child_ties(&v);
    assert_eq!(ties.len(), 1, "{v:#}");
    assert_eq!(ties[0].0, "par.a");
}

#[test]
fn a_childs_own_child_running_on_another_host_refuses() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    // A child that is itself a parent, with one child running.
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par",
            "--with-data",
            &json!({"tasks": [{"name": "mid", "template": "parent.md"}]}).to_string(),
        ],
    );
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par.mid",
            "--with-data",
            &json!({"tasks": [{"name": "leaf"}]}).to_string(),
        ],
    );
    h.ok(2, &h.w1, &["cancel", "par.mid"]);
    assert!(!h.sessions(1).join("par.mid").exists());
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    let ties = child_ties(&v);
    let names: Vec<&str> = ties.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(
        names,
        ["par.mid.leaf"],
        "the cancelled child is no tie: {v:#}"
    );
}

#[test]
fn a_child_at_its_end_with_no_recorded_result_is_read_from_its_template() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &["a"]);
    // A log that reached its terminal state and says nothing more.
    let key = Hosts::log_key(&h.p(), "par.a");
    let log = String::from_utf8(h.s3.object(&key).unwrap()).unwrap();
    let end = log
        .lines()
        .position(|l| l.contains("\"type\":\"transitioned\"") && l.contains("\"done\""))
        .expect("the child reached done");
    let cut: String = log
        .lines()
        .take(end + 1)
        .map(|l| format!("{l}\n"))
        .collect();
    assert_ne!(cut, log, "the result was recorded after it");
    h.s3.put(&key, cut.as_bytes());

    // Without the template, or with another one, nothing says it ended.
    let template = format!("{}/par.a/template.json", h.p());
    let held =
        h.s3.object(&template)
            .expect("the child's compiled template");
    h.s3.remove(&template);
    refusal(&h.replace(&["par"]), "replace_unreadable", 3);
    h.s3.put(&template, b"{}");
    refusal(&h.replace(&["par"]), "replace_unreadable", 3);

    h.s3.put(&template, &held);
    h.replaced(&["par"]);
}

/// The sessions named by the `child_missing` ties in a refusal.
fn missing_ties(v: &Value) -> Vec<String> {
    v["error"]["ties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["kind"] == "child_missing")
        .map(|t| t["session"].as_str().unwrap().to_string())
        .collect()
}

/// The `(name, status)` of each child a refusal lists.
fn refused_children(v: &Value) -> Vec<(String, String)> {
    v["error"]["children"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_string(),
                c["status"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

impl Hosts {
    /// Take every object of `name` out of the bucket; returns them.
    fn lose(&self, name: &str) -> Vec<(String, Vec<u8>)> {
        let keys = self.s3.keys_under(&format!("{}/{name}/", self.p()));
        assert!(!keys.is_empty(), "{name} is in the bucket");
        keys.into_iter()
            .map(|key| {
                let bytes = self.s3.object(&key).unwrap();
                self.s3.remove(&key);
                (key, bytes)
            })
            .collect()
    }

    /// Start `koto session replace <args>` on host 1, held at `seal`.
    fn held_at_seal(&self, args: &[&str]) -> (std::process::Child, PathBuf) {
        let pause = self.root.join("seal.pause");
        let child = self
            .std_cmd(1, &self.w1)
            .args(["session", "replace"])
            .args(args)
            .env(
                "KOTO_TEST_REPLACE_PAUSE",
                format!("seal:{}", pause.display()),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        wait_for(&pause);
        (child, pause)
    }

    /// The `children_gone` of the `session_absorbed` event in the log of
    /// the successor a replace printed as `v`; `None` when it has no such
    /// field.
    fn logged_gone(&self, v: &Value) -> Option<Value> {
        let place = &v["successor"]["place"];
        let key = Self::log_key(
            place["prefix"].as_str().unwrap(),
            place["name"].as_str().unwrap(),
        );
        let events = self.lines(&key);
        let absorbed: Vec<&Value> = events
            .iter()
            .filter(|e| e["type"] == "session_absorbed")
            .collect();
        assert_eq!(absorbed.len(), 1, "{events:#?}");
        absorbed[0]["payload"].get("children_gone").cloned()
    }
}

#[test]
fn a_running_child_whose_upload_was_refused_needs_child_gone() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    // Host 2's uploads of the child's log are refused: the child runs there
    // and the bucket never hears of it.
    let key = Hosts::log_key(&h.p(), "par.a");
    h.s3.fail("PUT", &key, 403);
    h.ok(
        2,
        &h.w1,
        &["next", "par", "--with-data", r#"{"tasks":[{"name":"a"}]}"#],
    );
    h.s3.clear_faults();
    assert!(h.s3.object(&key).is_none(), "the bucket has no log for it");
    assert!(h.sessions(2).join("par.a").exists(), "host 2 runs it");
    let before = h.bucket();

    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.a"], "{v:#}");
    assert!(child_ties(&v).is_empty(), "{v:#}");
    let detail = v["error"]["ties"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("Check the host that ran it"), "{detail}");
    assert!(
        !detail.contains("koto session replace") && v["error"].get("next").is_none(),
        "no command to paste: {v:#}"
    );
    assert_eq!(h.bucket(), before, "nothing was written");

    // On the host that runs it, the flag is refused: koto can see it there.
    let out = h.replace_in(2, &h.w1, &["par", "--child-gone", "par.a"]);
    let v = refusal(&out, "replace_child_not_missing", 2);
    assert_eq!(
        refused_children(&v),
        [("par.a".to_string(), "running".to_string())],
        "{v:#}"
    );
    assert_eq!(h.bucket(), before, "nothing was written");

    let v = h.replaced(&["par", "--child-gone", "par.a", "--child-gone", "par.a"]);
    assert_eq!(v["children_gone"], json!(["par.a"]), "{v:#}");
    assert_eq!(h.logged_gone(&v), Some(json!(["par.a"])));
    h.ok(2, &h.w1, &["status", "par"]);
}

#[test]
fn a_child_removed_while_running_needs_child_gone() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    h.ok(
        2,
        &h.w1,
        &[
            "init",
            "par.x",
            "--parent",
            "par",
            "--template",
            h.template.to_str().unwrap(),
        ],
    );
    h.ok(2, &h.w1, &["session", "cleanup", "par.x"]);
    assert!(h.s3.object(&Hosts::log_key(&h.p(), "par.x")).is_none());

    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.x"], "{v:#}");
    let v = h.replaced(&["par", "--restart", "--child-gone", "par.x"]);
    assert_eq!(v["children_gone"], json!(["par.x"]), "{v:#}");
    assert_eq!(h.logged_gone(&v), Some(json!(["par.x"])));
}

#[test]
fn a_child_whose_name_another_session_holds_is_missing() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["b"], &[]);
    let key = Hosts::log_key(&h.p(), "par.b");
    let log = String::from_utf8(h.s3.object(&key).unwrap()).unwrap();
    let id = h.header_at(&key)["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    h.s3.put(
        &key,
        log.replace(&id, "00000000-0000-4000-8000-000000000000")
            .as_bytes(),
    );
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.b"], "{v:#}");
    h.replaced(&["par", "--child-gone", "par.b"]);
}

#[test]
fn a_collected_child_thats_gone_from_the_bucket_doesnt_refuse() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &["a"]);
    // Host 2 collects the result, then the child goes.
    h.ok(2, &h.w1, &["next", "par"]);
    assert!(
        h.lines(&Hosts::log_key(&h.p(), "par"))
            .iter()
            .any(|e| e["type"] == "child_completed"),
        "the parent collected it"
    );
    h.lose("par.a");

    // It needs no flag, and takes none.
    let v = refusal(
        &h.replace(&["par", "--child-gone", "par.a"]),
        "replace_child_not_missing",
        2,
    );
    assert_eq!(
        refused_children(&v),
        [("par.a".to_string(), "finished".to_string())],
        "{v:#}"
    );
    let v = h.replaced(&["par"]);
    assert!(v.get("children_gone").is_none(), "{v:#}");
    assert_eq!(h.logged_gone(&v), None, "the field is left out when empty");
}

#[test]
fn child_gone_takes_only_a_missing_child_and_one_bad_name_refuses_them_all() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["done", "lost", "run"], &["done"]);
    h.lose("par.lost");
    let before = h.bucket();

    let v = refusal(
        &h.replace(&[
            "par",
            "--child-gone",
            "par.lost",
            "--child-gone",
            "par.run",
            "--child-gone",
            "par.done",
            "--child-gone",
            "par.nobody",
        ]),
        "replace_child_not_missing",
        2,
    );
    let want = [
        ("par.done", "finished"),
        ("par.nobody", "not_registered"),
        ("par.run", "running"),
    ]
    .map(|(n, s)| (n.to_string(), s.to_string()));
    assert_eq!(refused_children(&v), want, "{v:#}");
    assert_eq!(h.bucket(), before, "nothing was written");

    // A child the bucket won't show: refused, and a retry helps only when
    // the bucket itself failed.
    let key = Hosts::log_key(&h.p(), "par.run");
    for (status, exit) in [(403, 3), (503, 1)] {
        h.s3.fail("GET", &key, status);
        let v = refusal(
            &h.replace(&["par", "--child-gone", "par.lost", "--child-gone", "par.run"]),
            "replace_unreadable",
            exit,
        );
        assert_eq!(
            refused_children(&v),
            [("par.run".to_string(), "unreadable".to_string())],
            "{v:#}"
        );
        h.s3.clear_faults();
    }
    assert_eq!(h.bucket(), before, "nothing was written");

    // Naming the missing child leaves the running one in the way.
    let v = refusal(
        &h.replace(&["par", "--child-gone", "par.lost"]),
        "replace_not_alone",
        2,
    );
    assert!(missing_ties(&v).is_empty(), "{v:#}");
    assert_eq!(child_ties(&v).len(), 1, "{v:#}");
    assert_eq!(h.bucket(), before, "nothing was written");
}

#[test]
fn a_missing_child_that_uploads_before_the_seal_refuses() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &[]);
    let held = h.lose("par.a");
    let (child, pause) = h.held_at_seal(&["par", "--child-gone", "par.a"]);
    for (key, bytes) in &held {
        h.s3.put(key, bytes);
    }
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    let v = refusal(&out, "replace_child_not_missing", 2);
    assert_eq!(v["error"]["stage"], "sealing", "{v:#}");
    assert_eq!(v["error"]["sealed"], false, "{v:#}");
    assert_eq!(
        refused_children(&v),
        [("par.a".to_string(), "running".to_string())],
        "{v:#}"
    );
    assert!(h.fences("par").is_empty());
    assert!(h.records("par").is_empty(), "the attempt is dropped");
    let sid = successor_on_stderr(&out);
    assert!(h.s3.keys_under(&format!("{}/", synthetic(&sid))).is_empty());
}

#[test]
fn a_missing_child_that_cant_be_read_again_before_the_seal_keeps_the_attempt() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &[]);
    h.lose("par.a");
    let (child, pause) = h.held_at_seal(&["par", "--child-gone", "par.a"]);
    h.s3.fail("GET", &Hosts::log_key(&h.p(), "par.a"), 503);
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    refusal(&out, "replace_unreadable", 1);
    h.s3.clear_faults();
    assert!(h.fences("par").is_empty());
    assert_eq!(h.records("par").len(), 1, "the attempt is kept");

    let v = h.replaced(&["par", "--child-gone", "par.a"]);
    assert_eq!(
        v["successor"]["id"],
        successor_on_stderr(&out).as_str(),
        "the same attempt finished: {v:#}"
    );
    assert_eq!(h.logged_gone(&v), Some(json!(["par.a"])));
}

#[test]
fn a_replace_killed_after_its_seal_still_reports_the_children_it_was_told_of() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &[]);
    h.lose("par.a");
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "par", "--child-gone", "par.a"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert_eq!(h.fences("par").len(), 1);

    let v = h.replaced(&["par"]);
    assert_eq!(v["resumed"], true, "{v:#}");
    assert_eq!(v["children_gone"], json!(["par.a"]), "{v:#}");
    assert_eq!(h.logged_gone(&v), Some(json!(["par.a"])));
}

#[test]
fn a_childs_own_missing_child_needs_child_gone_too() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par",
            "--with-data",
            &json!({"tasks": [{"name": "mid", "template": "parent.md"}]}).to_string(),
        ],
    );
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par.mid",
            "--with-data",
            &json!({"tasks": [{"name": "leaf"}]}).to_string(),
        ],
    );
    h.ok(2, &h.w1, &["cancel", "par.mid"]);
    h.lose("par.mid.leaf");
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.mid.leaf"], "{v:#}");
    let v = h.replaced(&["par", "--child-gone", "par.mid.leaf"]);
    assert_eq!(v["children_gone"], json!(["par.mid.leaf"]), "{v:#}");
}

/// Start `par.x` below `par` in the first workspace, from `host`. With
/// `uploads` false the bucket refuses its log, and `host` runs it anyway.
fn start_x(h: &Hosts, host: u8, uploads: bool) {
    let key = Hosts::log_key(&h.p(), "par.x");
    if !uploads {
        h.s3.fail("PUT", &key, 403);
    }
    let out = h.run(
        host,
        &h.w1,
        &[
            "init",
            "par.x",
            "--parent",
            "par",
            "--template",
            h.template.to_str().unwrap(),
        ],
    );
    h.s3.clear_faults();
    // 3 says the bucket is owed a push.
    let want = if uploads { 0 } else { 3 };
    assert_eq!(out.status.code(), Some(want), "{}", text(&out));
    assert_eq!(h.s3.object(&key).is_some(), uploads);
    assert!(h.sessions(host).join("par.x").exists(), "{host} runs it");
}

#[test]
fn a_missing_child_refuses_though_its_name_was_registered_again() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    // Host 2 starts par.x, can't upload it, and goes on running it.
    start_x(&h, 2, false);

    // Nothing host 1 can see holds the name, so it gives it out again.
    start_x(&h, 1, true);
    let registered: Vec<String> = h
        .lines(&Hosts::log_key(&h.p(), "par"))
        .iter()
        .filter(|e| e["type"] == "child_registered")
        .map(|e| e["payload"]["session_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(registered.len(), 2, "{registered:?}");

    // While the second one runs, the flag can't speak for the name.
    let v = refusal(
        &h.replace(&["par", "--child-gone", "par.x"]),
        "replace_child_not_missing",
        2,
    );
    assert_eq!(
        refused_children(&v),
        [("par.x".to_string(), "running".to_string())],
        "{v:#}"
    );

    // The second one finishes. The first is still running on host 2.
    h.advance(1, "par.x");
    h.advance(1, "par.x");
    let before = h.bucket();
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.x"], "{v:#}");
    let detail = v["error"]["ties"][0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("2 session ids") && detail.contains(&registered[0]),
        "{detail}"
    );
    assert!(!detail.contains(&registered[1]), "{detail}");
    assert_eq!(h.bucket(), before, "nothing was written");

    let v = h.replaced(&["par", "--child-gone", "par.x"]);
    assert_eq!(v["children_gone"], json!(["par.x"]), "{v:#}");
    assert_eq!(h.logged_gone(&v), Some(json!(["par.x"])));
}

#[test]
fn child_gone_covers_every_missing_session_of_a_name() {
    let h = Hosts::new();
    parent_on_host_2(&h);
    start_x(&h, 2, false);
    start_x(&h, 1, true);
    let held = h.lose("par.x");

    // One tie for the name, however many of its sessions are missing.
    let v = refusal(&h.replace(&["par"]), "replace_not_alone", 2);
    let ties = v["error"]["ties"].as_array().unwrap();
    let detail = ties
        .iter()
        .find(|t| t["kind"] == "child_missing")
        .and_then(|t| t["detail"].as_str())
        .unwrap_or_else(|| panic!("{v:#}"));
    assert!(detail.contains("2 session ids"), "{detail}");
    assert_eq!(missing_ties(&v), ["par.x"], "{v:#}");
    // Host 1 still holds the second one, so drop it there too.
    std::fs::remove_dir_all(h.sessions(1).join("par.x")).unwrap();

    // Either of them reaching the bucket before the seal refuses.
    let (child, pause) = h.held_at_seal(&["par", "--child-gone", "par.x"]);
    for (key, bytes) in &held {
        h.s3.put(key, bytes);
    }
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    let v = refusal(&out, "replace_child_not_missing", 2);
    assert_eq!(v["error"]["stage"], "sealing", "{v:#}");
    assert!(h.fences("par").is_empty());

    h.lose("par.x");
    let v = h.replaced(&["par", "--child-gone", "par.x"]);
    assert_eq!(v["children_gone"], json!(["par.x"]), "named once: {v:#}");
}

#[test]
fn an_imported_parents_children_are_looked_for_where_it_came_from() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &[]);
    let w1 = h.w1.to_str().unwrap().to_string();
    let import = ["session", "import", "par", "--from", &w1];
    h.ok(1, &h.w2, &[&import[..], &["--trust-template"]].concat());

    // par.a runs on host 2, under the workspace the parent was moved from.
    let replace = |args: &[&str]| h.replace_in(1, &h.w2, args);
    let v = refusal(&replace(&["par"]), "replace_not_alone", 2);
    let ties = child_ties(&v);
    assert_eq!(ties.len(), 1, "{v:#}");
    assert_eq!(ties[0].0, "par.a");
    assert!(missing_ties(&v).is_empty(), "{v:#}");
    let v = refusal(
        &replace(&["par", "--child-gone", "par.a"]),
        "replace_child_not_missing",
        2,
    );
    assert_eq!(
        refused_children(&v),
        [("par.a".to_string(), "running".to_string())],
        "{v:#}"
    );

    // Gone from there too, the refusal says where it looked.
    h.lose("par.a");
    let v = refusal(&replace(&["par"]), "replace_not_alone", 2);
    assert_eq!(missing_ties(&v), ["par.a"], "{v:#}");
    let detail = v["error"]["ties"][0]["detail"].as_str().unwrap();
    for prefix in [h.p(), prefix_of(&h.w2)] {
        assert!(detail.contains(&prefix), "{prefix}: {detail}");
    }
    let out = replace(&["par", "--child-gone", "par.a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn a_kept_attempt_told_of_a_child_that_then_finished_doesnt_hold_the_name() {
    let h = Hosts::without_floor();
    batch_on_host_2(&h, &["a"], &[]);
    let held = h.lose("par.a");
    let out = h.replace(&["par", "--as", "new", "--child-gone", "par.a"]);
    refusal(&out, "replace_floor_unmet", 2);
    let first = successor_on_stderr(&out);
    assert_eq!(h.records("par").len(), 1, "the attempt is kept");
    let claim = format!("{}/new/replace-target.json", h.p());
    assert!(h.s3.object(&claim).is_some(), "it holds the name");

    // Host 2 uploads the child after all, and it finishes.
    for (key, bytes) in &held {
        h.s3.put(key, bytes);
    }
    h.advance(2, "par.a");
    h.advance(2, "par.a");
    h.floor_in_effect(FLOOR_KEY);
    let before = h.bucket();
    let with_flag = ["par", "--as", "new", "--child-gone", "par.a"];
    refusal(&h.replace(&with_flag), "replace_child_not_missing", 2);
    assert_eq!(h.bucket(), before, "a refusal leaves the attempt alone");

    let v = h.replaced(&["par", "--as", "new"]);
    assert_ne!(v["successor"]["id"], first.as_str(), "{v:#}");
    assert_eq!(v["successor"]["name"], "new", "{v:#}");
    assert_eq!(v["swept"], 1, "{v:#}");
    assert!(v.get("children_gone").is_none(), "{v:#}");
    assert_eq!(h.logged_gone(&v), None, "the built log wasn't reused");
    assert!(h.records("par").is_empty());
    assert!(h.s3.object(&claim).is_none(), "the claim was left");
}

#[test]
fn the_printed_next_command_keeps_every_option() {
    for failing in ["floor", "seal"] {
        let h = Hosts::without_floor();
        batch_on_host_2(&h, &["a"], &[]);
        h.lose("par.a");
        let dir = h.root.join("a dir's $HOME");
        std::fs::create_dir_all(&dir).unwrap();
        let template = h.template.to_str().unwrap();
        let args = [
            "par",
            "--as",
            "new",
            "--restart",
            "--template",
            template,
            "--child-gone",
            "par.a",
            "--expect-state",
            "plan",
            "--execution-dir",
            dir.to_str().unwrap(),
            "--wait",
            "3",
        ];
        let log = Hosts::log_key(&h.p(), "par");
        let out = if failing == "floor" {
            h.replace(&args)
        } else {
            h.floor_in_effect(FLOOR_KEY);
            h.s3.fail("PUT", &log, 503);
            h.replace(&args)
        };
        h.s3.clear_faults();
        let v: Value = parse(&out);
        assert_ne!(out.status.code(), Some(0), "{failing}: {v:#}");
        assert_eq!(v["error"]["sealed"], false, "{failing}: {v:#}");
        let next = v["error"]["next"]
            .as_str()
            .unwrap_or_else(|| panic!("{failing}: {v:#}"));

        // A shell reads the command back into the same words.
        let words = std::process::Command::new("sh")
            .args(["-c", &format!("printf '%s\\n' {next}")])
            .output()
            .unwrap();
        let words = String::from_utf8(words.stdout).unwrap();
        let words: Vec<&str> = words.lines().collect();
        assert_eq!(words[..3], ["koto", "session", "replace"], "{next}");
        h.floor_in_effect(FLOOR_KEY);
        let v = h.json(1, &h.w1, &words[1..]);
        assert_eq!(
            v["successor"]["id"],
            successor_on_stderr(&out).as_str(),
            "{failing}: the same attempt finished: {v:#}"
        );
        assert_eq!(v["successor"]["name"], "new", "{failing}: {v:#}");
        assert_eq!(v["restart"], true, "{failing}: {v:#}");
        assert_eq!(v["children_gone"], json!(["par.a"]), "{failing}: {v:#}");
        let header = h.header_at(&Hosts::log_key(&h.p(), "new"));
        assert_eq!(header["execution_dir"], dir.to_str().unwrap(), "{failing}");
    }
}

// ---- a successor's name held by another session ----

/// Every file under `dir` but koto's lock files, as (relative path, bytes),
/// sorted.
fn files_under(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_none_or(|e| e != "lock") {
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Start a session `name` this host holds and the bucket doesn't: its
/// upload is refused, so it's still owed. Returns its files.
fn local_only(h: &Hosts, name: &str) -> Vec<(String, Vec<u8>)> {
    let key = Hosts::log_key(&h.p(), name);
    h.s3.fail("PUT", &key, 403);
    let out = h.run(
        1,
        &h.w1,
        &["init", name, "--template", h.template.to_str().unwrap()],
    );
    h.s3.clear_faults();
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(h.s3.object(&key).is_none());
    files_under(&h.sessions(1).join(name))
}

/// Make this host's `name` another session's: one started here under the
/// local backend, which the bucket never sees. Whatever held the name here is
/// dropped. Returns the stranger's files.
fn take_here(h: &Hosts, name: &str) -> Vec<(String, Vec<u8>)> {
    let dir = h.sessions(1).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    let theirs = h.root.join("theirs.txt");
    std::fs::write(&theirs, "theirs").unwrap();
    for args in [
        &["init", name, "--template", h.template.to_str().unwrap()][..],
        &[
            "context",
            "add",
            name,
            "notes/a",
            "--from-file",
            theirs.to_str().unwrap(),
        ][..],
    ] {
        let out = h
            .cmd(1, &h.w1)
            .args(args)
            .env("KOTO_SESSION_BACKEND", "local")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    }
    files_under(&dir)
}

/// The log of a session `name` that is neither the source nor a successor.
fn stranger_log(h: &Hosts, name: &str) -> Vec<u8> {
    let mut lines = h.lines(&Hosts::log_key(&h.p(), "n"));
    lines.truncate(2);
    lines[0]["workflow"] = json!(name);
    lines[0]["session_id"] = json!("5c0a7f5e-0000-4000-8000-00000000beef");
    lines
        .iter()
        .map(|l| format!("{l}\n"))
        .collect::<String>()
        .into_bytes()
}

/// Run a replace on host 1 that stops at `point`, do `then`, let it go on.
fn while_paused(
    h: &Hosts,
    point: &str,
    args: &[&str],
    then: impl FnOnce(),
) -> std::process::Output {
    let pause = h.root.join(format!("{point}.pause"));
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace"])
        .args(args)
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("{point}:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    then();
    std::fs::remove_file(&pause).unwrap();
    child.wait_with_output().unwrap()
}

/// `replace_name_taken` with nothing sealed and nothing of the attempt left.
fn assert_taken_before_the_seal(h: &Hosts, out: &std::process::Output) {
    let v = refusal(out, "replace_name_taken", 2);
    assert_ne!(v["error"]["sealed"], true, "{v:#}");
    assert!(h.fences("n").is_empty(), "{:#?}", h.fences("n"));
    assert!(h.records("n").is_empty(), "{:?}", h.records("n"));
    assert!(h
        .s3
        .object(&format!("{}/new/replace-target.json", h.p()))
        .is_none());
}

#[test]
fn an_as_name_only_this_host_holds_refuses_and_is_left_as_it_is() {
    let h = Hosts::new();
    h.source();
    let theirs = local_only(&h, "new");
    let before = h.bucket();
    let out = h.replace(&["n", "--as", "new"]);
    assert_taken_before_the_seal(&h, &out);
    assert_eq!(files_under(&h.sessions(1).join("new")), theirs);
    assert_eq!(h.bucket(), before, "something was written");

    // The source is as it was, and is replaced under a free name.
    let v = h.replaced(&["n", "--as", "other"]);
    assert_eq!(v["replaced"], true, "{v:#}");
    assert_eq!(h.get(1, "other", "notes/a"), "alpha");
}

#[test]
fn a_name_taken_here_before_the_seal_refuses_and_the_attempt_is_removed() {
    for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
        let h = Hosts::new();
        h.source();
        let before = h.bucket();
        let mut theirs = Vec::new();
        let out = while_paused(&h, "seal", args, || theirs = take_here(&h, target));
        assert_taken_before_the_seal(&h, &out);
        assert_eq!(files_under(&h.sessions(1).join(target)), theirs, "{target}");
        let mut after = h.bucket();
        // The name index keeps `new`'s entry for this workspace: it may be
        // the other session's by now.
        after.retain(|(k, _)| !(k.starts_with("koto-names/") && k.contains("/new/")));
        assert_eq!(after, before, "{target}");
    }
}

/// The refusal once the source is sealed: the session holding the name here
/// is untouched, and the attempt is still there to finish.
fn assert_taken_after_the_seal(
    h: &Hosts,
    out: &std::process::Output,
    target: &str,
    theirs: &[(String, Vec<u8>)],
) {
    let v = refusal(out, "replace_name_taken", 2);
    assert_eq!(v["error"]["sealed"], true, "{v:#}");
    let said = text(out);
    assert!(
        said.contains(&format!("koto session cleanup {target}")),
        "{said}"
    );
    assert_eq!(files_under(&h.sessions(1).join(target)), theirs);
    assert_eq!(h.fences("n").len(), 1);
    assert_eq!(h.records("n").len(), 1, "{:?}", h.records("n"));
}

#[test]
fn a_name_taken_here_after_the_seal_keeps_both_sessions_and_a_rerun_finishes() {
    // Taken between a kill and the re-run, and taken while the first run is
    // about to put the successor in place on this host.
    for killed in [true, false] {
        for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
            let h = Hosts::new();
            h.source();
            let mut theirs = Vec::new();
            let out = if killed {
                let out = h
                    .cmd(1, &h.w1)
                    .args(["session", "replace"])
                    .args(args)
                    .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(86), "{}", text(&out));
                theirs = take_here(&h, target);
                h.replace(args)
            } else {
                while_paused(&h, "mirror", args, || theirs = take_here(&h, target))
            };
            assert_taken_after_the_seal(&h, &out, target, &theirs);

            // Again, with the name still taken: the same refusal.
            let out = h.replace(args);
            assert_taken_after_the_seal(&h, &out, target, &theirs);

            // The advice frees the name on this machine and leaves the
            // successor in the bucket, and the re-run finishes.
            let sid = h.fences("n")[0]["payload"]["by_session_id"].clone();
            let before = h.bucket();
            h.ok(1, &h.w1, &["session", "cleanup", target]);
            assert_eq!(h.bucket(), before, "{target}");
            let v = h.replaced(args);
            assert_eq!(v["resumed"], true, "{target}: {v:#}");
            assert_eq!(v["successor"]["id"], sid, "{target}: {v:#}");
            assert_eq!(h.get(1, target, "notes/a"), "alpha", "{target}");
            assert_eq!(h.state(1, target), "middle", "{target}");
            assert!(h.records("n").is_empty(), "{:?}", h.records("n"));
            h.advance(1, target);
        }
    }
}

#[test]
fn a_session_taking_the_as_name_in_the_bucket_keeps_every_object_it_has() {
    // Its log and a key are there before the successor's log; then only the
    // key, its log still to come. The key is the size of the successor's own.
    for with_log in [true, false] {
        let h = Hosts::new();
        h.source();
        let p = h.p();
        let log = Hosts::log_key(&p, "new");
        let key = format!("{p}/new/ctx/notes/a");
        let theirs = stranger_log(&h, "new");
        let out = while_paused(&h, "placing", &["n", "--as", "new"], || {
            h.s3.put(&key, b"omega");
            if with_log {
                h.s3.put(&log, &theirs);
            }
        });
        assert_taken_before_the_seal(&h, &out);
        let mut held = h.s3.keys_under(&format!("{p}/new/"));
        held.sort();
        let expected = if with_log {
            vec![key.clone(), log.clone()]
        } else {
            vec![key.clone()]
        };
        assert_eq!(held, expected, "with_log {with_log}");
        assert_eq!(h.s3.object(&key).unwrap(), b"omega");
        if with_log {
            assert_eq!(h.s3.object(&log).unwrap(), theirs);
        }
        // The same from the start, with the name already held.
        let before = h.bucket();
        let out = h.replace(&["n", "--as", "new"]);
        assert_taken_before_the_seal(&h, &out);
        assert_eq!(h.bucket(), before, "with_log {with_log}");
    }
}

#[test]
fn an_as_name_is_free_again_once_its_session_is_cleaned_up() {
    let h = Hosts::new();
    h.source();
    h.init("new");
    h.add("new", "notes/a", "theirs");
    let out = h.replace(&["n", "--as", "new"]);
    assert_taken_before_the_seal(&h, &out);
    h.ok(1, &h.w1, &["session", "cleanup", "new"]);
    let v = h.replaced(&["n", "--as", "new"]);
    assert_eq!(v["replaced"], true, "{v:#}");
    assert_eq!(h.get(1, "new", "notes/a"), "alpha");
}

#[test]
fn the_successors_log_is_placed_before_any_of_its_parts() {
    for args in [&["n"][..], &["n", "--as", "new"][..]] {
        let h = Hosts::new();
        h.source();
        h.s3.clear_requests();
        let v = h.replaced(args);
        let place = format!(
            "{}/{}/",
            v["successor"]["place"]["prefix"].as_str().unwrap(),
            v["successor"]["place"]["name"].as_str().unwrap()
        );
        let puts: Vec<_> =
            h.s3.requests()
                .into_iter()
                .filter(|r| {
                    r.method == "PUT"
                        && r.key.starts_with(&place)
                        && !r.key.ends_with("replace-target.json")
                })
                .collect();
        assert!(puts[0].key.ends_with(".state.jsonl"), "{puts:#?}");
        assert_eq!(puts[0].if_none_match.as_deref(), Some("*"), "{puts:#?}");
        assert!(puts.len() > 1, "{puts:#?}");
    }
}

#[test]
fn a_replace_whose_source_still_owes_the_bucket_writes_keeps_them_here() {
    let h = Hosts::new();
    h.source();
    let log = Hosts::log_key(&h.p(), "n");
    h.s3.fail("PUT", &log, 403);
    let go = r#"{"go":"yes"}"#;
    let out = h.run(1, &h.w1, &["next", "n", "--no-cleanup", "--with-data", go]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let here = h.sessions(1).join("n/koto-n.state.jsonl");
    let kept = std::fs::read(&here).unwrap();
    let out = h.replace(&["n"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert_eq!(std::fs::read(&here).unwrap(), kept);
    assert!(h.fences("n").is_empty());

    // Once the bucket takes them, the successor carries them.
    h.s3.clear_faults();
    h.replaced(&["n"]);
    assert_eq!(h.state(1, "n"), "done");
}

/// The advice koto gives for a taken name is to clean it up. While a sealed
/// attempt waits for its re-run, that must not delete what it finishes from.
#[test]
fn a_cleanup_leaves_an_unfinished_replace_in_the_bucket() {
    for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
        for cleaned in ["n", "new"] {
            let h = Hosts::new();
            h.source();
            let out = h
                .cmd(1, &h.w1)
                .args(["session", "replace"])
                .args(args)
                .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(86), "{}", text(&out));
            let before = h.bucket();
            let out = h.run(1, &h.w1, &["session", "cleanup", cleaned]);
            let said = text(&out);
            assert_eq!(h.bucket(), before, "cleanup {cleaned}: {said}");
            if cleaned == "n" || target == "new" {
                assert!(said.contains("hasn't finished"), "{cleaned}: {said}");
            }
            let v = h.replaced(args);
            assert_eq!(v["resumed"], true, "{v:#}");
            assert_eq!(h.state(1, target), "middle");

            // Finished, the source and its successor can both be removed.
            h.ok(1, &h.w1, &["session", "cleanup", target, "--force"]);
            let place = format!(
                "{}/{target}/",
                v["successor"]["place"]["prefix"].as_str().unwrap()
            );
            assert_eq!(h.s3.keys_under(&place), Vec::<String>::new());
        }
    }
}

#[test]
fn a_moved_aside_parents_children_are_found_under_their_present_names() {
    let h = Hosts::new();
    batch_on_host_2(&h, &["a"], &["a"]);
    let finalize = json!({"tasks": [{"name": "a"}], "finalize": "yes"}).to_string();
    h.ok(
        2,
        &h.w1,
        &["next", "par", "--no-cleanup", "--with-data", &finalize],
    );
    // Pinned, so the next run of the same name moves it aside, its child
    // with it. Its log still registers `par.a`.
    h.ok(2, &h.w1, &["session", "pin", "par", "--reason", "keep"]);
    let parent = h.root.join("parent.md");
    let v = h.json(
        2,
        &h.w1,
        &[
            "init",
            "par",
            "--template",
            parent.to_str().unwrap(),
            "--attach-live",
            "--replace-terminal",
        ],
    );
    assert_eq!(v["moved_to"], "par_r1", "{v:#}");
    let p = h.p();
    assert!(h.s3.object(&Hosts::log_key(&p, "par.a")).is_none());
    assert!(h.s3.object(&Hosts::log_key(&p, "par_r1.a")).is_some());

    // The new run starts a child at the name the moved parent registered.
    h.ok(
        2,
        &h.w1,
        &[
            "next",
            "par",
            "--with-data",
            &json!({"tasks": [{"name": "a"}]}).to_string(),
        ],
    );
    assert!(h.s3.object(&Hosts::log_key(&p, "par.a")).is_some());

    // Taken back out of its end on host 2, the moved child runs again, and
    // host 1 has no copy of it.
    h.ok(2, &h.w1, &["rewind", "par_r1.a"]);
    h.ok(1, &h.w1, &["status", "par_r1"]);
    assert!(!h.sessions(1).join("par_r1.a").exists());
    let v = refusal(&h.replace(&["par_r1"]), "replace_not_alone", 2);
    let ties = child_ties(&v);
    assert_eq!(ties.len(), 1, "only the moved parent's own child: {v:#}");
    assert_eq!(ties[0].0, "par_r1.a");
    assert!(ties[0].1.contains("'middle'"), "{v:#}");

    // Finished again, it's no tie, though the new run's child still runs.
    h.advance(2, "par_r1.a");
    h.replaced(&["par_r1"]);
}

/// The successor's log is up and another session's file is there too. The
/// run that can't take its log back leaves the file, and says what to do.
#[test]
fn a_successors_log_that_cant_be_deleted_doesnt_cost_another_session_its_files() {
    let h = Hosts::new();
    h.source();
    let p = h.p();
    let log = Hosts::log_key(&p, "new");
    let key = format!("{p}/new/ctx/notes/a");
    let args = ["n", "--as", "new"];
    let out = while_paused(&h, "placing", &args, || {
        h.s3.put(&key, b"omega");
        h.s3.fail("DELETE", &log, 403);
    });
    assert_eq!(h.s3.object(&key).as_deref(), Some(&b"omega"[..]));
    let v = refusal(&out, "replace_name_taken", 2);
    assert_ne!(v["error"]["sealed"], true, "{v:#}");
    assert!(h.fences("n").is_empty());
    let said = text(&out);
    assert!(said.contains("run the same replace again"), "{said}");
    // koto's own log is still there, so the record that finds it is too.
    assert!(h.s3.object(&log).is_some());
    assert_eq!(h.records("n").len(), 1);

    // The same command takes the log back once the bucket lets it.
    h.s3.clear_faults();
    let out = h.replace(&args);
    assert_taken_before_the_seal(&h, &out);
    assert_eq!(h.s3.keys_under(&format!("{p}/new/")), vec![key.clone()]);
    assert_eq!(h.s3.object(&key).unwrap(), b"omega");
}

/// A run that stopped before it knew whose files are at the place: the next
/// one looks again, whether it takes the attempt up or sweeps it.
#[test]
fn a_rerun_still_checks_whose_files_are_at_the_successors_place() {
    for moved_on in [false, true] {
        let h = Hosts::new();
        h.source();
        let place = format!("{}/new/", h.p());
        // The size of the successor's own copy of the key.
        let key = format!("{place}ctx/notes/a");
        let args = ["n", "--as", "new"];
        let out = while_paused(&h, "placing", &args, || {
            h.s3.put(&key, b"omega");
            h.s3.fail("LIST", &place, 403);
        });
        refusal(&out, "replace_unreadable", 3);
        assert_eq!(h.records("n").len(), 1);
        h.s3.clear_faults();
        if moved_on {
            h.advance(1, "n");
        }
        let out = h.replace(&args);
        assert_eq!(
            h.s3.object(&key).as_deref(),
            Some(&b"omega"[..]),
            "moved_on {moved_on}: {}",
            text(&out)
        );
        assert_taken_before_the_seal(&h, &out);
        assert_eq!(h.s3.keys_under(&place), vec![key], "moved_on {moved_on}");
    }
}

/// An attempt that can't all be deleted keeps its record, the one thing that
/// leads the next sweep to what is left.
#[test]
fn a_sweep_that_cant_delete_everything_is_finished_by_the_next_one() {
    for (method, rel) in [
        ("DELETE", "ctx/notes/a"),
        ("LIST", ""),
        ("DELETE", "replace-target.json"),
    ] {
        let h = Hosts::new();
        h.source();
        let place = format!("{}/new/", h.p());
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace", "n", "--as", "new"])
            .env("KOTO_TEST_REPLACE_FAULT", "after-pending")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{}", text(&out));
        assert!(h.s3.keys_under(&place).len() > 2, "{}", text(&out));
        h.advance(1, "n");
        // Refused after the sweep and before anything is written.
        let sweep = ["n", "--expect-state", "nowhere"];
        h.s3.fail(method, &format!("{place}{rel}"), 403);
        refusal(&h.replace(&sweep), "stale_state", 2);
        assert_eq!(h.records("n").len(), 1, "{method} {rel}");
        h.s3.clear_faults();
        refusal(&h.replace(&sweep), "stale_state", 2);
        assert!(h.records("n").is_empty(), "{method} {rel}");
        assert_eq!(
            h.s3.keys_under(&place),
            Vec::<String>::new(),
            "{method} {rel}"
        );
        h.replaced(&["n", "--as", "new"]);
    }
}

/// Take a replace to where it has put back a session it found at `target` on
/// this host, then undo that last swap: what a run killed between the two
/// leaves. Returns that session's files, the directory its only copy is in
/// and the successor's id.
fn stopped_between_the_swaps(
    h: &Hosts,
    args: &[&str],
    target: &str,
) -> (Vec<(String, Vec<u8>)>, PathBuf, String) {
    let mut theirs = Vec::new();
    let out = while_paused(h, "mirror", args, || theirs = take_here(h, target));
    assert_taken_after_the_seal(h, &out, target, &theirs);
    let sid = h.fences("n")[0]["payload"]["by_session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let staged = h.sessions(1).join(format!(".replace-n-{sid}/{target}"));
    let here = h.sessions(1).join(target);
    let aside = h.root.join("aside");
    std::fs::rename(&here, &aside).unwrap();
    std::fs::rename(&staged, &here).unwrap();
    std::fs::rename(&aside, &staged).unwrap();
    (theirs, staged, sid)
}

#[test]
fn a_session_left_in_staging_by_a_stopped_swap_is_put_back() {
    for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
        let h = Hosts::new();
        h.source();
        let (theirs, _, sid) = stopped_between_the_swaps(&h, args, target);
        let out = h.replace(args);
        assert_taken_after_the_seal(&h, &out, target, &theirs);
        h.ok(1, &h.w1, &["session", "cleanup", target]);
        let v = h.replaced(args);
        assert_eq!(v["successor"]["id"], sid.as_str(), "{target}: {v:#}");
        assert_eq!(h.get(1, target, "notes/a"), "alpha", "{target}");
    }
}

/// The successor has been worked on since, so neither copy is moved until a
/// person has moved the other session out.
#[test]
fn a_session_left_in_staging_stays_there_once_the_successor_is_in_use() {
    for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
        let h = Hosts::new();
        h.source();
        let (theirs, staged, _) = stopped_between_the_swaps(&h, args, target);
        h.advance(1, target);
        let here = files_under(&h.sessions(1).join(target));
        for _ in 0..2 {
            let out = h.replace(args);
            let v = refusal(&out, "replace_name_taken", 2);
            assert_eq!(v["error"]["sealed"], true, "{v:#}");
            let said = text(&out);
            assert!(said.contains(staged.to_str().unwrap()), "{said}");
            let next = format!("koto session replace {}", args.join(" "));
            assert_eq!(v["error"]["next"], next.as_str(), "{v:#}");
            assert_eq!(files_under(&staged), theirs, "{target}");
            assert_eq!(files_under(&h.sessions(1).join(target)), here, "{target}");
        }
        std::fs::rename(&staged, h.root.join("saved")).unwrap();
        let out = h.replace(args);
        assert!(!text(&out).contains("stopped while it was swapping"));
        assert_eq!(h.state(1, target), "done", "{target}");
    }
}

/// A run stopped after this host took the successor, before its record went:
/// the next run finishes without fetching the successor again, so what this
/// host wrote to it and still owes the bucket stays.
#[test]
fn a_rerun_after_the_swap_keeps_what_this_host_still_owes_the_bucket() {
    for (args, target) in [(&["n", "--as", "new"][..], "new"), (&["n"][..], "n")] {
        let h = Hosts::new();
        h.source();
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace"])
            .args(args)
            .env("KOTO_TEST_REPLACE_FAULT", "after-mirror")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{target}: {}", text(&out));
        assert_eq!(h.records("n").len(), 1, "{target}");
        h.s3.fail_writes(403);
        let owed = h
            .cmd(1, &h.w1)
            .args(["context", "add", target, "owed"])
            .write_stdin("kept")
            .output()
            .unwrap();
        let here = files_under(&h.sessions(1).join(target));
        assert!(
            here.iter().any(|(_, b)| b == b"kept"),
            "{target}: {}\n{here:?}",
            text(&owed)
        );
        h.s3.clear_faults();
        let v = h.replaced(args);
        assert_eq!(v["resumed"], true, "{target}: {v:#}");
        assert!(h.records("n").is_empty(), "{target}");
        // The log is the one this host had. A command naming the successor
        // may have pushed the owed write by now, which is the same outcome.
        let log = |files: &[(String, Vec<u8>)]| {
            let name = format!("koto-{target}.state.jsonl");
            files
                .iter()
                .find(|(p, _)| *p == name)
                .map(|(_, b)| b.clone())
        };
        assert_eq!(
            log(&files_under(&h.sessions(1).join(target))),
            log(&here),
            "{target}"
        );
        assert_eq!(h.get(1, target, "owed"), "kept", "{target}");
        let flushed = h.run(1, &h.w1, &["session", "flush", target]);
        assert_eq!(
            flushed.status.code(),
            Some(0),
            "{target}: {}",
            text(&flushed)
        );
        let place = v["successor"]["place"]["prefix"].as_str().unwrap();
        let up = h.s3.object(&format!("{place}/{target}/ctx/owed"));
        assert_eq!(
            up.as_deref(),
            Some(&b"kept"[..]),
            "{target}: {:?}",
            h.s3.keys()
        );
    }
}

/// No part goes up until the record says the place was free, and the next
/// run finishes the attempt.
#[test]
fn no_part_is_placed_before_the_record_says_the_place_was_free() {
    let h = Hosts::new();
    h.source();
    let args = ["n", "--as", "new"];
    let out = while_paused(&h, "placing", &args, || {
        h.s3.fail("PUT", &h.records("n")[0], 403);
    });
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let mut held = h.s3.keys_under(&format!("{}/new/", h.p()));
    held.retain(|k| !k.ends_with("replace-target.json"));
    assert_eq!(held, vec![Hosts::log_key(&h.p(), "new")]);
    assert!(h.fences("n").is_empty());
    h.s3.clear_faults();
    let v = h.replaced(&args);
    assert_eq!(v["replaced"], true, "{v:#}");
    assert_eq!(h.get(1, "new", "notes/a"), "alpha");
}

/// What a cleanup leaves in the bucket holds the name too, and the refusal
/// says what it is.
#[test]
fn an_as_name_with_a_moved_sessions_marker_or_a_back_reference_says_so() {
    for (left, why) in [
        ("migrated.json", "moved to another workspace"),
        (
            "ctx/koto/continued-by/0123456789abcdef/later",
            "another session continues",
        ),
    ] {
        let h = Hosts::new();
        h.source();
        h.s3.put(&format!("{}/new/{left}", h.p()), b"{}");
        let before = h.bucket();
        let out = h.replace(&["n", "--as", "new"]);
        assert_taken_before_the_seal(&h, &out);
        let said = text(&out);
        assert!(said.contains(why), "{left}: {said}");
        assert!(!said.contains("no log yet"), "{left}: {said}");
        assert_eq!(h.bucket(), before, "{left}");
    }
}

/// A re-run after the swap whose record DELETE fails keeps the staging
/// directory and its copy of the record, so the next run still finds the
/// record, even after a kept name, and deletes it.
#[test]
fn a_record_the_rerun_cant_delete_is_deleted_by_the_next_run() {
    for (args, target) in [(&["n"][..], "n"), (&["n", "--as", "new"][..], "new")] {
        let h = Hosts::new();
        h.source();
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace"])
            .args(args)
            .env("KOTO_TEST_REPLACE_FAULT", "after-mirror")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{target}: {}", text(&out));
        let records = h.records("n");
        assert_eq!(records.len(), 1, "{target}");
        // Two requests: rust-s3 retries a failed one once.
        h.s3.fail_times("DELETE", &records[0], 403, 2);
        let v = h.replaced(args);
        assert_eq!(v["resumed"], true, "{target}: {v:#}");
        assert_eq!(h.records("n"), records, "{target}");
        h.s3.clear_faults();
        let v = h.replaced(args);
        assert_eq!(v["resumed"], true, "{target}: {v:#}");
        assert!(h.records("n").is_empty(), "{target}");
        let claim = format!("{}/{target}/replace-target.json", h.p());
        assert!(h.s3.object(&claim).is_none(), "{target}");
        assert_eq!(h.state(1, target), "middle", "{target}");
    }
}

/// A run that asks for another successor than an earlier unfinished attempt
/// made is refused, before and after the swap, and never reported as that
/// attempt's result.
#[test]
fn a_rerun_asking_for_another_name_doesnt_finish_an_earlier_attempt() {
    for fault in ["after-seal", "after-mirror"] {
        let h = Hosts::new();
        h.source();
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace", "n", "--as", "a"])
            .env("KOTO_TEST_REPLACE_FAULT", fault)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{fault}: {}", text(&out));
        let out = h.replace(&["n", "--as", "b"]);
        let v = refusal(&out, "replace_source_sealed", 2);
        assert_eq!(v["error"]["next"], "koto session replace n --as a", "{v:#}");
        assert_eq!(h.records("n").len(), 1, "{fault}");
        assert!(!h.sessions(1).join("b").exists(), "{fault}");
        let v = h.replaced(&["n", "--as", "a"]);
        assert_eq!(v["resumed"], true, "{fault}: {v:#}");
        assert_eq!(v["successor"]["name"], "a", "{fault}: {v:#}");
        assert!(h.records("n").is_empty(), "{fault}");
    }
}

/// A successor that kept its name is replaced again the same way: the next
/// successor takes the name at a place of its own.
#[test]
fn a_successor_that_kept_its_name_is_replaced_again_under_it() {
    let h = Hosts::new();
    h.source();
    let first = h.replaced(&["n"]);
    h.advance(1, "n");
    let second = h.replaced(&["n"]);
    let place = |v: &Value| {
        v["successor"]["place"]["prefix"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let id = second["successor"]["id"].as_str().unwrap();
    assert_eq!(place(&second), synthetic(id), "{second:#}");
    assert_ne!(place(&second), place(&first), "{second:#}");
    assert_eq!(
        second["source"]["id"], first["successor"]["id"],
        "{second:#}"
    );
    assert_eq!(h.state(1, "n"), "done");
}

/// A child on another host puts its decision copy into the source with no
/// log line, so neither the log's ETag nor the first read of the areas sees
/// one that lands while the source is being copied. The areas are listed
/// again right before the seal.
#[test]
fn a_decision_copy_that_lands_before_the_seal_refuses() {
    for (key, area) in [
        ("koto/children/p/kid/s-1/000000000001", "koto/children"),
        (
            "koto/children-start-complete/s-0",
            "koto/children-start-complete",
        ),
    ] {
        let h = Hosts::new();
        h.source();
        let object = format!("{}/n/ctx/{key}", h.p());
        let (child, pause) = h.held_at_seal(&["n"]);
        h.s3.put(&object, b"{}");
        std::fs::remove_file(&pause).unwrap();
        let out = child.wait_with_output().unwrap();
        let v = refusal(&out, "replace_not_alone", 2);
        assert_eq!(v["error"]["stage"], "sealing", "{v:#}");
        assert_eq!(v["error"]["sealed"], false, "{v:#}");
        let said = v.to_string();
        assert!(said.contains(&format!("\"area\":\"{area}\"")), "{v:#}");
        assert_eq!(said.matches("\"kind\":\"copies\"").count(), 1, "{v:#}");
        assert!(h.fences("n").is_empty());
        assert!(h.records("n").is_empty(), "the attempt is dropped");
        let sid = successor_on_stderr(&out);
        assert!(h.s3.keys_under(&format!("{}/", synthetic(&sid))).is_empty());
        assert!(h.s3.object(&object).is_some(), "the copy was taken");
    }
}

#[test]
fn areas_that_cant_be_listed_again_before_the_seal_keep_the_attempt() {
    let h = Hosts::new();
    h.source();
    let (child, pause) = h.held_at_seal(&["n"]);
    h.s3.fail("LIST", &format!("{}/n/ctx/koto/children", h.p()), 503);
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    let v = refusal(&out, "replace_unreadable", 1);
    assert_eq!(v["error"]["sealed"], false, "{v:#}");
    h.s3.clear_faults();
    assert!(h.fences("n").is_empty());
    assert_eq!(h.records("n").len(), 1, "the attempt is kept");

    let v = h.replaced(&["n"]);
    assert_eq!(
        v["successor"]["id"],
        successor_on_stderr(&out).as_str(),
        "the same attempt finished: {v:#}"
    );
}

// ---- names in the bucket that can't be file names here ----

/// Put `bytes` at `key`, and at the name a client shortens it to before it
/// asks, so a read of either finds them.
fn put_at_both(h: &Hosts, key: &str, bytes: &[u8]) {
    let mut short: Vec<&str> = Vec::new();
    for part in key.split('/') {
        if part == ".." {
            short.pop();
        } else {
            short.push(part);
        }
    }
    h.s3.put(key, bytes);
    h.s3.put(&short.join("/"), bytes);
}

/// The files under the test's directory whose bytes are `bytes`.
fn files_holding(h: &Hosts, bytes: &[u8]) -> Vec<PathBuf> {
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
    walk(&h.root, bytes, &mut out);
    out
}

/// Change the bucket's copy of `n`'s log line by line.
fn edit_source(h: &Hosts, change: impl Fn(&mut Value)) {
    let key = Hosts::log_key(&h.p(), "n");
    let mut out = String::new();
    for mut line in h.lines(&key) {
        change(&mut line);
        out += &format!("{line}\n");
    }
    h.s3.put(&key, out.as_bytes());
}

const PLANTED: &[u8] = b"bytes no file here may hold";

fn refused_unsealed(h: &Hosts, args: &[&str], object: &str) {
    // Host 2 has no copy of its own, so it reads the bucket's log.
    let out = h.replace_in(2, &h.w1, args);
    let said = text(&out);
    assert_eq!(out.status.code(), Some(3), "{object}: {said}");
    assert!(said.contains("'n'") && said.contains(object), "{said}");
    assert_eq!(files_holding(h, PLANTED), Vec::<PathBuf>::new(), "{object}");
    assert!(h.fences("n").is_empty(), "{object}: {said}");
}

#[test]
fn a_context_key_that_cant_be_a_file_name_refuses_before_the_seal() {
    for key in [
        "../../../../written",
        "/tmp/koto-test-never-written",
        "a//b",
    ] {
        let h = Hosts::new();
        h.source();
        edit_source(&h, |v| {
            if v["type"] == "context_added" && v["payload"]["key"] == "notes/a" {
                v["payload"]["key"] = json!(key);
            }
        });
        put_at_both(&h, &format!("{}/n/ctx/{key}", h.p()), PLANTED);
        refused_unsealed(&h, &["n"], key);
    }
}

#[test]
fn a_decision_record_that_cant_be_a_file_name_refuses_before_the_seal() {
    let h = Hosts::new();
    h.source();
    let object = "ctx/koto/decisions/../../../../../written";
    put_at_both(&h, &format!("{}/n/{object}", h.p()), PLANTED);
    refused_unsealed(&h, &["n"], object);
}

#[test]
fn a_recorded_session_id_that_cant_be_a_file_name_refuses_before_the_seal() {
    let bad = "../../../../written";
    let h = Hosts::new();
    h.source();
    edit_source(&h, |v| {
        if v.get("template_hash").is_some() {
            v["absorbed"] = json!([{"session_id": bad, "name": "x", "kind": "replaced"}]);
        }
    });
    refused_unsealed(&h, &["n"], bad);

    let h = Hosts::new();
    h.source();
    edit_source(&h, |v| {
        if v.get("template_hash").is_some() {
            v["session_id"] = json!(bad);
        }
    });
    refused_unsealed(&h, &["n", "--restart"], bad);
}

#[test]
fn an_attempt_record_naming_no_session_refuses_before_the_seal() {
    let h = Hosts::new();
    h.source();
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-record")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let key = h.records("n").remove(0);
    let mut rec: Value = serde_json::from_slice(&h.s3.object(&key).unwrap()).unwrap();
    rec["sid"] = json!("../../written");
    h.s3.put(&key, rec.to_string().as_bytes());
    refused_unsealed(&h, &["n"], "../../written");
}

#[test]
fn a_late_record_that_cant_be_a_file_name_refuses_and_a_rerun_finishes() {
    let h = Hosts::new();
    h.source();
    let object = "ctx/koto/decisions/../../../../../written";
    let late = format!("{}/n/{object}", h.p());
    let pause = h.root.join("seal.pause");
    let child = h
        .std_cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("seal:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&pause);
    put_at_both(&h, &late, PLANTED);
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();
    let said = text(&out);
    assert_eq!(out.status.code(), Some(3), "{said}");
    assert!(said.contains("'n'") && said.contains(object), "{said}");
    assert_eq!(files_holding(&h, PLANTED), Vec::<PathBuf>::new());
    h.s3.remove(&late);
    h.replaced(&["n"]);
    assert_eq!(h.state(1, "n"), "middle");
}

#[test]
fn a_rerun_that_fetches_the_successor_refuses_a_name_it_cant_use() {
    let hash_named = format!("{}.json", "a".repeat(64));
    let hash_capitals = format!("{}.json", "A".repeat(64));
    for object in [
        "ctx/../../../../written",
        "../../written",
        &hash_named,
        &hash_capitals,
        "KOTO-n.state.jsonl",
        "Ctx/note",
        "ctx/Koto/note",
    ] {
        rerun_refuses_object(object);
    }
}

#[test]
fn a_rerun_that_fetches_the_successor_refuses_a_name_koto_doesnt_upload() {
    for object in [
        "cloud-owed.json",
        "cloud-ctx-owed.json",
        "Cloud-Manifest.json",
        "runs/r1/status.json",
        "ctx/workflows/publish-location",
        "ctx/Workflows/Publish-Explicit",
        "something-else.json",
    ] {
        rerun_refuses_object(object);
    }
}

/// With `object` beside the successor in the bucket, a re-run that has to
/// fetch it names the object and writes nothing, and finishes once it's gone.
fn rerun_refuses_object(object: &str) {
    let h = Hosts::new();
    h.source();
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let sid = successor_on_stderr(&out);
    // This host's staged copy is gone, so the re-run fetches it.
    std::fs::remove_dir_all(h.sessions(1).join(format!(".replace-n-{sid}"))).unwrap();
    let key = format!("{}/n/{object}", synthetic(&sid));
    put_at_both(&h, &key, PLANTED);
    let out = h.replace(&["n"]);
    let said = text(&out);
    assert_eq!(out.status.code(), Some(3), "{object}: {said}");
    assert!(said.contains("'n'") && said.contains(object), "{said}");
    assert_eq!(
        files_holding(&h, PLANTED),
        Vec::<PathBuf>::new(),
        "{object}"
    );
    h.s3.remove(&key);
    h.replaced(&["n"]);
    assert_eq!(h.state(1, "n"), "middle", "{object}");
}

/// The manifest can name such a key with no object for it.
#[test]
fn a_rerun_that_fetches_the_successor_refuses_a_manifest_with_a_machines_key() {
    let h = Hosts::new();
    h.source();
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let sid = successor_on_stderr(&out);
    std::fs::remove_dir_all(h.sessions(1).join(format!(".replace-n-{sid}"))).unwrap();
    let key = format!("{}/n/ctx/manifest.json", synthetic(&sid));
    let own = h.s3.object(&key).unwrap();
    let mut manifest: Value = serde_json::from_slice(&own).unwrap();
    manifest["keys"]["workflows/publish-location"] =
        json!({"created_at": "2026-01-01T00:00:00Z", "size": 1, "hash": "h"});
    h.s3.put(&key, manifest.to_string().as_bytes());
    let out = h.replace(&["n"]);
    let said = text(&out);
    assert_eq!(out.status.code(), Some(3), "{said}");
    assert!(said.contains("'n'"), "{said}");
    assert!(said.contains("ctx/workflows/publish-location"), "{said}");
    h.s3.put(&key, &own);
    h.replaced(&["n"]);
    assert_eq!(h.state(1, "n"), "middle");
}

#[test]
fn a_recorded_template_in_a_session_folder_is_not_sent_as_the_successors() {
    let h = Hosts::new();
    h.source();
    let planted = String::from_utf8(PLANTED.to_vec()).unwrap();
    h.add("n", "notes/b", &planted);
    let path = h.sessions(1).join("n/ctx/notes/b");
    assert_eq!(std::fs::read(&path).unwrap(), PLANTED);
    let template = |h: &Hosts, place: &str| h.s3.object(&format!("{place}/n/template.json"));
    let own = template(&h, &h.p()).unwrap();
    edit_source(&h, |v| {
        if v["type"] == "workflow_initialized" {
            v["payload"]["template_path"] = json!(path);
        }
    });
    // The host's cache holds the template, so the replace itself goes on.
    let log = h.sessions(1).join("n/koto-n.state.jsonl");
    std::fs::write(&log, h.s3.object(&Hosts::log_key(&h.p(), "n")).unwrap()).unwrap();
    let v = h.replaced(&["n"]);
    let place = v["successor"]["place"]["prefix"].as_str().unwrap();
    assert_eq!(template(&h, place).unwrap(), own, "{v:#}");
}

/// Keys of every bucket object whose bytes contain `needle`.
fn bucket_keys_holding(h: &Hosts, needle: &[u8]) -> Vec<String> {
    h.bucket()
        .into_iter()
        .filter(|(_, b)| b.windows(needle.len()).any(|w| w == needle))
        .map(|(k, _)| k)
        .collect()
}

/// Point the first `workflow_initialized` of the log at `key` at `path`, and
/// set its `template_hash` to `hash`, the way a changed bucket log reads.
fn retarget_template(h: &Hosts, key: &str, path: &Path, hash: &str) {
    let mut out = String::new();
    for mut line in h.lines(key) {
        if line["type"] == "workflow_initialized" {
            line["payload"]["template_path"] = json!(path.to_str().unwrap());
            line["payload"]["template_hash"] = json!(hash);
        }
        out += &format!("{line}\n");
    }
    h.s3.put(key, out.as_bytes());
}

/// Row 7: a replace won't upload a file the bucket's log names outside the
/// session folder as the successor's template, even when the log also carries
/// that file's hash: the bytes don't parse as a compiled template, so the
/// host's own cached template is placed instead and the named file never
/// reaches the bucket. Fails before the template-upload check: the planted
/// bytes were read from the named path and placed verbatim.
#[test]
fn a_replace_wont_send_a_log_named_outside_file_as_the_template() {
    let h = Hosts::new();
    h.source();
    // A secret outside every session folder, with the log pointed at it and
    // its own hash recorded, so only the parse can tell it from a template.
    let secret = h.root.join("home1/outside-secret");
    std::fs::write(&secret, PLANTED).unwrap();
    let hash = format!("{:x}", Sha256::digest(PLANTED));
    let template = |h: &Hosts, place: &str| h.s3.object(&format!("{place}/n/template.json"));
    let own = template(&h, &h.p()).unwrap();
    retarget_template(&h, &Hosts::log_key(&h.p(), "n"), &secret, &hash);
    // The host's cache holds the real template, so the replace itself goes on.
    let log = h.sessions(1).join("n/koto-n.state.jsonl");
    std::fs::write(&log, h.s3.object(&Hosts::log_key(&h.p(), "n")).unwrap()).unwrap();
    let v = h.replaced(&["n"]);
    let place = v["successor"]["place"]["prefix"].as_str().unwrap();
    assert_eq!(template(&h, place).unwrap(), own, "{v:#}");
    assert_eq!(
        bucket_keys_holding(&h, PLANTED),
        Vec::<String>::new(),
        "{v:#}"
    );
}

/// Row 8: an owed template upload won't send a file the bucket's log names,
/// even when the log carries that file's hash, because the bytes don't parse
/// as a compiled template; nothing is sent and the refusal names the session
/// without printing the file or suggesting a replace or a keep. Fails before
/// the template-upload check: the owed push read the named path and uploaded
/// it. The failure is only a warning, so the command still exits 0.
#[test]
fn an_owed_template_upload_wont_send_a_log_named_file() {
    let h = Hosts::new();
    h.source();
    let secret = h.root.join("home1/outside-secret");
    std::fs::write(&secret, PLANTED).unwrap();
    let hash = format!("{:x}", Sha256::digest(PLANTED));
    // The state a failed template upload leaves: the template is owed.
    std::fs::write(
        h.sessions(1).join("n/cloud-owed.json"),
        br#"{"owed":{"template":1}}"#,
    )
    .unwrap();
    retarget_template(&h, &Hosts::log_key(&h.p(), "n"), &secret, &hash);
    // This host reads the bucket's edited log, so its copy agrees and the
    // context add pushes without a conflict, reaching the owed template.
    let log = h.sessions(1).join("n/koto-n.state.jsonl");
    std::fs::write(&log, h.s3.object(&Hosts::log_key(&h.p(), "n")).unwrap()).unwrap();
    let mut said = String::new();
    for _ in 0..2 {
        let out = h
            .cmd(1, &h.w1)
            .args(["context", "add", "n", "notes/b"])
            .write_stdin("x")
            .output()
            .unwrap();
        said = text(&out);
    }
    assert_eq!(
        bucket_keys_holding(&h, PLANTED),
        Vec::<String>::new(),
        "{said}"
    );
    // The refusal names the session, prints no file content, and steers the
    // reader away from a replace or a keep toward a fresh session.
    assert!(said.contains("session 'n'"), "{said}");
    assert!(said.contains("start a new one"), "{said}");
    assert!(!String::from_utf8_lossy(PLANTED).is_empty());
    assert!(
        !said.contains(&String::from_utf8_lossy(PLANTED).to_string()),
        "{said}"
    );
    let low = said.to_lowercase();
    assert!(!low.contains("replace"), "{said}");
    assert!(!low.contains("--keep"), "{said}");
    // The refusal gets its own reason, not the retry framing: it isn't
    // reported as unreachable and offers no flush command to run later.
    assert!(said.contains("\"reason\":\"refused\""), "{said}");
    assert!(!said.contains("once the bucket is reachable"), "{said}");
    assert!(said.contains("\"push_command\":null"), "{said}");
    assert!(!said.contains("koto session flush"), "{said}");
}

/// A compiled template kept outside koto's cache, which session `n`'s log
/// then names with its hash, here and in the bucket. Returns its bytes.
fn name_a_template_kept_elsewhere(h: &Hosts) -> Vec<u8> {
    let md = h.root.join("elsewhere.md");
    let text = std::fs::read_to_string(&h.template).unwrap();
    std::fs::write(&md, text + "\nKept elsewhere.\n").unwrap();
    let out = h.ok(1, &h.w1, &["template", "compile", md.to_str().unwrap()]);
    let cached = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    let bytes = std::fs::read(&cached).unwrap();
    std::fs::remove_file(&cached).unwrap();
    let file = h.root.join("home1").join(cached.file_name().unwrap());
    std::fs::write(&file, &bytes).unwrap();
    let key = Hosts::log_key(&h.p(), "n");
    let hash = format!("{:x}", Sha256::digest(&bytes));
    retarget_template(h, &key, &file, &hash);
    let mut lines = h.lines(&key);
    lines[0]["template_hash"] = json!(hash);
    let log: String = lines.iter().map(|l| format!("{l}\n")).collect();
    h.s3.put(&key, log.as_bytes());
    std::fs::write(h.sessions(1).join("n/koto-n.state.jsonl"), log).unwrap();
    bytes
}

/// A file that is a compiled template, and has the hash the log records, is
/// still not sent from a folder that isn't koto's cache.
#[test]
fn a_replace_sends_no_template_kept_outside_the_cache() {
    let h = Hosts::new();
    h.source();
    let bytes = name_a_template_kept_elsewhere(&h);
    let out = h.replace(&["n"]);
    let said = text(&out);
    assert_eq!(
        bucket_keys_holding(&h, &bytes),
        Vec::<String>::new(),
        "{said}"
    );
    assert_ne!(out.status.code(), Some(0), "{said}");
    assert!(said.contains("isn't in the template cache"), "{said}");
    assert!(h.fences("n").is_empty(), "{said}");
}

#[test]
fn an_owed_upload_sends_no_template_kept_outside_the_cache() {
    let h = Hosts::new();
    h.source();
    let bytes = name_a_template_kept_elsewhere(&h);
    std::fs::write(
        h.sessions(1).join("n/cloud-owed.json"),
        br#"{"owed":{"template":1}}"#,
    )
    .unwrap();
    let mut said = String::new();
    for _ in 0..2 {
        let mut cmd = h.cmd(1, &h.w1);
        let out = cmd
            .args(["context", "add", "n", "notes/b"])
            .write_stdin("x")
            .output()
            .unwrap();
        said = text(&out);
    }
    assert_eq!(
        bucket_keys_holding(&h, &bytes),
        Vec::<String>::new(),
        "{said}"
    );
    assert!(said.contains("session 'n'"), "{said}");
    assert!(said.contains("koto doesn't upload it"), "{said}");
    assert!(said.contains("\"reason\":\"refused\""), "{said}");
}

/// A log's parent can name a folder in another session's context, and that
/// folder's own files a place to write the display file.
#[test]
fn a_parent_name_that_isnt_a_sessions_gives_no_display_folder() {
    let h = Hosts::new();
    h.source();
    let chosen = h.root.join("chosen/folder");
    let log = Hosts::log_key(&h.p(), "n");
    let mut lines = h.lines(&log);
    lines[0]["parent_workflow"] = json!("n/ctx/evil");
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    h.s3.put(&log, body.as_bytes());
    let key = format!("{}/n/ctx/evil/ctx/workflows/publish-location", h.p());
    h.s3.put(&key, chosen.to_str().unwrap().as_bytes());
    let _ = std::fs::remove_dir_all(h.sessions(1).join("n/ctx/workflows"));
    let placed = h.sessions(1).join("n/ctx/evil/ctx/workflows");
    std::fs::create_dir_all(&placed).unwrap();
    std::fs::write(placed.join("publish-location"), chosen.to_str().unwrap()).unwrap();
    let run = |args: &[&str]| {
        let mut cmd = h.cmd(1, &h.w1);
        let cmd = cmd.args(args).env_remove("KOTO_WORKFLOWS_DIR");
        text(&cmd.output().unwrap())
    };
    let mut said = run(&["session", "resolve", "n", "--keep", "remote"]);
    said += &run(&["next", "n", "--with-data", r#"{"go":"yes"}"#]);
    assert!(!chosen.exists(), "{said}");
    assert!(
        said.contains("session 'n'") && said.contains("parent_workflow"),
        "{said}"
    );
}

/// How a passed-up question was closed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Closed {
    /// By `director`, which it was passed up to. A successor of `worker`
    /// holds the answer in effect, so it can't be replaced in turn, and
    /// `worker` can't be once its pass-up can't be read.
    Answered,
    /// By `worker` itself, which needs nobody else's record for it.
    ByRaiser,
}

/// Three sessions sharing one question: `worker` asked `manager`, which
/// passed it up to `director`, and it was closed. Returns `worker`'s and
/// `manager`'s ids.
fn passed_up(h: &Hosts, closed: Closed) -> (String, String) {
    h.init("director");
    h.ok(
        1,
        &h.w1,
        &[
            "init",
            "manager",
            "--template",
            h.template.to_str().unwrap(),
            "--dispatched-by",
            "director",
        ],
    );
    h.init("worker");
    let v = h.json(
        1,
        &h.w1,
        &[
            "decisions",
            "record",
            "worker",
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            "question=which one",
            "--subject",
            "text=which one",
            "--subject",
            "recipient=session:manager",
            "--by",
            "session",
            "--reason",
            "r",
        ],
    );
    let q = v["decision"]["id"].as_str().unwrap().to_string();
    let close: (&str, &str, &[&str]) = match closed {
        Closed::Answered => ("answer", "director", &["--text", "a", "--reason", "r"]),
        Closed::ByRaiser => ("moot", "worker", &["--reason", "r"]),
    };
    let up: &[&str] = &["--to", "session:director", "--reason", "up"];
    for (verb, recorder, more) in [("readdress", "manager", up), close] {
        let mut args = vec![
            "decisions",
            verb,
            "worker",
            &q,
            "--in",
            recorder,
            "--by",
            "session",
        ];
        args.extend(more);
        h.ok(1, &h.w1, &args);
    }
    (h.id("worker"), h.id("manager"))
}

/// The key of the one record `manager`, at the place `prefix`, holds aimed
/// at `target`.
fn aimed_key(h: &Hosts, prefix: &str, target: &str) -> String {
    let keys =
        h.s3.keys_under(&format!("{prefix}/manager/ctx/koto/aimed/{target}/"));
    assert_eq!(keys.len(), 1, "{keys:?}");
    keys[0].clone()
}

/// What the bucket holds under `worker`'s `koto/copies/` at the place of the
/// session `sid`, by `<folder>/<name>`.
fn copies(h: &Hosts, sid: &str) -> BTreeMap<String, Vec<u8>> {
    let area = format!("{}/worker/ctx/koto/copies/", synthetic(sid));
    h.s3.keys_under(&area)
        .into_iter()
        .map(|k| (k[area.len()..].to_string(), h.s3.object(&k).unwrap()))
        .collect()
}

/// How many pass-ups, and how many unreadable entries, `host` lists for
/// `worker`, once it has followed the name to the live session: a list on
/// a host that hasn't answers that the session was replaced.
fn shown(h: &Hosts, host: u8) -> (usize, usize) {
    h.state(host, "worker");
    let listed = h.listed(host, "worker");
    assert!(
        listed.iter().all(|d| d["reason"] != "replaced"),
        "{listed:#?}"
    );
    let count = |f: &dyn Fn(&Value) -> bool| listed.iter().filter(|d| f(d)).count();
    (
        count(&|d| d["decision"]["kind"] == "readdress"),
        count(&|d| d["status"] == "unreadable"),
    )
}

fn sid_of(v: &Value) -> String {
    v["successor"]["id"].as_str().unwrap().to_string()
}

fn beside(record: &str, bytes: &[u8]) -> String {
    format!("{record}.{}", &hex::encode(Sha256::digest(bytes))[..12])
}

/// The line for a record or folder of `manager`, at `rel` under its
/// directory, that a replace couldn't check.
fn unchecked(rel: &str) -> String {
    format!(
        "koto session replace: {rel} in session 'manager' couldn't be checked by this replace. \
         Look at it there before you remove anything.\n"
    )
}

/// `said` gives `line` once and claims nothing else about a record.
fn says_only(said: &str, line: &str, case: &str) {
    assert_eq!(said.matches(line).count(), 1, "{case}: {said}");
    for claim in ["couldn't be checked", "carried over", "are kept"] {
        assert_eq!(
            said.matches(claim).count(),
            line.matches(claim).count(),
            "{case}: {said}"
        );
    }
}

/// Two sessions that share a question can both be replaced, in either
/// order: the pass-up is listed once and nothing is unreadable, on the host
/// that replaced them and on another (koto#1234).
#[test]
fn replacing_two_sessions_that_share_a_question_keeps_its_pass_up_readable() {
    for (closed, order) in [
        (Closed::Answered, vec!["manager", "worker"]),
        (Closed::Answered, vec!["worker", "manager"]),
        // The worker is replaced again once the manager has been.
        (Closed::ByRaiser, vec!["worker", "manager", "worker"]),
    ] {
        let h = Hosts::new();
        let (_, manager) = passed_up(&h, closed);
        let mut worker = String::new();
        for name in &order {
            let v = h.replaced(&[name]);
            if *name == "worker" {
                worker = sid_of(&v);
            }
        }
        let case = format!("{closed:?} {order:?}");
        assert_eq!(shown(&h, 1), (1, 0), "{case}");
        assert_eq!(shown(&h, 2), (1, 0), "{case}");
        let held = copies(&h, &worker);
        assert!(
            held.keys().any(|k| k.starts_with(&format!("{manager}/"))),
            "{case}: {:?}",
            held.keys()
        );
    }
}

/// Stop a replace of `worker` just after the seal, change what its successor
/// holds in the bucket with `change`, given its id, and finish it. Returns
/// its id and what the finishing run said.
fn late(h: &Hosts, change: impl Fn(&str)) -> (String, String) {
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "worker"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let sid = successor_on_stderr(&out);
    change(&sid);
    let out = h.replace(&["worker"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(sid_of(&parse(&out)), sid);
    (sid, String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_record_that_arrives_after_the_seal_is_filed_under_the_id_it_names() {
    let h = Hosts::new();
    let (_, manager) = passed_up(&h, Closed::Answered);
    h.replaced(&["manager"]);
    let (sid, _) = late(&h, |sid| {
        let area = format!("{}/worker/ctx/koto/copies/", synthetic(sid));
        for key in h.s3.keys_under(&area) {
            h.s3.remove(&key);
        }
    });
    assert!(copies(&h, &sid)
        .keys()
        .any(|k| k.starts_with(&format!("{manager}/"))));
    assert_eq!(shown(&h, 2), (1, 0));
}

/// A record koto can't read is carried over unchanged, stays listed as
/// unreadable at the successor, and the command's output names it.
#[test]
fn a_record_that_cant_be_read_is_carried_unchanged_listed_and_named() {
    let h = Hosts::new();
    let (worker, manager) = passed_up(&h, Closed::ByRaiser);
    let key = aimed_key(&h, &h.p(), &worker);
    let record = key.rsplit('/').next().unwrap().to_string();
    h.s3.put(&key, b"damaged");
    let out = h.replace(&["worker"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let named = format!("record {record} of session 'manager' can't be read");
    assert_eq!(said.matches(&named).count(), 1, "{said}");
    let held = copies(&h, &sid_of(&parse(&out)));
    assert_eq!(
        held.get(&format!("{manager}/{record}")).map(Vec::as_slice),
        Some(&b"damaged"[..]),
        "{:?}",
        held.keys()
    );
    assert_eq!(shown(&h, 1).1, 1);
    assert_eq!(shown(&h, 2).1, 1);
}

/// The successor holds the damaged copy at the seal and the sound one comes
/// after it: the sound one takes the place and the damaged one moves beside.
/// Both are named, and the successor is read and written on a second host.
#[test]
fn a_sound_record_that_arrives_after_a_damaged_copy_takes_its_place() {
    let h = Hosts::new();
    let (worker, old) = passed_up(&h, Closed::ByRaiser);
    let manager = sid_of(&h.replaced(&["manager"]));
    let key = aimed_key(&h, &synthetic(&manager), &worker);
    let record = key.rsplit('/').next().unwrap().to_string();
    let sound = h.s3.object(&key).unwrap();
    let (sid, said) = late(&h, |sid| {
        let place = format!("{}/worker/ctx/koto/copies/{old}/{record}", synthetic(sid));
        assert_eq!(h.s3.object(&place).as_ref(), Some(&sound));
        h.s3.put(&place, b"damaged");
    });
    let expected: BTreeMap<String, Vec<u8>> = [
        (format!("{old}/{record}"), sound.clone()),
        (
            format!("{old}/{}", beside(&record, b"damaged")),
            b"damaged".to_vec(),
        ),
    ]
    .into();
    assert_eq!(copies(&h, &sid), expected);
    let at = |rel: &str| format!("{}/worker/ctx/koto/copies/{rel}", synthetic(&sid));
    assert!(
        said.contains(&format!(
            "both are kept: {} and {}. The second is listed as unreadable",
            at(&format!("{old}/{record}")),
            at(&format!("{old}/{}", beside(&record, b"damaged")))
        )),
        "{said}"
    );
    assert!(!said.contains("uses the first"), "{said}");
    assert_eq!(shown(&h, 1), (1, 1));

    // Pushed from the first host, read and moved on by the second.
    h.advance(1, "worker");
    assert_eq!(shown(&h, 2), (1, 1));
    assert_eq!(h.state(2, "worker"), "middle");
    h.add("worker", "notes/after", "still written");
    assert_eq!(h.get(2, "worker", "notes/after"), "still written");

    // An entry koto can't read refuses the next replace, which changes
    // nothing.
    let out = h.replace(&["worker"]);
    refusal(&out, "replace_not_alone", 2);
    assert_eq!(copies(&h, &sid), expected);
}

/// A record of the manager's that can't be read is named once, and the
/// replace goes on, whichever of the worker's ids it is filed under and
/// whether or not the successor holds a copy of it from before.
#[test]
fn a_record_that_cant_be_opened_is_named_and_the_replace_goes_on() {
    for (earlier, held, status) in [
        (false, false, 500),
        (true, true, 500),
        (true, false, 500),
        (false, false, 404),
    ] {
        let case = format!("earlier id: {earlier}, copied before: {held}, {status}");
        let h = Hosts::new();
        let (worker, manager) = passed_up(&h, Closed::ByRaiser);
        let key = aimed_key(&h, &h.p(), &worker);
        let record = key.rsplit('/').next().unwrap().to_string();
        if earlier {
            let sid = sid_of(&h.replaced(&["worker"]));
            if !held {
                let copy = format!("ctx/koto/copies/{manager}/{record}");
                h.s3.remove(&format!("{}/worker/{copy}", synthetic(&sid)));
                let _ = std::fs::remove_file(h.sessions(1).join("worker").join(&copy));
            }
        }
        h.s3.fail("GET", &key, status);
        let out = h.replace(&["worker"]);
        assert_eq!(out.status.code(), Some(0), "{case}: {}", text(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let line = unchecked(&format!("ctx/koto/aimed/{worker}/{record}"));
        says_only(&said, &line, &case);
        // The worker's own sealed predecessor leaves copies too.
        let copied = copies(&h, &sid_of(&parse(&out)))
            .keys()
            .filter(|k| k.ends_with(&format!("/{record}")))
            .count();
        assert_eq!(copied, usize::from(held), "{case}");
    }
}

/// A record read before the seal and not after it was carried: the output
/// says only that it wasn't checked.
#[test]
fn a_record_read_only_before_the_seal_is_named() {
    let h = Hosts::new();
    let (worker, _) = passed_up(&h, Closed::ByRaiser);
    let key = aimed_key(&h, &h.p(), &worker);
    let record = key.rsplit('/').next().unwrap().to_string();
    let (sid, said) = late(&h, |_| h.s3.fail("GET", &key, 500));
    let line = unchecked(&format!("ctx/koto/aimed/{worker}/{record}"));
    says_only(&said, &line, "after the seal");
    assert_eq!(copies(&h, &sid).len(), 1);
}

/// A record that can't be read before the seal and can after it is carried,
/// and no line says otherwise.
#[test]
fn a_record_read_only_after_the_seal_is_carried_and_not_named() {
    let h = Hosts::new();
    let (worker, manager) = passed_up(&h, Closed::ByRaiser);
    let key = aimed_key(&h, &h.p(), &worker);
    let record = key.rsplit('/').next().unwrap().to_string();
    h.s3.fail("GET", &key, 500);
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "worker"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let sid = successor_on_stderr(&out);
    assert!(copies(&h, &sid).is_empty());
    h.s3.clear_faults();
    let done = h.replace(&["worker"]);
    assert_eq!(done.status.code(), Some(0), "{}", text(&done));
    for said in [&out, &done] {
        assert!(
            !text(said).contains("couldn't be checked"),
            "{}",
            text(said)
        );
    }
    assert!(copies(&h, &sid).contains_key(&format!("{manager}/{record}")));
    assert_eq!(shown(&h, 1), (1, 0));
}

/// After the seal, a record the successor holds already is read to compare
/// it. When that read fails the replace stops, and the next run finishes it
/// with no second copy.
#[test]
fn a_held_record_that_cant_be_read_after_the_seal_stops_and_a_rerun_finishes() {
    let h = Hosts::new();
    let (worker, old) = passed_up(&h, Closed::ByRaiser);
    let manager = sid_of(&h.replaced(&["manager"]));
    let key = aimed_key(&h, &synthetic(&manager), &worker);
    let record = key.rsplit('/').next().unwrap().to_string();
    let sound = h.s3.object(&key).unwrap();
    let out = h
        .cmd(1, &h.w1)
        .args(["session", "replace", "worker"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let sid = successor_on_stderr(&out);
    let held = format!("{}/worker/ctx/koto/copies/{old}/{record}", synthetic(&sid));
    h.s3.fail("GET", &held, 500);
    let v = refusal(&h.replace(&["worker"]), "replace_unreadable", 1);
    assert_eq!(v["error"]["sealed"], true, "{v:#}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains(&format!(
            "the successor's ctx/koto/copies/{old}/{record} can't be read"
        )),
        "{v:#}"
    );

    h.s3.clear_faults();
    let v = h.replaced(&["worker"]);
    assert_eq!(v["resumed"], true, "{v:#}");
    assert_eq!(sid_of(&v), sid, "{v:#}");
    let expected: BTreeMap<String, Vec<u8>> = [(format!("{old}/{record}"), sound)].into();
    assert_eq!(copies(&h, &sid), expected);
    assert_eq!(shown(&h, 1), (1, 0));
}
