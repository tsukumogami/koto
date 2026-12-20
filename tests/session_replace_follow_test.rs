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
