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
fn the_floor_is_the_last_read_before_the_seal_and_an_unmet_floor_refuses() {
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

        // The last request before the seal's PUT is the floor's GET.
        let log = Hosts::log_key(&h.p(), "n");
        let reqs = h.s3.requests();
        let seal = reqs
            .iter()
            .position(|r| r.method == "PUT" && r.key == log)
            .unwrap();
        assert_eq!(reqs[seal - 1].method, "GET", "{case}: {:#?}", &reqs[..seal]);
        assert_eq!(reqs[seal - 1].key, FLOOR_KEY, "{case}");
        assert_eq!(
            reqs[seal - 2].list_prefix.as_deref(),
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
