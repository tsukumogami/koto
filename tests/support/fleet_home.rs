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
        let o = self.command_env(env, args).output().unwrap();
        Out {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    /// The command [`Home::run_env`] runs, for a caller that spawns it.
    #[allow(dead_code)]
    pub fn command_env(&self, env: &[(&str, &str)], args: &[&str]) -> std::process::Command {
        let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
        let mut cmd = koto_command::koto_std();
        cmd.env_clear()
            .current_dir(&self.ws)
            .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
            .env("HOME", &self.home)
            .env(
                koto_command::TEST_ACCOUNT_HOME,
                koto_command::test_account_home(),
            )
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
        cmd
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
        self.anchor_with(harness, env, &[])
    }

    /// [`Home::anchor`] with `extra` arguments to the open.
    pub fn anchor_with(&self, harness: &str, env: &[(&str, &str)], extra: &[&str]) -> String {
        let harness_arg = format!("--harness-session={harness}");
        let mut args = vec![
            "session",
            "anchor",
            "open",
            harness_arg.as_str(),
            "--source=startup",
        ];
        args.extend_from_slice(extra);
        let out = self.run_env(env, &args);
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

    /// Raise a question in `session`, to `recipient` when one is named.
    pub fn raise_run(&self, session: &str, question: &str, recipient: Option<&str>) -> Out {
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            q.as_str(),
            "--subject",
            text.as_str(),
            "--by",
            "session",
        ];
        let to = recipient.map(|r| format!("recipient={r}"));
        if let Some(to) = &to {
            args.extend(["--subject", to.as_str()]);
        }
        self.run(&args)
    }

    /// Raise a question to `recipient` in `session`; its identity.
    pub fn raise(&self, session: &str, question: &str, recipient: &str) -> String {
        self.raise_to(session, question, Some(recipient))
    }

    /// Raise a question in `session`, to `recipient` when one is named;
    /// its identity.
    pub fn raise_to(&self, session: &str, question: &str, recipient: Option<&str>) -> String {
        let out = self.raise_run(session, question, recipient);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        let q = out.json();
        format!(
            "{}/{}",
            q["decision"]["session"]["id"].as_str().unwrap(),
            q["id"].as_str().unwrap()
        )
    }

    /// Record an undecided attempt in `session`, citing the question `on`
    /// (`<session>:<id>`) when one is named; the attempt as `<session>:<id>`.
    pub fn attempt(&self, session: &str, what: &str, on: Option<&str>) -> String {
        let what = format!("what=could not decide {what}");
        let mut args = vec![
            "decisions",
            "record",
            session,
            "--kind",
            "judgment",
            "--outcome",
            "settled",
            "--subject",
            what.as_str(),
            "--subject",
            "result=undecided",
            "--by",
            "session",
        ];
        if let Some(on) = on {
            args.extend(["--basis", on]);
        }
        let a = self.ok(&args);
        format!("{session}:{}", a["id"].as_str().unwrap())
    }

    /// [`Home::raise_run`], recording an undecided attempt first and citing
    /// it, with a shaped packet, when `recipient` is a person.
    pub fn ask_run(&self, session: &str, question: &str, recipient: Option<&str>) -> Out {
        let Some(to) = recipient.filter(|r| r.starts_with("person:")) else {
            return self.raise_run(session, question, recipient);
        };
        let basis = self.attempt(session, question, None);
        let q = format!("question={question}");
        let text = format!("text={question}?");
        let to = format!("recipient={to}");
        let packet = packet_subject(question);
        self.run(&[
            "decisions",
            "record",
            session,
            "--kind",
            "escalate",
            "--outcome",
            "escalated",
            "--subject",
            &q,
            "--subject",
            &text,
            "--subject",
            &to,
            "--subject",
            &packet,
            "--basis",
            &basis,
            "--by",
            "session",
        ])
    }

    /// [`Home::raise_to`] through [`Home::ask_run`].
    pub fn ask_to(&self, session: &str, question: &str, recipient: Option<&str>) -> String {
        let out = self.ask_run(session, question, recipient);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        let q = out.json();
        format!(
            "{}/{}",
            q["decision"]["session"]["id"].as_str().unwrap(),
            q["id"].as_str().unwrap()
        )
    }

    /// [`Home::raise`] through [`Home::ask_run`].
    pub fn ask(&self, session: &str, question: &str, recipient: &str) -> String {
        self.ask_to(session, question, Some(recipient))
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

    /// Close the anchors of harness session `harness`, opened with
    /// `--observed-key key`.
    pub fn close(&self, harness: &str, key: &str) {
        let out = self.run(&[
            "session",
            "anchor",
            "close",
            &format!("--key={key}"),
            &format!("--harness-session={harness}"),
        ]);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
        assert_eq!(out.stdout.trim(), "closed=1", "{}", out.stderr);
    }

    /// `koto init <successor> --continues <pred> --supersede` from this
    /// home's workspace, under `KOTO_ANCHOR=<holder>`: creates `successor`
    /// from the work template, held by `holder`, fences `pred` (held in
    /// that same workspace) and records the relation.
    pub fn continues_run(&self, holder: &str, successor: &str, pred: &str) -> Out {
        let template = self.ws.join("work.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        self.run_env(
            &[("KOTO_ANCHOR", holder)],
            &[
                "init",
                successor,
                "--template",
                template.to_str().unwrap(),
                "--continues",
                pred,
                "--supersede",
            ],
        )
    }

    /// [`Home::continues_run`], which must succeed.
    pub fn continues(&self, holder: &str, successor: &str, pred: &str) {
        let out = self.continues_run(holder, successor, pred);
        assert_eq!(out.code, Some(0), "{}\n{}", out.stdout, out.stderr);
    }
}

/// `packet=<hash>` of shaped content for `question`, two options each with
/// a reason.
pub fn packet_subject(question: &str) -> String {
    let labels = ["yes".to_string(), "no".to_string()];
    let content = content(&format!("{question}?"), &labels);
    format!("packet={}", packet(&content))
}

/// Content a person can answer from, shaped as koto requires of an ask to a
/// person: context, problem, the question and two reasoned options.
fn content(question: &str, labels: &[String]) -> Vec<u8> {
    let options: Vec<Value> = labels
        .iter()
        .map(|l| serde_json::json!({"label": l, "description": "d", "reason": "r"}))
        .collect();
    serde_json::to_vec(&serde_json::json!({
        "context": "c",
        "problem": "p",
        "question": question,
        "options": options,
    }))
    .unwrap()
}

fn packet(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// [`pair`]'s tree widened to `n` children under its top anchor, each a copy
/// in the bucket of the one child as it stands now, under its own name and
/// session id. Planting copies keeps a wide tree from costing several koto
/// runs a child.
pub fn widen(p: &Pair, n: usize) {
    copies(p, n, |own, _| own.to_string());
}

/// [`widen`], with each copy under a workspace prefix of its own, as
/// children dispatched into a clone each have.
pub fn widen_apart(p: &Pair, n: usize) {
    copies(p, n, nth_after);
}

/// `own`, which ends in four hex digits, with `i` added to the number they
/// make, starting over at 0000 after ffff. No `i` from 1 to ffff gives `own`
/// back, and no two of them give the same, whatever `own` ends in.
pub fn nth_after(own: &str, i: usize) -> String {
    let (head, last) = own.split_at(own.len() - 4);
    let last = u16::from_str_radix(last, 16).expect("four hex digits at the end");
    let i = u16::try_from(i).expect("more copies than four hex digits count");
    format!("{head}{:04x}", last.wrapping_add(i))
}

/// `n` - 1 copies of the one child, the `i`th under `prefix_for(own, i)`
/// where `own` is the child's prefix.
fn copies(p: &Pair, n: usize, prefix_for: impl Fn(&str, usize) -> String) {
    let bp = prefix_of(&p.s3, &p.b, &p.child);
    let own = format!("{bp}/{}/koto-{}.state.jsonl", p.child, p.child);
    let log = String::from_utf8(p.s3.object(&own).expect("the child's state")).unwrap();
    let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    let id = header["session_id"].as_str().unwrap();
    let objects: Vec<(String, String)> =
        p.s3.keys()
            .into_iter()
            .filter(|k| k.contains(&p.child))
            .map(|k| {
                let body = String::from_utf8(p.s3.object(&k).unwrap()).unwrap();
                (k, body)
            })
            .collect();
    for i in 1..n {
        let name = format!("{}-{i:03}", p.child);
        let copy_id = nth_after(id, i);
        let prefix = prefix_for(&bp, i);
        let rename = |s: &str| {
            s.replace(&p.child, &name)
                .replace(id, &copy_id)
                .replace(&bp, &prefix)
        };
        for (key, body) in &objects {
            p.s3.put(&rename(key), rename(body).as_bytes());
        }
    }
}
