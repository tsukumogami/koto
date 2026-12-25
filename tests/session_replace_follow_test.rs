//! A host that didn't run a replace follows the name to the live session
//! (DESIGN-session-replace.md, Decision 1, "Resolving the name"), through
//! the real binary against an in-process stand-in bucket
//! (`support/fake_s3.rs`).
//!
//! Each test runs up to three hosts over one bucket. A host has a scratch
//! `HOME`, `KOTO_HOME`, `KOTO_WORKFLOWS_DIR` and cache of its own, so it has
//! its own store and machine id; the two workspace directories, W1 and W2,
//! have a bucket prefix each. Host 1 replaces, and the others follow. Every
//! inherited `KOTO_*` variable is removed from each command before the cloud
//! backend is set on the stand-in, so no command reaches any other bucket or
//! store.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime};

use fake_s3::FakeS3;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// Evidence `{"go":"yes"}` moves `start` to `middle`, where it stays until
/// `{"go":"on"}` ends it.
const TEMPLATE: &str = r#"---
name: replace-follow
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
        values: ["on"]
    transitions:
      - target: done
        when:
          go: "on"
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

const BUCKET: &str = "koto-replace-follow";
const HOSTS: std::ops::RangeInclusive<u8> = 1..=3;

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
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (w1, w2) = (root.join("w1"), root.join("w2"));
        for d in [&w1, &w2] {
            std::fs::create_dir_all(d).unwrap();
        }
        for host in HOSTS {
            for d in ["home", "koto-home", "cache", "workflows"] {
                std::fs::create_dir_all(root.join(format!("{d}{host}"))).unwrap();
            }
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
        for host in HOSTS.into_iter().filter(|h| *h != 1) {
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
        // The version floor a replace needs, raised long enough ago to be
        // in effect.
        let floor = "koto-floor.v1.0.1.0";
        hosts.s3.put(floor, b"{}");
        hosts
            .s3
            .set_last_modified(floor, SystemTime::now() - Duration::from_secs(3600));
        for host in HOSTS {
            let out = hosts.ok(host, &hosts.w1, &["session", "dir"]);
            let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
            assert_eq!(resolved, hosts.root.join(format!("koto-home{host}")));
        }
        hosts
    }

    fn cmd(&self, host: u8, dir: &Path) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        let own = |d: &str| self.root.join(format!("{d}{host}"));
        cmd.current_dir(dir)
            .env("HOME", own("home"))
            .env("KOTO_HOME", own("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", own("workflows"))
            .env("XDG_CACHE_HOME", own("cache"))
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
            .env("KOTO_TEST_REPLACE_FLOOR", "0.1.0")
            .timeout(Duration::from_secs(120));
        cmd
    }

    fn run(&self, host: u8, dir: &Path, args: &[&str]) -> Output {
        self.cmd(host, dir).args(args).output().unwrap()
    }

    fn ok(&self, host: u8, dir: &Path, args: &[&str]) -> Output {
        let out = self.run(host, dir, args);
        assert!(
            out.status.success(),
            "host {host}: koto {args:?}: {}",
            text(&out)
        );
        out
    }

    fn init(&self, name: &str) {
        let template = self.template.to_str().unwrap();
        self.ok(1, &self.w1, &["init", name, "--template", template]);
    }

    /// Replace on host 1 in W1 and return the successor's place.
    fn replaced(&self, args: &[&str]) -> Place {
        self.replaced_in(1, &self.w1, args)
    }

    fn replaced_in(&self, host: u8, dir: &Path, args: &[&str]) -> Place {
        let out = self.replace_in(host, dir, args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let v = parse(&out);
        Place {
            prefix: str_of(&v["successor"]["place"]["prefix"]),
            name: str_of(&v["successor"]["place"]["name"]),
            id: str_of(&v["successor"]["id"]),
        }
    }

    fn replace_in(&self, host: u8, dir: &Path, args: &[&str]) -> Output {
        self.run(host, dir, &[&["session", "replace"], args].concat())
    }

    /// W1's bucket prefix.
    fn p(&self) -> String {
        hash16(&self.w1.to_string_lossy())
    }

    fn lines(&self, key: &str) -> Vec<Value> {
        let bytes = self.s3.object(key).unwrap_or_else(|| panic!("no {key}"));
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The `name_forwarded` payloads on W1's log for `name`.
    fn forwards(&self, name: &str) -> Vec<Value> {
        self.lines(&log_key(&self.p(), name))
            .into_iter()
            .filter(|l| l["type"] == "name_forwarded")
            .map(|l| l["payload"].clone())
            .collect()
    }

    /// The header of the log at `prefix/name` in the bucket.
    fn header(&self, prefix: &str, name: &str) -> Value {
        self.lines(&log_key(prefix, name)).remove(0)
    }
}

/// Where a replace put a successor, and its session id.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    prefix: String,
    name: String,
    id: String,
}

fn log_key(prefix: &str, name: &str) -> String {
    format!("{prefix}/{name}/koto-{name}.state.jsonl")
}

fn hash16(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))[..16].to_string()
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_else(|| panic!("{v}")).to_string()
}

