//! Scratch koto homes sharing one bucket, for the fleet tree tests: each
//! home has its own `HOME`, template cache, workspace directory (and so
//! its own workspace prefix) and machine name, all against one endpoint
//! from `fake_s3.rs`. A test crate using it declares `fake_s3` and
//! `koto_command` at its root.

#![allow(dead_code)]

use crate::fake_s3::FakeS3;
use crate::koto_command;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const BUCKET: &str = "koto-fleet-tree";
pub const SYSTEM_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

pub fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("not JSON: {e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// One simulated koto home: its own `HOME`, template cache, workspace and
/// machine name.
pub struct Home {
    pub _root: tempfile::TempDir,
    pub home: PathBuf,
    pub cache: PathBuf,
    pub ws: PathBuf,
    pub machine: String,
    pub endpoint: String,
}

impl Home {
    pub fn new(s3: &FakeS3, machine: &str) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let home = mk(root.path().join("home"));
        let cache = mk(root.path().join("cache"));
        let ws = mk(root.path().join(format!("ws-{machine}")));
        Home {
            _root: root,
            home,
            cache,
            ws,
            machine: machine.to_string(),
            endpoint: s3.endpoint(),
        }
    }

    pub fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_MACHINE_NAME", &self.machine)
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", &self.endpoint)
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let o = cmd.output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    pub fn run(&self, args: &[&str]) -> Out {
        self.run_env(&[], args)
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.code,
            Some(0),
            "{args:?}\n{}\n{}",
            out.stdout,
            out.stderr
        );
        out.json()
    }

    /// Open the anchor for harness session `harness` with `env` set, and
    /// return its name.
    pub fn anchor(&self, harness: &str, env: &[(&str, &str)]) -> String {
        let out = self.run_env(
            env,
            &[
                "session",
                "anchor",
                "open",
                &format!("--harness-session={harness}"),
                "--source=startup",
            ],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix("anchor="))
            .unwrap_or_else(|| panic!("no anchor= line: {}", out.stdout))
            .to_string()
    }

    /// The anchor `harness` dispatched by `dispatcher` on `on`.
    pub fn child_of(&self, harness: &str, dispatcher: &str, on: &Home, s3: &FakeS3) -> String {
        let prefix = prefix_of(s3, on, dispatcher);
        self.anchor(
            harness,
            &[
                ("KOTO_DISPATCHER_ANCHOR", dispatcher),
                ("KOTO_DISPATCHER_PREFIX", &prefix),
            ],
        )
    }

    /// Raise a question to `recipient` in `session`; its identity.
    pub fn raise(&self, session: &str, question: &str, recipient: &str) -> String {
        let q = self.ok(&[
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &format!("question={question}"),
            "--subject",
            &format!("text={question}?"),
            "--subject",
            &format!("recipient={recipient}"),
            "--by",
            "session",
        ]);
        format!(
            "{}/{}",
            q["decision"]["session"]["id"].as_str().unwrap(),
            q["id"].as_str().unwrap()
        )
    }

    pub fn fleet_read(&self, at: &str) -> Value {
        self.ok(&[
            "decisions",
            "open",
            "--person",
            "owner",
            "--at",
            at,
            "--format",
            "v1",
        ])
    }
}

/// The workspace prefix `session` of `home` lives under in the bucket: the
/// one its state file was pushed to from `home`'s workspace.
pub fn prefix_of(s3: &FakeS3, home: &Home, session: &str) -> String {
    let suffix = format!("/{session}/koto-{session}.state.jsonl");
    let found: Vec<String> = s3
        .keys()
        .into_iter()
        .filter_map(|k| k.strip_suffix(&suffix).map(str::to_string))
        .collect();
    let own = workspace_prefix(&home.ws);
    assert!(
        found.contains(&own),
        "{session} isn't in the bucket under {own}: {found:?}"
    );
    own
}

/// The prefix koto derives for workspace `ws`: the first 16 hex digits of
/// the SHA-256 of its canonical path.
pub fn workspace_prefix(ws: &Path) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(ws.to_str().unwrap().as_bytes()))[..16].to_string()
}

pub fn pointer_key(dp: &str, d: &str, cp: &str, c: &str) -> String {
    format!("{dp}/{d}/ctx/koto/dispatched/{cp}/{c}")
}

pub fn identities(read: &Value) -> Vec<String> {
    read["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {read}"))
        .iter()
        .map(|i| i["identity"].as_str().unwrap().to_string())
        .collect()
}

pub fn unread(read: &Value) -> &Vec<Value> {
    read["unread"]
        .as_array()
        .unwrap_or_else(|| panic!("no unread: {read}"))
}

/// A on home A, B dispatched by A on home B.
pub struct Pair {
    pub s3: FakeS3,
    pub a: Home,
    pub b: Home,
    pub top: String,
    pub child: String,
}

pub fn pair() -> Pair {
    let s3 = FakeS3::start(BUCKET);
    let a = Home::new(&s3, "machine-a");
    let b = Home::new(&s3, "machine-b");
    let top = a.anchor("top", &[]);
    let child = b.child_of("child", &top, &a, &s3);
    Pair {
        s3,
        a,
        b,
        top,
        child,
    }
}

/// A two-state template for workflows the tests start under an anchor.
pub const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

impl Home {
    /// Start workflow `name` held by `anchor` (`KOTO_ANCHOR`).
    pub fn held(&self, name: &str, anchor: &str) {
        let template = self.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let out = self.run_env(
            &[("KOTO_ANCHOR", anchor)],
            &["init", name, "--template", template.to_str().unwrap()],
        );
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }
}