fn text(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn parse(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

// ---- replacing a name again ----

#[test]
fn a_second_replace_gets_a_place_of_its_own_and_keeps_the_names_root() {
    let h = Hosts::new();
    h.init("n");
    let p = h.p();
    let first_id = str_of(&h.header(&p, "n")["session_id"]);

    let a = h.replaced(&["n"]);
    let b = h.replaced(&["n"]);
    assert_eq!(a.prefix, hash16(&a.id));
    assert_eq!(b.prefix, hash16(&b.id));
    assert_eq!((b.name.as_str(), b.id == a.id), ("n", false));

    let header = h.header(&b.prefix, "n");
    assert_eq!(header["session_id"], b.id.as_str());
    assert_eq!(header["root"], json!({"prefix": p, "name": "n"}));
    let absorbed: Vec<String> = header["absorbed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| str_of(&e["session_id"]))
        .collect();
    assert_eq!(absorbed, [first_id, a.id]);
}

#[test]
fn as_new_on_a_successor_lands_in_the_names_workspace() {
    let h = Hosts::new();
    h.init("n");
    let a = h.replaced(&["n"]);
    let m = h.replaced(&["n", "--as", "m"]);
    assert_eq!((m.prefix.as_str(), m.name.as_str()), (&*h.p(), "m"));
    assert_eq!(
        h.header(&m.prefix, "m")["root"],
        json!({"prefix": h.p(), "name": "n"})
    );
    // Neither place keeps the claim on the new name.
    for prefix in [&h.p(), &a.prefix] {
        assert_eq!(
            h.s3.object(&format!("{prefix}/m/replace-target.json")),
            None
        );
    }
}

#[test]
fn a_name_brought_to_another_workspace_belongs_there_from_then_on() {
    let h = Hosts::new();
    h.init("n");
    let p2 = hash16(&h.w2.to_string_lossy());
    let w1 = h.w1.to_str().unwrap();
    let moved = h.replaced_in(2, &h.w2, &["n", "--from", w1, "--trust-template"]);
    assert_eq!((moved.prefix.as_str(), moved.name.as_str()), (&*p2, "n"));

    let again = h.replaced_in(2, &h.w2, &["n"]);
    assert_eq!(again.prefix, hash16(&again.id));
    let m = h.replaced_in(2, &h.w2, &["n", "--as", "m"]);
    assert_eq!((m.prefix.as_str(), m.name.as_str()), (&*p2, "m"));
    // The root stays the name's first place all the same.
    assert_eq!(
        h.header(&m.prefix, "m")["root"],
        json!({"prefix": h.p(), "name": "n"})
    );
}

// ---- the forward on the root's log ----

#[test]
fn each_replace_after_the_first_leaves_one_forward_on_the_root() {
    let h = Hosts::new();
    h.init("n");
    let root_log = log_key(&h.p(), "n");
    let a = h.replaced(&["n"]);
    assert_eq!(h.forwards("n"), Vec::<Value>::new());

    let sealed = h.s3.object(&root_log).unwrap();
    let mut expected = Vec::new();
    for _ in 0..2 {
        let etag = h.s3.etag_of(&root_log).unwrap();
        h.s3.clear_requests();
        let next = h.replaced(&["n"]);
        let package = h.header(&next.prefix, "n")["absorbed"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["package"]
            .clone();
        assert!(package.is_string(), "{package}");
        expected.push(json!({
            "place": {"prefix": next.prefix, "name": "n"},
            "by_session_id": next.id,
            "package": package,
        }));

        // One PUT on the root, on the ETag it was read at, before the last
        // PUT of the successor's log, which releases it.
        let puts: Vec<_> =
            h.s3.requests()
                .into_iter()
                .filter(|r| r.method == "PUT")
                .collect();
        let on_root: Vec<usize> = (0..puts.len())
            .filter(|i| puts[*i].key == root_log)
            .collect();
        let release = puts
            .iter()
            .rposition(|r| r.key == log_key(&next.prefix, "n"))
            .unwrap();
        assert_eq!(on_root.len(), 1, "{puts:#?}");
        assert!(on_root[0] < release, "{puts:#?}");
        let condition = puts[on_root[0]].if_match.as_deref().unwrap();
        assert_eq!(condition.trim_matches('"'), etag);
    }
    let mut found = h.forwards("n");
    for f in &mut found {
        assert!(f.as_object_mut().unwrap().remove("at").is_some());
    }
    assert_eq!(found, expected);
    // The sealed log is kept whole under the forwards, and the sealed
    // successor between carries none.
    assert!(h.s3.object(&root_log).unwrap().starts_with(&sealed));
    assert!(!h
        .lines(&log_key(&a.prefix, "n"))
        .iter()
        .any(|l| l["type"] == "name_forwarded"));
    let seqs: Vec<u64> = h.lines(&root_log)[1..]
        .iter()
        .map(|l| l["seq"].as_u64().unwrap())
        .collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
}

#[test]
fn a_root_that_moves_under_the_forward_is_read_again() {
    let h = Hosts::new();
    h.init("n");
    let root_log = log_key(&h.p(), "n");
    h.replaced(&["n"]);

    // Another writer's line lands between the read of the root and the
    // forward's PUT.
    let mut moved = h.s3.object(&root_log).unwrap();
    let last = h.lines(&root_log).pop().unwrap();
    let other = json!({
        "seq": last["seq"].as_u64().unwrap() + 1,
        "timestamp": last["timestamp"],
        "type": "name_forwarded",
        "payload": {
            "place": {"prefix": "0123456789abcdef", "name": "n"},
            "by_session_id": "other",
            "at": last["timestamp"],
        },
    });
    moved.extend_from_slice(format!("{other}\n").as_bytes());
    h.s3.put_after("GET", &root_log, &root_log, &moved);
    h.s3.clear_requests();
    let next = h.replaced(&["n"]);

    // The client sends a refused PUT twice, so count the ETags tried.
    let mut tried: Vec<String> =
        h.s3.requests()
            .into_iter()
            .filter(|r| r.method == "PUT" && r.key == root_log)
            .map(|r| r.if_match.unwrap())
            .collect();
    tried.dedup();
    assert_eq!(tried.len(), 2, "{tried:?}");
    let by: Vec<String> = h
        .forwards("n")
        .iter()
        .map(|f| str_of(&f["by_session_id"]))
        .collect();
    assert_eq!(by, ["other".to_string(), next.id]);
}

#[test]
fn a_replace_killed_around_the_forward_is_finished_without_a_second_one() {
    for (point, written) in [("after-carry", 0), ("after-forward", 1)] {
        let h = Hosts::new();
        h.init("n");
        h.replaced(&["n"]);
        let out = h
            .cmd(1, &h.w1)
            .args(["session", "replace", "n"])
            .env("KOTO_TEST_REPLACE_FAULT", point)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{point}: {}", text(&out));
        assert_eq!(h.forwards("n").len(), written, "{point}");

        let next = h.replaced(&["n"]);
        let forwards = h.forwards("n");
        assert_eq!(forwards.len(), 1, "{point}: {forwards:#?}");
        assert_eq!(forwards[0]["by_session_id"], next.id.as_str(), "{point}");
        assert_eq!(h.header(&next.prefix, "n")["schema_version"], 1, "{point}");
    }
}

#[test]
fn a_root_that_is_gone_or_anothers_gets_no_forward() {
    for anothers in [false, true] {
        let h = Hosts::new();
        h.init("n");
        let root_log = log_key(&h.p(), "n");
        h.replaced(&["n"]);
        let planted = if anothers {
            h.init("other");
            Some(h.s3.object(&log_key(&h.p(), "other")).unwrap())
        } else {
            None
        };
        match &planted {
            Some(bytes) => h.s3.put(&root_log, bytes),
            None => h.s3.remove(&root_log),
        }
        let next = h.replaced(&["n"]);
        assert_eq!(h.s3.object(&root_log), planted);
        assert_eq!(h.header(&next.prefix, "n")["schema_version"], 1);
    }
}

// ---- another host follows the name ----

impl Hosts {
    /// Run `args` on `host` in W1 and count the requests it made.
    fn counted(&self, host: u8, args: &[&str]) -> (Output, Asked) {
        let before = self.s3.requests().len();
        let out = self.run(host, &self.w1, args);
        let asked = self.s3.requests()[before..]
            .iter()
            .map(|r| match &r.list_prefix {
                Some(p) => format!("LIST {p}"),
                None => format!("{} {}", r.method, r.key),
            })
            .collect();
        (out, Asked(asked))
    }

    /// `host`'s copy of `name`'s log.
    fn local_log(&self, host: u8, name: &str) -> Option<Vec<u8>> {
        std::fs::read(
            self.local_dir(host, name)
                .join(format!("koto-{name}.state.jsonl")),
        )
        .ok()
    }

    fn local_dir(&self, host: u8, name: &str) -> PathBuf {
        self.root.join(format!("koto-home{host}/sessions/{name}"))
    }

    fn local_id(&self, host: u8, name: &str) -> String {
        let log = self.local_log(host, name).expect("no local copy");
        let line = log.split(|b| *b == b'\n').next().unwrap();
        str_of(&serde_json::from_slice::<Value>(line).unwrap()["session_id"])
    }

    fn context_add(&self, host: u8, name: &str, key: &str) {
        let file = self.root.join(format!("{key}.txt"));
        std::fs::write(&file, "v").unwrap();
        let file = file.to_str().unwrap().to_string();
        self.ok(
            host,
            &self.w1,
            &["context", "add", name, key, "--from-file", &file],
        );
    }

    fn advance(&self, host: u8, name: &str, go: &str) {
        let data = format!(r#"{{"go":"{go}"}}"#);
        self.ok(
            host,
            &self.w1,
            &["next", name, "--no-cleanup", "--with-data", &data],
        );
    }

    /// Rewrite the log at `key` through `edit`, which gets every line.
    fn rewrite(&self, key: &str, edit: impl FnOnce(&mut Vec<Value>)) {
        let mut lines = self.lines(key);
        edit(&mut lines);
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        self.s3
            .put(key, format!("{}\n", body.join("\n")).as_bytes());
    }
}

/// The requests one command made, compared by count and printed whole.
#[derive(Debug)]
struct Asked(Vec<String>);

impl Asked {
    /// At most `extra` requests beyond what `base` (the same command on
    /// `plain`) asked and beyond the pull of the copy this host held, at
    /// `held` (a prefix).
    fn at_most(&self, base: &Asked, held: &str, extra: usize, what: &str) {
        let base: Vec<String> = base.0.iter().map(|r| r.replace("plain", "n")).collect();
        let own = format!("{held}/n/");
        let beyond: Vec<&String> = self
            .0
            .iter()
            .filter(|r| !base.contains(r) && !r.split(' ').nth(1).unwrap_or("").starts_with(&own))
            .collect();
        assert!(
            beyond.len() <= extra,
            "{what}: {beyond:?} beyond the pull, more than {extra}\nall: {:#?}\nplain: {base:#?}",
            self.0
        );
    }
}

/// `n` and `plain`, both at `middle` on host 1. `plain` is never replaced:
/// the same commands on it are what a name costs with no replace.
fn two_sessions() -> Hosts {
    let h = Hosts::new();
    for name in ["n", "plain"] {
        h.init(name);
        h.advance(1, name, "yes");
    }
    h
}

fn assert_live(out: &Output) {
    let v = parse(out);
    assert_eq!(v["current_state"], "middle", "{}", text(out));
    assert!(v.get("replaced_by").is_none(), "{}", text(out));
}

#[test]
fn a_host_with_no_copy_reaches_the_live_session_after_one_replace_and_after_three() {
    for replaces in [1, 3] {
        let h = two_sessions();
        let mut live = h.replaced(&["n"]);
        for _ in 1..replaces {
            live = h.replaced(&["n"]);
        }

        let (_, plain) = h.counted(2, &["status", "plain"]);
        let (out, n) = h.counted(2, &["status", "n"]);
        assert_live(&out);
        assert_eq!(h.local_id(2, "n"), live.id);
        n.at_most(
            &plain,
            &h.p(),
            2,
            &format!("status after {replaces} replaces"),
        );

        let (_, plain) = h.counted(2, &["next", "plain"]);
        let (out, n) = h.counted(2, &["next", "n"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        n.at_most(
            &plain,
            &live.prefix,
            0,
            &format!("next after {replaces} replaces"),
        );

        // A write goes to the live session's place.
        h.advance(2, "n", "on");
        let lines = h.lines(&log_key(&live.prefix, "n"));
        assert!(
            lines
                .iter()
                .any(|l| l["type"] == "transitioned" && l["payload"]["to"] == "done"),
            "{lines:#?}"
        );
    }
}

#[test]
fn a_host_holding_the_root_or_the_last_source_reaches_the_live_session() {
    let h = two_sessions();
    h.context_add(1, "n", "old-key");
    h.ok(2, &h.w1, &["context", "get", "n", "old-key"]);
    h.ok(2, &h.w1, &["status", "plain"]);

    // Host 2 holds the root. `plain` moves too, so both are stale.
    let a = h.replaced(&["n"]);
    h.ok(1, &h.w1, &["rewind", "plain"]);
    let (_, plain) = h.counted(2, &["status", "plain"]);
    let (out, n) = h.counted(2, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), a.id);
    n.at_most(&plain, &h.p(), 2, "root");
    // The old copy's context went with it.
    let ctx = h.local_dir(2, "n").join("ctx");
    assert!(
        !ctx.join("old-key").exists(),
        "{:?}",
        std::fs::read_dir(&ctx).ok().map(|d| d.count())
    );

    // Host 2 holds the last source.
    let b = h.replaced(&["n"]);
    h.advance(1, "plain", "yes");
    let (_, plain) = h.counted(2, &["status", "plain"]);
    let (out, n) = h.counted(2, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), b.id);
    n.at_most(&plain, &a.prefix, 2, "last source");
}

#[test]
fn a_host_whose_copy_already_shows_the_seal_reaches_the_live_session() {
    let h = two_sessions();
    h.ok(2, &h.w1, &["status", "n"]);
    h.ok(2, &h.w1, &["status", "plain"]);
    let a = h.replaced(&["n"]);

    // The successor can't be read once: the pull brings the sealed root
    // down, and the follow stops short of the live session.
    h.s3.fail("GET", &log_key(&a.prefix, "n"), 500);
    let out = h.run(2, &h.w1, &["status", "n"]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    let held = String::from_utf8(h.local_log(2, "n").unwrap()).unwrap();
    assert!(held.contains("session_superseded"), "{held}");
    assert_ne!(h.local_id(2, "n"), a.id);
    h.s3.clear_faults();

    // The next command starts from the seal it holds.
    h.ok(1, &h.w1, &["rewind", "plain"]);
    let (_, plain) = h.counted(2, &["status", "plain"]);
    let (out, n) = h.counted(2, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), a.id);
    n.at_most(&plain, &h.p(), 2, "a copy showing the seal");
}

#[test]
fn a_host_holding_an_older_successor_reaches_the_live_session() {
    let h = two_sessions();
    let first = h.replaced(&["n"]);
    h.ok(2, &h.w1, &["status", "n"]);
    h.ok(2, &h.w1, &["status", "plain"]);
    h.replaced(&["n"]);
    let c = h.replaced(&["n"]);
    h.advance(1, "plain", "on");

    let (_, plain) = h.counted(2, &["status", "plain"]);
    let (out, n) = h.counted(2, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), c.id);
    n.at_most(&plain, &first.prefix, 4, "older successor");
}

#[test]
fn with_no_forwards_the_seals_lead_to_the_same_session() {
    let h = two_sessions();
    h.replaced(&["n"]);
    h.replaced(&["n"]);
    let c = h.replaced(&["n"]);
    h.rewrite(&log_key(&h.p(), "n"), |lines| {
        lines.retain(|l| l["type"] != "name_forwarded");
    });
    assert!(h.forwards("n").is_empty());
    let out = h.ok(2, &h.w1, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), c.id);
}

#[test]
fn a_chain_that_leads_back_refuses_and_changes_no_copy() {
    let h = two_sessions();
    let a = h.replaced(&["n"]);
    let b = h.replaced(&["n"]);
    h.rewrite(&log_key(&h.p(), "n"), |lines| {
        lines.retain(|l| l["type"] != "name_forwarded");
    });
    // b's log sealed back to a.
    let seal = h
        .lines(&log_key(&a.prefix, "n"))
        .into_iter()
        .find(|l| l["type"] == "session_superseded")
        .unwrap();
    let mut back = seal.clone();
    back["payload"]["by_session_id"] = a.id.clone().into();
    back["payload"]["place"] = json!({"prefix": a.prefix, "name": "n"});
    h.rewrite(&log_key(&b.prefix, "n"), |lines| {
        back["seq"] = (lines.len() as u64).into();
        lines.push(back);
    });
    h.ok(2, &h.w1, &["status", "plain"]);
    let out = h.run(2, &h.w1, &["status", "n"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let v = parse(&out);
    assert_eq!(v["code"], "session_follow_refused", "{v}");
    // Host 2 holds the root's sealed log, as the pull left it.
    assert_eq!(h.local_log(2, "n"), h.s3.object(&log_key(&h.p(), "n")));
}

#[test]
fn a_pending_successor_is_refused_and_adopted_nowhere() {
    let h = two_sessions();
    let a = h.replaced(&["n"]);
    h.rewrite(&log_key(&a.prefix, "n"), |lines| {
        lines[0]["schema_version"] = json!(u32::MAX);
    });
    for args in [&["next", "n"][..], &["status", "n"][..]] {
        let out = h.run(2, &h.w1, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        let v = parse(&out);
        let code = if v["error"].is_object() {
            &v["error"]["code"]
        } else {
            &v["code"]
        };
        assert_eq!(code, "session_replace_pending", "{v}");
        assert_eq!(v["place"]["prefix"], a.prefix.as_str(), "{v}");
        assert_eq!(v["next"], "koto session replace n", "{v}");
        assert_ne!(h.local_id(2, "n"), a.id);
    }
}

#[test]
fn the_command_a_pending_refusal_names_releases_the_successor() {
    // After one replace the root's seal names the successor; after two, the
    // root's forward does.
    for replaces in [1, 2] {
        let h = two_sessions();
        let mut a = h.replaced(&["n"]);
        for _ in 1..replaces {
            a = h.replaced(&["n"]);
        }
        h.rewrite(&log_key(&a.prefix, "n"), |lines| {
            lines[0]["schema_version"] = json!(u32::MAX);
        });
        let out = h.run(2, &h.w1, &["status", "n"]);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        let next = str_of(&parse(&out)["next"]);
        let args: Vec<&str> = next.split(' ').skip(1).collect();

        // Run where the refusal says, it releases the successor it names
        // and makes no other.
        let out = h.run(1, &h.w1, &args);
        assert_eq!(out.status.code(), Some(0), "{replaces}: {}", text(&out));
        let v = parse(&out);
        assert_eq!(v["successor"]["id"], a.id.as_str(), "{v}");
        assert_eq!(v["resumed"], true, "{v}");
        assert_eq!(h.header(&a.prefix, "n")["schema_version"], 1);
        let out = h.ok(2, &h.w1, &["status", "n"]);
        assert_live(&out);
        assert_eq!(h.local_id(2, "n"), a.id);
    }
}

#[test]
fn a_place_that_breaks_one_condition_is_refused_naming_it() {
    type Edit = fn(&mut Value, &Place);
    let cases: [(&str, Edit); 4] = [
        ("session id", |hdr, _| {
            hdr["session_id"] = "someone-else".into()
        }),
        ("first place", |hdr, _| hdr["root"]["name"] = "other".into()),
        ("replaced from", |hdr, _| {
            hdr["absorbed"].as_array_mut().unwrap().last_mut().unwrap()["session_id"] =
                "someone-else".into()
        }),
        ("package", |hdr, _| {
            hdr["absorbed"].as_array_mut().unwrap().last_mut().unwrap()["package"] =
                "sha256:00".into()
        }),
    ];
    for (why, edit) in cases {
        let h = two_sessions();
        let a = h.replaced(&["n"]);
        h.rewrite(&log_key(&a.prefix, "n"), |lines| edit(&mut lines[0], &a));
        let out = h.run(2, &h.w1, &["status", "n"]);
        assert_eq!(out.status.code(), Some(2), "{why}: {}", text(&out));
        let v = parse(&out);
        assert_eq!(v["code"], "session_follow_refused", "{why}: {v}");
        assert_eq!(v["place"]["prefix"], a.prefix.as_str(), "{why}: {v}");
        assert!(v["error"].as_str().unwrap().contains(why), "{why}: {v}");
        assert_eq!(
            h.local_log(2, "n"),
            h.s3.object(&log_key(&h.p(), "n")),
            "{why}"
        );
    }

    // A seal naming a prefix that isn't the hash of the id it names.
    let h = two_sessions();
    let a = h.replaced(&["n"]);
    let forged = "0123456789abcdef";
    let log = h.s3.object(&log_key(&a.prefix, "n")).unwrap();
    h.s3.put(&log_key(forged, "n"), &log);
    h.rewrite(&log_key(&h.p(), "n"), |lines| {
        let seal = lines
            .iter_mut()
            .find(|l| l["type"] == "session_superseded")
            .unwrap();
        seal["payload"]["place"]["prefix"] = forged.into();
    });
    let out = h.run(2, &h.w1, &["status", "n"]);
    let v = parse(&out);
    assert_eq!(v["code"], "session_follow_refused", "{v}");
    assert!(v["error"].as_str().unwrap().contains("prefix"), "{v}");
}

#[test]
fn a_write_that_read_the_name_before_a_replace_refuses_naming_the_place() {
    let h = two_sessions();
    h.ok(2, &h.w1, &["status", "n"]);
    let root = log_key(&h.p(), "n");
    let live_root = h.s3.object(&root).unwrap();
    let a = h.replaced(&["n"]);
    let sealed = h.s3.object(&root).unwrap();
    // Host 2's command reads the root as it was; the replace lands between
    // that read and its write.
    h.s3.put(&root, &live_root);
    h.s3.put_after("LIST", &format!("{}/n/", h.p()), &root, &sealed);
    let data = r#"{"go":"on"}"#;
    let out = h.run(
        2,
        &h.w1,
        &["next", "n", "--no-cleanup", "--with-data", data],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let v = parse(&out);
    assert_eq!(v["error"]["code"], "session_superseded", "{v}");
    assert_eq!(v["superseded_by_session_id"], a.id.as_str(), "{v}");
    assert_eq!(v["place"]["prefix"], a.prefix.as_str(), "{v}");
    assert_eq!(v["place"]["name"], "n", "{v}");
    // Nothing reached the sealed log or the successor.
    assert_eq!(h.s3.object(&root).unwrap(), sealed);
    let successor = h.lines(&log_key(&a.prefix, "n"));
    assert!(
        !successor
            .iter()
            .any(|l| l["type"] == "transitioned" && l["payload"]["to"] == "done"),
        "{successor:#?}"
    );

    // The next command runs on the live session.
    let out = h.ok(2, &h.w1, &["status", "n"]);
    assert_live(&out);
    assert_eq!(h.local_id(2, "n"), a.id);
    // The refused write wasn't dropped without a word: the old copy is kept
    // whole, and the command says where.
    let warned = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(warned.contains(".kept-follow"), "{warned}");
    let kept = h.root.join("koto-home2/sessions/.kept-follow");
    let copy = std::fs::read_dir(&kept)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let log = std::fs::read_to_string(copy.join("koto-n.state.jsonl")).unwrap();
    assert!(log.contains(r#""to":"done""#), "{log}");
    // A write after it lands on the live session.
    h.advance(2, "n", "on");
    let lines = h.lines(&log_key(&a.prefix, "n"));
    assert!(lines
        .iter()
        .any(|l| l["type"] == "transitioned" && l["payload"]["to"] == "done"));
}

impl Hosts {
    /// A question `name` raises on `host`, waiting on session `to`.
    fn ask(&self, host: u8, name: &str, to: &str) -> String {
        let out = self.ok(
            host,
            &self.w1,
            &[
                "decisions",
                "record",
                name,
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=which one",
                "--subject",
                "text=which one",
                "--subject",
                &format!("recipient=session:{to}"),
                "--by",
                "session",
                "--reason",
                "r",
            ],
        );
        str_of(&parse(&out)["decision"]["id"])
    }
}

#[test]
fn an_answer_in_a_replaced_name_from_a_host_holding_the_root_lands_in_the_live_session() {
    let h = two_sessions();
    h.init("m");
    // Host 2 holds n's root and m; after the replace, m asks n there.
    h.ok(2, &h.w1, &["status", "n"]);
    h.ok(2, &h.w1, &["status", "m"]);
    let a = h.replaced(&["n"]);
    let q = h.ask(2, "m", "n");

    let out = h.run(
        2,
        &h.w1,
        &[
            "decisions",
            "answer",
            "m",
            &q,
            "--in",
            "n",
            "--by",
            "session",
            "--text",
            "yes",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(h.local_id(2, "n"), a.id);

    // The asker reads its question answered, and the answer sits in the
    // live session's copy.
    let raised = parse(&h.ok(2, &h.w1, &["decisions", "raised", "m"]));
    assert_eq!(raised["needs"][0]["state"], "settled", "{raised:#}");
    let held = h.local_dir(2, "n").join("ctx/koto/aimed");
    assert!(held.is_dir(), "the answer is held by the live session");
}

#[test]
fn another_workspace_is_refused_naming_the_live_place() {
    let h = two_sessions();
    let mut a = h.replaced(&["n"]);
    for replaces in [1, 2] {
        if replaces == 2 {
            a = h.replaced(&["n"]);
        }
        let out = h.run(2, &h.w2, &["status", "n"]);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        let v = parse(&out);
        let shown = text(&out);
        assert!(shown.contains("session_unlocated"), "{shown}");
        assert!(shown.contains(&a.prefix), "{replaces}: {shown}");
        let locations: Vec<String> = v["locations"]
            .as_array()
            .or_else(|| v["error"]["locations"].as_array())
            .unwrap_or_else(|| panic!("{v}"))
            .iter()
            .map(str_of)
            .collect();
        assert!(locations.contains(&a.prefix), "{replaces}: {v}");
        assert!(h.local_log(2, "n").is_none());
    }
}

#[test]
fn with_the_root_removed_by_hand_the_name_index_leads_to_the_live_session() {
    for replaces in [1, 3] {
        let h = two_sessions();
        let mut live = h.replaced(&["n"]);
        for _ in 1..replaces {
            live = h.replaced(&["n"]);
        }
        h.s3.remove(&log_key(&h.p(), "n"));

        let out = h.run(2, &h.w1, &["status", "n"]);
        assert_live(&out);
        assert_eq!(h.local_id(2, "n"), live.id, "{replaces}");

        // A write goes to the live session's place.
        h.advance(2, "n", "on");
        let lines = h.lines(&log_key(&live.prefix, "n"));
        assert!(
            lines
                .iter()
                .any(|l| l["type"] == "transitioned" && l["payload"]["to"] == "done"),
            "{replaces}: {lines:#?}"
        );
    }
}

#[test]
fn with_the_root_removed_by_hand_a_name_with_no_successor_reads_as_before() {
    let h = two_sessions();
    let before = h.run(2, &h.w2, &["status", "n"]);
    h.s3.remove(&log_key(&h.p(), "n"));
    let out = h.run(2, &h.w1, &["status", "n"]);
    let after = h.run(2, &h.w2, &["status", "n"]);
    assert_eq!(
        before.status.code(),
        after.status.code(),
        "{}",
        text(&after)
    );
    assert!(h.local_log(2, "n").is_none(), "{}", text(&out));
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
}
