//! `koto session replace` on the local backend (DESIGN-session-replace.md,
//! Decisions 1 to 4): the successor keeps the name and carries the work,
//! the source is sealed and moved aside, every tie refuses at once, and a
//! kill at any point leaves a usable source or a re-run that finishes.
//!
//! Every koto process runs under a scratch `HOME`, `KOTO_HOME`,
//! `KOTO_WORKFLOWS_DIR` and `XDG_CACHE_HOME` inside the test's temporary
//! directory, with every inherited `KOTO_*` variable removed, so nothing
//! reaches the real store, the real Claude projects folder or a bucket.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: replace-test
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

/// A second template for `--restart --template`.
const OTHER: &str = r#"---
name: replace-other
version: "1.0"
initial_state: first
states:
  first:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: end
        when:
          go: "yes"
  end:
    terminal: true
---

## first

First.

## end

End.
"#;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    koto_home: PathBuf,
    workflows: PathBuf,
    cache: PathBuf,
    work: PathBuf,
    template: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let workflows = root.join("workflows");
        let cache = root.join("cache");
        let work = root.join("work");
        for d in [&home, &koto_home, &workflows, &cache, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("replace-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            workflows,
            cache,
            work,
            template,
        };
        env.assert_scratch_store();
        env
    }

    /// koto resolves its store to this test's `KOTO_HOME`, inside its own
    /// temporary directory, so no command here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self.cmd().args(["session", "dir"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(resolved, self.koto_home);
        assert!(resolved.starts_with(&self.root));
        assert!(self.workflows.starts_with(&self.root));
    }

    fn std_cmd(&self) -> std::process::Command {
        let mut cmd = koto_command::koto_std();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.work)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("KOTO_WORKFLOWS_DIR", &self.workflows)
            .env("XDG_CACHE_HOME", &self.cache);
        cmd
    }

    fn cmd(&self) -> Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_") {
                cmd.env_remove(name);
            }
        }
        cmd.current_dir(&self.work)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("KOTO_WORKFLOWS_DIR", &self.workflows)
            .env("XDG_CACHE_HOME", &self.cache)
            .timeout(Duration::from_secs(90));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.ok(args);
        parse(&out)
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.koto_home.join("sessions").join(name)
    }

    fn log(&self, name: &str) -> PathBuf {
        self.dir(name).join(format!("koto-{name}.state.jsonl"))
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    fn header(&self, name: &str) -> Value {
        let text = std::fs::read_to_string(self.log(name)).unwrap();
        serde_json::from_str(text.lines().next().unwrap()).unwrap()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.log(name)).unwrap();
        text.lines()
            .skip(1)
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn id(&self, name: &str) -> String {
        self.header(name)["session_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn state(&self, name: &str) -> String {
        self.json(&["status", name])["current_state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn add(&self, name: &str, key: &str, value: &str) {
        let out = self
            .cmd()
            .args(["context", "add", name, key])
            .write_stdin(value.to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }

    fn get(&self, name: &str, key: &str) -> String {
        String::from_utf8(self.ok(&["context", "get", name, key]).stdout).unwrap()
    }

    fn advance(&self, name: &str) {
        self.ok(&[
            "next",
            name,
            "--no-cleanup",
            "--with-data",
            r#"{"go":"yes"}"#,
        ]);
    }

    /// Record a session-decided judgment in `name`; returns its id.
    fn judgment(&self, name: &str, what: &str) -> String {
        let v = self.json(&[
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
        ]);
        v["decision"]["id"].as_str().unwrap().to_string()
    }

    /// Raise a question in `name` addressed to session `to`; returns its id.
    fn ask(&self, name: &str, to: &str) -> String {
        let v = self.json(&[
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
        ]);
        v["decision"]["id"].as_str().unwrap().to_string()
    }

    fn listed(&self, name: &str) -> Vec<Value> {
        let v = self.json(&["decisions", "list", name, "--format", "v1"]);
        v["decisions"].as_array().cloned().unwrap_or_default()
    }

    fn replace(&self, args: &[&str]) -> std::process::Output {
        let mut all = vec!["session", "replace"];
        all.extend_from_slice(args);
        self.run(&all)
    }

    /// Replace and expect success; returns the printed object.
    fn replaced(&self, args: &[&str]) -> Value {
        let out = self.replace(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        parse(&out)
    }

    /// Every file under the store, with its bytes, for a nothing-written
    /// comparison. Lock files and koto's own listing caches are left out.
    fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        walk(&self.koto_home, &self.koto_home, &mut out);
        out.retain(|(rel, _)| {
            !rel.ends_with(".lock")
                && !rel.contains(".path-index")
                && !rel.starts_with("_")
                && !rel.contains("coordinators/")
        });
        out.sort();
        out
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((rel, std::fs::read(&path).unwrap_or_default()));
        }
    }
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
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("no JSON ({e}): {}", text(out)))
}

fn refusal(out: &std::process::Output, code: &str, exit: i32) -> Value {
    assert_eq!(out.status.code(), Some(exit), "{}", text(out));
    let v = parse(out);
    assert_eq!(v["error"]["code"], code, "{v:#}");
    assert_eq!(v["command"], "session replace", "{v:#}");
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
fn a_replaced_session_continues_from_the_same_state_with_its_keys_and_decisions() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.advance("n");
    env.add("n", "notes/a", "alpha");
    let decision = env.judgment("n", "first");
    // A question n raised and m answered: the answer sits in m's area,
    // aimed at n's id, and is carried into n's successor.
    let q = env.ask("n", "m");
    env.ok(&[
        "decisions",
        "answer",
        "n",
        &q,
        "--in",
        "m",
        "--by",
        "session",
        "--text",
        "yes",
    ]);
    let old_id = env.id("n");
    let m_id = env.id("m");

    let out = env.replace(&["n"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let v = parse(&out);
    assert_eq!(v["replaced"], true, "{v:#}");
    assert_eq!(v["successor"]["name"], "n", "{v:#}");
    assert_eq!(
        v["successor"]["place"],
        json!({"prefix": "local", "name": "n"})
    );
    let new_id = v["successor"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_id, old_id);
    assert_eq!(v["source"]["id"], old_id.as_str(), "{v:#}");
    assert_eq!(v["resumed"], false);

    // stderr: one progress line per stage, then the successor line.
    let err = String::from_utf8_lossy(&out.stderr);
    for (i, stage) in [
        "checking",
        "sweeping",
        "copying",
        "verifying",
        "sealing",
        "carrying",
        "releasing",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            err.contains(&format!("koto session replace: {stage} {}/7", i + 1)),
            "{err}"
        );
    }
    assert!(
        err.contains(&format!("successor n {new_id} at local:n")),
        "{err}"
    );

    assert_eq!(env.id("n"), new_id);
    assert_eq!(env.state("n"), "middle");
    assert_eq!(env.get("n", "notes/a"), "alpha");
    let listed = env.listed("n");
    assert!(
        listed
            .iter()
            .any(|e| e["id"] == decision.as_str() && e["status"] == "in-effect"),
        "{listed:#?}"
    );
    // The answer m holds was copied in, so it reads with m's record and
    // the sealed source both gone.
    assert!(env.dir("n").join("ctx/koto/copies").join(&m_id).is_dir());
    std::fs::remove_dir_all(env.dir("m").join("ctx/koto/aimed").join(&old_id)).unwrap();
    std::fs::remove_dir_all(env.dir("n_r1")).unwrap();
    let raised = env.json(&["decisions", "raised", "n"]);
    assert_eq!(
        raised["needs"][0]["identity"],
        json!(format!("{old_id}/{q}"))
    );
    assert_eq!(raised["needs"][0]["state"], "settled", "{raised:#}");

    // The run goes on from the same state.
    env.advance("n");
    assert_eq!(env.state("n"), "done");
}

#[test]
fn the_sealed_source_refuses_writes_naming_the_successor() {
    let env = Env::new();
    env.init("n");
    let v = env.replaced(&["n"]);
    let new_id = v["successor"]["id"].as_str().unwrap();
    assert_eq!(v["source"]["sealed_at"], "n_r1");

    let out = env
        .cmd()
        .args(["context", "add", "n_r1", "notes/x"])
        .write_stdin("x")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let err = parse(&out);
    assert_eq!(err["superseded_by"], "n", "{err:#}");
    assert_eq!(err["superseded_by_session_id"], new_id, "{err:#}");
    let out = env.run(&[
        "next",
        "n_r1",
        "--no-cleanup",
        "--with-data",
        r#"{"go":"yes"}"#,
    ]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("'n'"), "{}", text(&out));
}

#[test]
fn a_writer_waiting_on_the_old_lock_is_refused_by_session_id() {
    let env = Env::new();
    env.init("n");
    let pause = env.root.join("pause-locked");
    let mut replace = env.std_cmd();
    replace
        .args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("locked:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let replace = replace.spawn().unwrap();
    wait_for(&pause);

    // The writer read the old header and now waits on the old manifest
    // lock, which the replace holds.
    let mut writer = env.std_cmd();
    writer
        .args(["context", "add", "n", "notes/late"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut writer = writer.spawn().unwrap();
    {
        use std::io::Write as _;
        writer.stdin.take().unwrap().write_all(b"late").unwrap();
    }
    std::thread::sleep(Duration::from_millis(700));
    std::fs::remove_file(&pause).unwrap();

    let replaced = replace.wait_with_output().unwrap();
    assert_eq!(replaced.status.code(), Some(0), "{}", text(&replaced));
    let wrote = writer.wait_with_output().unwrap();
    assert_ne!(wrote.status.code(), Some(0), "{}", text(&wrote));
    // It is refused, never appended: the lock it waited on moved away with
    // the sealed source, or (past that) the header under the lock names
    // another session id.
    let said = text(&wrote);
    assert!(
        said.contains("was replaced while waiting for its lock") || said.contains("session id"),
        "{said}"
    );
    // Nothing reached the successor.
    let out = env.run(&["context", "exists", "n", "notes/late"]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!env
        .events("n")
        .iter()
        .any(|e| e["payload"]["key"] == "notes/late"));
}

#[test]
fn three_replaces_keep_every_decision_and_the_chain_lists_every_id() {
    let env = Env::new();
    env.init("n");
    // An agent session's anchor holds n, so each cut has a holder.
    let opened = env
        .cmd()
        .args([
            "session",
            "anchor",
            "open",
            "--harness-session",
            "h1",
            "--source",
            "startup",
        ])
        .output()
        .unwrap();
    assert!(opened.status.success(), "{}", text(&opened));
    let held = env
        .cmd()
        .args(["next", "n"])
        .env("KOTO_ANCHOR", "anchor-h1")
        .output()
        .unwrap();
    assert!(held.status.success(), "{}", text(&held));
    let mut ids = vec![env.id("n")];
    let mut decisions = Vec::new();
    for k in 1..=3 {
        decisions.push(env.judgment("n", &format!("d{k}")));
        let v = env.replaced(&["n"]);
        assert_eq!(v["source"]["sealed_at"], format!("n_r{k}"));
        ids.push(v["successor"]["id"].as_str().unwrap().to_string());
    }
    for k in 1..=3 {
        std::fs::remove_dir_all(env.dir(&format!("n_r{k}"))).unwrap();
    }

    let listed = env.listed("n");
    for d in &decisions {
        assert!(
            listed
                .iter()
                .any(|e| e["id"] == d.as_str() && e["status"] == "in-effect"),
            "{d}: {listed:#?}"
        );
    }
    let chain = env.json(&["session", "chain", "n", "--json"]);
    let members = chain["stretches"][0]["members"].as_array().unwrap();
    let listed_ids: Vec<&str> = members
        .iter()
        .map(|m| m["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed_ids,
        ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    // Each earlier member carries its holder and its from and until times,
    // read from the header; the live session carries none of them.
    for (i, m) in members.iter().enumerate().take(3) {
        assert_eq!(
            m["joined_by"],
            if i == 0 {
                json!(null)
            } else {
                json!("replace")
            }
        );
        assert_eq!(m["held_by"], "anchor-h1", "{m:#}");
        assert!(m["from"].as_str().is_some_and(|s| !s.is_empty()), "{m:#}");
        assert!(m["until"].as_str().is_some_and(|s| !s.is_empty()), "{m:#}");
    }
    assert_eq!(members[3]["joined_by"], "replace");
    for field in ["held_by", "from", "until"] {
        assert!(members[3].get(field).is_none(), "{:#}", members[3]);
    }

    // The header holds each earlier id with its times, in order; each
    // stretch starts where the one before it ended.
    let absorbed = env.header("n")["absorbed"].as_array().unwrap().clone();
    assert_eq!(absorbed.len(), 3);
    for (i, a) in absorbed.iter().enumerate() {
        assert_eq!(a["session_id"], ids[i].as_str());
        assert_eq!(a["kind"], "replaced");
        assert!(a["from"].as_str().is_some_and(|s| !s.is_empty()), "{a:#}");
        assert!(a["until"].as_str().is_some_and(|s| !s.is_empty()), "{a:#}");
        assert!(a["replaced_by"].is_object(), "{a:#}");
        assert_eq!(a["held_by"], "anchor-h1", "{a:#}");
        assert_eq!(members[i]["from"], a["from"]);
        assert_eq!(members[i]["until"], a["until"]);
        assert!(
            a["package"]
                .as_str()
                .is_some_and(|p| p.starts_with("sha256:")),
            "{a:#}"
        );
        if i > 0 {
            assert!(a["from"].as_str() >= absorbed[i - 1]["until"].as_str());
        }
    }
}

#[test]
fn every_tie_refuses_at_once_and_nothing_is_written() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.init("w");
    // A running child.
    env.ok(&[
        "init",
        "n.c",
        "--template",
        env.template.to_str().unwrap(),
        "--parent",
        "n",
    ]);
    // An open question n raised.
    env.ask("n", "m");
    // An open request n asked for and coordinates.
    let created = env
        .cmd()
        .args([
            "request",
            "create",
            "--requested-by",
            "n",
            "--coordinator-of-record",
            "n",
            "--role",
            "review",
            "--template",
            env.template.to_str().unwrap(),
            "--inputs",
            "{}",
        ])
        .output()
        .unwrap();
    assert!(created.status.success(), "{}", text(&created));
    let request_id = String::from_utf8_lossy(&created.stdout).to_string();
    // A waiter: w waits on n.
    env.ok(&[
        "wait",
        "set",
        "w",
        "--items",
        r#"[{"kind":"session","sessions":["n"]}]"#,
    ]);
    // A background run that never settled.
    let seq = env.events("n").last().unwrap()["seq"].as_u64().unwrap() + 1;
    let line = json!({
        "seq": seq,
        "timestamp": "2026-12-19T08:00:00.000Z",
        "type": "background_started",
        "payload": {"state": "start", "run_id": "run-1", "machine": "m"},
    });
    let mut log = std::fs::read_to_string(env.log("n")).unwrap();
    log.push_str(&serde_json::to_string(&line).unwrap());
    log.push('\n');
    std::fs::write(env.log("n"), log).unwrap();

    let before = env.snapshot();
    let out = env.replace(&["n"]);
    let v = refusal(&out, "replace_not_alone", 2);
    let kinds: Vec<&str> = v["error"]["ties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["kind"].as_str().unwrap())
        .collect();
    for kind in ["child", "question", "request_leg", "waiter", "background"] {
        assert!(kinds.contains(&kind), "{kind} missing: {v:#}");
    }
    assert!(
        v["error"]["ties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["kind"] == "child" && t["session"] == "n.c"),
        "{v:#}"
    );
    assert!(
        v["error"]["ties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["kind"] == "waiter" && t["session"] == "w"),
        "{v:#}"
    );
    assert!(
        v["error"]["ties"].as_array().unwrap().iter().any(|t| {
            t["kind"] == "request_leg"
                && t["request"]
                    .as_str()
                    .is_some_and(|r| !r.is_empty() && request_id.contains(r))
        }),
        "{request_id}: {v:#}"
    );
    assert_eq!(env.snapshot(), before, "a refused replace wrote something");

    // The child itself has a parent.
    let v = refusal(&env.replace(&["n.c"]), "replace_not_alone", 2);
    assert!(
        v["error"]["ties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["kind"] == "parent" && t["session"] == "n"),
        "{v:#}"
    );
}

#[test]
fn sealed_superseded_and_stale_sources_refuse_under_their_own_codes() {
    let env = Env::new();
    env.init("n");
    env.replaced(&["n"]);
    let v = refusal(&env.replace(&["n_r1"]), "replace_source_sealed", 2);
    assert_eq!(v["error"]["successor"], "n", "{v:#}");

    // A supersede leaves its own fence.
    env.init("s");
    env.ok(&[
        "init",
        "s2",
        "--template",
        env.template.to_str().unwrap(),
        "--supersede",
        "--continues",
        "s",
    ]);
    let v = refusal(&env.replace(&["s"]), "replace_source_superseded", 2);
    assert_eq!(v["error"]["successor"], "s2", "{v:#}");

    // An import's half-done takeover.
    env.init("t");
    std::fs::create_dir_all(env.koto_home.join("sessions/.takeover-t")).unwrap();
    refusal(&env.replace(&["t"]), "replace_source_migrated", 2);

    env.init("e");
    let v = refusal(
        &env.replace(&["e", "--expect-state", "middle"]),
        "stale_state",
        2,
    );
    assert!(v["error"]["message"].as_str().unwrap().contains("start"));
    env.replaced(&["e", "--expect-state", "start"]);
}

#[test]
fn a_busy_tick_lock_past_wait_refuses_session_busy() {
    let env = Env::new();
    env.init("n");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(env.dir("n").join("tick.lock"))
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let before = env.snapshot();
    let started = Instant::now();
    let v = refusal(&env.replace(&["n", "--wait", "1"]), "session_busy", 1);
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(v["error"]["sealed"], false);
    assert_eq!(env.snapshot(), before);
    drop(lock);
    env.replaced(&["n"]);
}

#[test]
fn a_key_that_does_not_match_its_last_add_refuses_and_a_cleared_key_is_not_carried() {
    let env = Env::new();
    env.init("n");
    env.add("n", "notes/a", "alpha");
    std::fs::write(env.dir("n").join("ctx/notes/a"), "tampered").unwrap();
    let v = refusal(&env.replace(&["n"]), "replace_unreadable", 3);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("notes/a"),
        "{v:#}"
    );
    std::fs::remove_file(env.dir("n").join("ctx/notes/a")).unwrap();
    let v = refusal(&env.replace(&["n"]), "replace_unreadable", 3);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("notes/a"),
        "{v:#}"
    );

    // A key the log cleared is not carried, even with its file left behind.
    let env = Env::new();
    env.init("n");
    env.add("n", "notes/a", "alpha");
    env.add("n", "notes/b", "beta");
    let seq = env.events("n").last().unwrap()["seq"].as_u64().unwrap() + 1;
    let line = json!({
        "seq": seq,
        "timestamp": "2026-12-19T08:00:00.000Z",
        "type": "context_cleared",
        "payload": {"state": "start", "keys": ["notes/a"], "entry_seq": seq},
    });
    let mut log = std::fs::read_to_string(env.log("n")).unwrap();
    log.push_str(&serde_json::to_string(&line).unwrap());
    log.push('\n');
    std::fs::write(env.log("n"), log).unwrap();
    env.replaced(&["n"]);
    assert!(!env.dir("n").join("ctx/notes/a").exists());
    assert_eq!(env.get("n", "notes/b"), "beta");
}

#[test]
fn as_new_puts_the_successor_elsewhere_and_restart_starts_fresh_with_the_old_log_archived() {
    let env = Env::new();
    env.init("n");
    env.add("n", "notes/a", "alpha");
    let v = env.replaced(&["n", "--as", "fresh"]);
    assert_eq!(v["successor"]["name"], "fresh");
    assert_eq!(env.get("fresh", "notes/a"), "alpha");
    assert_eq!(env.id("fresh"), v["successor"]["id"].as_str().unwrap());
    // N is sealed in place, naming its successor.
    let out = env
        .cmd()
        .args(["context", "add", "n", "notes/x"])
        .write_stdin("x")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert_eq!(parse(&out)["superseded_by"], "fresh");
    refusal(
        &env.replace(&["fresh", "--as", "fresh"]),
        "replace_name_taken",
        2,
    );

    // --restart: the successor starts at the first state.
    let env = Env::new();
    env.init("r");
    env.advance("r");
    env.add("r", "notes/a", "alpha");
    let d = env.judgment("r", "kept");
    let old_id = env.id("r");
    let old_log = std::fs::read(env.log("r")).unwrap();
    let v = env.replaced(&["r", "--restart"]);
    assert_eq!(v["restart"], true);
    assert_eq!(env.state("r"), "start");
    assert_eq!(env.get("r", "notes/a"), "alpha");
    assert!(env
        .listed("r")
        .iter()
        .any(|e| e["id"] == d.as_str() && e["status"] == "in-effect"));
    let archive = env.dir("r").join("archive").join(&old_id);
    assert_eq!(
        std::fs::read(archive.join("koto-r.state.jsonl")).unwrap(),
        old_log
    );
    assert!(archive.join("template.json").exists());
    let absorbed = env
        .events("r")
        .into_iter()
        .find(|e| e["type"] == "session_absorbed")
        .unwrap();
    assert_eq!(absorbed["payload"]["restart"], true, "{absorbed:#}");
    assert_eq!(
        absorbed["payload"]["archived_log"],
        format!("archive/{old_id}/koto-r.state.jsonl")
    );
    env.advance("r");
    assert_eq!(env.state("r"), "middle");

    // --restart --template PATH starts at that template's first state.
    let other = env.root.join("other.md");
    std::fs::write(&other, OTHER).unwrap();
    let v = env.replaced(&["r", "--restart", "--template", other.to_str().unwrap()]);
    assert_eq!(v["restart"], true);
    assert_eq!(env.state("r"), "first");
    assert_eq!(env.get("r", "notes/a"), "alpha");
}

#[test]
fn a_kill_during_the_copy_leaves_the_source_and_one_after_the_seal_is_finished_by_a_rerun() {
    let env = Env::new();
    env.init("n");
    env.add("n", "notes/a", "alpha");
    env.add("n", "notes/b", "beta");
    let id = env.id("n");
    let out = env
        .cmd()
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "during-copy")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    assert_eq!(env.id("n"), id);
    env.add("n", "notes/c", "gamma");
    env.advance("n");
    assert_eq!(env.state("n"), "middle");

    // The next run sweeps the dead attempt and replaces.
    let v = env.replaced(&["n"]);
    assert_eq!(v["swept"], 1, "{v:#}");
    assert_eq!(env.get("n", "notes/c"), "gamma");

    for point in ["after-fence", "after-seal", "after-exchange"] {
        let env = Env::new();
        env.init("n");
        env.add("n", "notes/a", "alpha");
        let out = env
            .cmd()
            .args(["session", "replace", "n"])
            .env("KOTO_TEST_REPLACE_FAULT", point)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{point}: {}", text(&out));
        let v = env.replaced(&["n"]);
        assert_eq!(v["resumed"], true, "{point}: {v:#}");
        assert_eq!(env.get("n", "notes/a"), "alpha");
        assert_eq!(env.header("n")["schema_version"], 1, "{point}");
        assert!(env.dir("n_r1").is_dir(), "{point}");
        // The sealed source carries the packs marker whatever point the
        // first run died at, so decision verbs on it are stopped.
        assert!(
            env.dir("n_r1").join("ctx/koto/packs/replaced").is_file(),
            "{point}: the sealed source has no packs marker"
        );
        let staged: Vec<_> = std::fs::read_dir(env.koto_home.join("sessions"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".replace-n-"))
            .collect();
        assert!(staged.is_empty(), "{point}: staging left behind");
        env.advance("n");
    }
}

#[test]
fn two_replaces_of_one_name_one_waits_and_refuses_busy_or_names_the_winner() {
    // The loser waits on the per-name lock past --wait.
    let env = Env::new();
    env.init("n");
    let pause = env.root.join("pause-a");
    let mut a = env.std_cmd();
    a.args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("locked:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let a = a.spawn().unwrap();
    wait_for(&pause);
    refusal(&env.replace(&["n", "--wait", "1"]), "session_busy", 1);
    std::fs::remove_file(&pause).unwrap();
    let a = a.wait_with_output().unwrap();
    assert_eq!(a.status.code(), Some(0), "{}", text(&a));

    // The loser read the same cut before the winner sealed it: it exits 0
    // naming the winner.
    let env = Env::new();
    env.init("n");
    let pause = env.root.join("pause-b");
    let mut b = env.std_cmd();
    b.args(["session", "replace", "n"])
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("cut:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let b = b.spawn().unwrap();
    wait_for(&pause);
    let won = env.replaced(&["n"]);
    std::fs::remove_file(&pause).unwrap();
    let b = b.wait_with_output().unwrap();
    assert_eq!(b.status.code(), Some(0), "{}", text(&b));
    let v = parse(&b);
    assert_eq!(v["winner"]["id"], won["successor"]["id"], "{v:#}");
    assert!(!env.dir("n_r2").exists(), "the loser replaced again");
}

#[test]
fn a_removed_child_doesnt_refuse_and_the_cloud_flags_do() {
    let env = Env::new();
    env.init("n");
    env.ok(&[
        "init",
        "n.x",
        "--parent",
        "n",
        "--template",
        env.template.to_str().unwrap(),
    ]);
    let v = refusal(&env.replace(&["n"]), "replace_not_alone", 2);
    assert_eq!(v["error"]["ties"][0]["kind"], "child", "{v:#}");
    env.ok(&["session", "cleanup", "n.x"]);

    let before = env.snapshot();
    for flags in [
        &["--child-gone", "n.x"][..],
        &["--from", "/nowhere"],
        &["--trust-template"],
    ] {
        let mut args = vec!["n"];
        args.extend_from_slice(flags);
        refusal(&env.replace(&args), "replace_unsupported", 2);
    }
    assert_eq!(env.snapshot(), before, "nothing was written");

    // This machine's store is the whole truth: a child it doesn't hold was
    // removed.
    let v = env.replaced(&["n"]);
    assert!(v.get("children_gone").is_none(), "{v:#}");
}

/// The staging directories left for `name`.
fn staged(env: &Env, name: &str) -> Vec<PathBuf> {
    let prefix = format!(".replace-{name}-");
    std::fs::read_dir(env.koto_home.join("sessions"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect()
}

/// Every file of the session `name`, with its bytes, locks left out.
fn files_of(env: &Env, name: &str) -> Vec<(String, Vec<u8>)> {
    let prefix = format!("sessions/{name}/");
    env.snapshot()
        .into_iter()
        .filter(|(path, _)| path.starts_with(&prefix))
        .collect()
}

/// Start `koto session replace <args>`, held at `stage` until the returned
/// file is removed.
fn paused_at(env: &Env, stage: &str, args: &[&str]) -> (std::process::Child, PathBuf) {
    let pause = env.root.join(format!("pause-{stage}"));
    let mut cmd = env.std_cmd();
    cmd.args(["session", "replace"])
        .args(args)
        .env(
            "KOTO_TEST_REPLACE_PAUSE",
            format!("{stage}:{}", pause.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd.spawn().unwrap();
    wait_for(&pause);
    (child, pause)
}

/// Run `koto session replace <args>` and have it die right after the seal.
fn killed_after_the_seal(env: &Env, args: &[&str]) {
    let out = env
        .cmd()
        .args(["session", "replace"])
        .args(args)
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
}

/// A source with two keys, and a stranger's key value to tell apart.
fn source_with_keys(env: &Env) {
    env.init("n");
    env.add("n", "notes/a", "alpha");
    env.add("n", "notes/b", "beta");
}

fn stranger(env: &Env, name: &str) -> Vec<(String, Vec<u8>)> {
    env.init(name);
    env.add(name, "notes/a", "the stranger's");
    let files = files_of(env, name);
    assert!(!files.is_empty());
    files
}

#[test]
fn an_as_name_taken_while_the_package_is_built_refuses_before_the_seal() {
    let env = Env::new();
    source_with_keys(&env);
    let source = files_of(&env, "n");
    let (child, pause) = paused_at(&env, "locked", &["n", "--as", "new"]);
    let theirs = stranger(&env, "new");
    std::fs::remove_file(&pause).unwrap();
    let out = child.wait_with_output().unwrap();

    let v = refusal(&out, "replace_name_taken", 2);
    assert_ne!(v["error"]["sealed"], true, "{v:#}");
    assert!(staged(&env, "n").is_empty(), "staging left behind");
    assert_eq!(files_of(&env, "new"), theirs);
    assert_eq!(files_of(&env, "n"), source);

    // The source is as it was: it ticks, and is replaced under a free name.
    env.advance("n");
    let v = env.replaced(&["n", "--as", "other"]);
    assert_eq!(v["resumed"], false, "{v:#}");
    assert_eq!(env.get("other", "notes/b"), "beta");
}

/// The refusal once the source is sealed and a stranger holds `target`:
/// nothing of the stranger's changes, and the only copy of the successor is
/// kept.
fn assert_taken_after_the_seal(
    env: &Env,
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
    assert_eq!(files_of(env, target), theirs);
    let kept = staged(env, "n");
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0]
        .join(target)
        .join(format!("koto-{target}.state.jsonl"))
        .is_file());
}

#[test]
fn an_as_name_taken_after_the_seal_keeps_both_sessions_and_a_rerun_finishes() {
    // Taken between a kill and the re-run, and taken while the first run is
    // between the seal and the placement.
    for killed in [true, false] {
        let env = Env::new();
        source_with_keys(&env);
        let (theirs, out) = if killed {
            killed_after_the_seal(&env, &["n", "--as", "new"]);
            let theirs = stranger(&env, "new");
            (theirs, env.replace(&["n", "--as", "new"]))
        } else {
            let (child, pause) = paused_at(&env, "sealed", &["n", "--as", "new"]);
            let theirs = stranger(&env, "new");
            std::fs::remove_file(&pause).unwrap();
            (theirs, child.wait_with_output().unwrap())
        };
        assert_taken_after_the_seal(&env, &out, "new", &theirs);

        // Again, with the name still taken: the same refusal, nothing lost.
        let out = env.replace(&["n", "--as", "new"]);
        assert_taken_after_the_seal(&env, &out, "new", &theirs);

        // Once the name is free, the re-run finishes with the keys intact.
        env.ok(&["session", "cleanup", "new"]);
        let v = env.replaced(&["n", "--as", "new"]);
        assert_eq!(v["resumed"], true, "killed {killed}: {v:#}");
        assert_eq!(env.id("new"), v["successor"]["id"].as_str().unwrap());
        assert_eq!(env.get("new", "notes/a"), "alpha");
        assert_eq!(env.get("new", "notes/b"), "beta");
        assert_eq!(env.header("new")["schema_version"], 1);
        assert!(staged(&env, "n").is_empty(), "staging left behind");
        env.advance("new");
    }
}

#[test]
fn a_same_name_replace_never_takes_a_retaken_name_for_its_successor() {
    let env = Env::new();
    source_with_keys(&env);
    killed_after_the_seal(&env, &["n"]);
    // The sealed source is removed (cleanup refuses it without --force), and
    // another session takes its name.
    env.ok(&["session", "cleanup", "n", "--force"]);
    let theirs = stranger(&env, "n");
    let out = env.replace(&["n"]);
    assert_taken_after_the_seal(&env, &out, "n", &theirs);

    env.ok(&["session", "cleanup", "n"]);
    let v = env.replaced(&["n"]);
    assert_eq!(v["resumed"], true, "{v:#}");
    assert_eq!(env.id("n"), v["successor"]["id"].as_str().unwrap());
    assert_eq!(env.get("n", "notes/a"), "alpha");
    assert!(staged(&env, "n").is_empty(), "staging left behind");
}

#[test]
fn a_rerun_finishes_when_the_sealed_source_is_gone() {
    for args in [&["n"][..], &["n", "--as", "new"][..]] {
        let target = *args.last().unwrap();
        let env = Env::new();
        source_with_keys(&env);
        killed_after_the_seal(&env, args);
        env.ok(&["session", "cleanup", "n", "--force"]);
        let v = env.replaced(args);
        assert_eq!(v["resumed"], true, "{target}: {v:#}");
        assert_eq!(env.get(target, "notes/a"), "alpha");
        assert_eq!(env.get(target, "notes/b"), "beta");
        assert!(staged(&env, "n").is_empty(), "{target}: staging left");
    }
}

/// Killed while the sealed source is being moved aside, with the successor
/// removed since: staging holds the only copy of the sealed source, under
/// whichever name its log had reached, and a re-run moves it out.
#[test]
fn a_sealed_source_still_in_staging_is_never_swept() {
    for renamed in [false, true] {
        let env = Env::new();
        source_with_keys(&env);
        let id = env.id("n");
        let out = env
            .cmd()
            .args(["session", "replace", "n"])
            .env("KOTO_TEST_REPLACE_FAULT", "after-exchange")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86), "{}", text(&out));
        let kept = staged(&env, "n").remove(0).join("n");
        if renamed {
            std::fs::rename(
                kept.join("koto-n.state.jsonl"),
                kept.join("koto-n_r1.state.jsonl"),
            )
            .unwrap();
        }
        std::fs::remove_dir_all(env.dir("n")).unwrap();

        let out = env.replace(&["n"]);
        assert_ne!(out.status.code(), Some(0), "{renamed}: {}", text(&out));
        assert_eq!(env.id("n_r1"), id, "{renamed}: {}", text(&out));
        assert!(env.dir("n_r1").join("ctx/notes/a").is_file(), "{renamed}");
    }
}

/// Put `bytes` at `key` in `name`'s store as a start-copy or a child's copy
/// does: with no log line.
fn late_copy(env: &Env, name: &str, key: &str) -> PathBuf {
    let path = env.dir(name).join("ctx").join(key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{}").unwrap();
    path
}

/// A decision copy's arrival writes no log line, so the byte check of the
/// log can't see one that lands after the ties were checked. The areas are
/// read again under the locks, right before the seal.
#[test]
fn a_decision_copy_that_lands_while_the_package_is_built_refuses_before_the_seal() {
    for (key, area) in [
        ("koto/children/p/kid/s-1/000000000001", "koto/children"),
        (
            "koto/children-start-complete/s-0",
            "koto/children-start-complete",
        ),
        ("koto/children-start-owed/s-0", "koto/children-start-owed"),
    ] {
        let env = Env::new();
        source_with_keys(&env);
        let (child, pause) = paused_at(&env, "locked", &["n"]);
        let copy = late_copy(&env, "n", key);
        let source = files_of(&env, "n");
        std::fs::remove_file(&pause).unwrap();
        let out = child.wait_with_output().unwrap();

        let v = refusal(&out, "replace_not_alone", 2);
        assert_eq!(v["error"]["stage"], "sealing", "{v:#}");
        assert_ne!(v["error"]["sealed"], true, "{v:#}");
        let said = v.to_string();
        assert!(said.contains(&format!("\"area\":\"{area}\"")), "{v:#}");
        assert_eq!(said.matches("\"kind\":\"copies\"").count(), 1, "{v:#}");
        assert!(staged(&env, "n").is_empty(), "staging left behind");
        assert_eq!(files_of(&env, "n"), source, "the source changed");

        // The source is as it was: it ticks, and is replaced once the copy
        // is gone.
        env.advance("n");
        std::fs::remove_file(copy).unwrap();
        env.replaced(&["n"]);
    }
}

// ---- names and paths the log holds ----

/// Change `name`'s log line by line.
fn edit_log(env: &Env, name: &str, change: impl Fn(&mut Value)) {
    let mut out = String::new();
    for line in std::fs::read_to_string(env.log(name)).unwrap().lines() {
        let mut v: Value = serde_json::from_str(line).unwrap();
        change(&mut v);
        out += &format!("{v}\n");
    }
    std::fs::write(env.log(name), out).unwrap();
}

/// A replace that is refused with a message holding `names`, and leaves the
/// store, and the files beside it, as they were.
fn refused_whole(env: &Env, args: &[&str], names: &str) {
    let everything = || {
        let mut out = Vec::new();
        walk(&env.root, &env.root, &mut out);
        out.into_iter()
            .filter(|(rel, _)| !rel.starts_with("koto-home/"))
            .map(|(rel, _)| rel)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (before, beside) = (env.snapshot(), everything());
    let out = env.replace(args);
    let said = text(&out);
    assert_ne!(out.status.code(), Some(0), "{said}");
    assert!(said.contains(names), "{said}");
    assert_eq!(env.snapshot(), before, "{said}");
    assert_eq!(everything(), beside, "{said}");
}

#[test]
fn a_recorded_template_in_a_session_folder_refuses_and_leaves_no_successor() {
    let env = Env::new();
    for name in ["n", "other"] {
        env.init(name);
    }
    env.advance("n");
    let recorded = env.events("n")[0]["payload"]["template_path"].clone();
    // The same bytes, so the header's hash still matches them.
    let bytes = std::fs::read_to_string(recorded.as_str().unwrap()).unwrap();
    env.add("other", "note.json", &bytes);
    let planted = env.dir("other").join("ctx/note.json");
    edit_log(&env, "n", |v| {
        if v["type"] == "workflow_initialized" {
            v["payload"]["template_path"] = serde_json::json!(planted);
        }
    });
    refused_whole(&env, &["n"], planted.to_str().unwrap());
    refused_whole(&env, &["n", "--restart"], planted.to_str().unwrap());
}

#[test]
fn a_context_key_that_cant_be_a_file_name_refuses_a_local_replace() {
    let env = Env::new();
    env.init("n");
    env.add("n", "note", "alpha");
    // The log's hash and size match the file the name leads to.
    std::fs::write(env.koto_home.join("sessions/away"), "alpha").unwrap();
    edit_log(&env, "n", |v| {
        if v["type"] == "context_added" {
            v["payload"]["key"] = serde_json::json!("../../away");
        }
    });
    refused_whole(&env, &["n", "--as", "m"], "../../away");
}

#[test]
fn a_session_id_that_cant_be_a_folder_name_refuses_a_restart() {
    let env = Env::new();
    env.init("n");
    env.advance("n");
    edit_log(&env, "n", |v| {
        if v.get("session_id").is_some() {
            v["session_id"] = serde_json::json!("../../../away");
        }
    });
    refused_whole(&env, &["n", "--restart"], "archive/../../../away");
}

#[test]
fn an_absorbed_id_that_cant_be_a_folder_name_refuses_a_local_replace() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.advance("n");
    let away = env.root.join("private");
    std::fs::create_dir_all(&away).unwrap();
    std::fs::write(away.join("note"), "outside the store").unwrap();
    // A first replace gives a real absorbed entry to edit.
    assert_eq!(env.replace(&["n"]).status.code(), Some(0));
    let away = away.to_str().unwrap();
    edit_log(&env, "n", |v| {
        if v.get("absorbed").is_some_and(|a| a.is_array()) {
            v["absorbed"][0]["session_id"] = json!(away);
        }
    });
    refused_whole(&env, &["n"], away);
}

/// The recorder's id names the folder a late record is carried into.
#[test]
fn a_recorder_id_that_cant_be_a_folder_name_stops_a_late_carry() {
    let env = Env::new();
    env.init("n");
    env.init("m");
    env.advance("n");
    let old_id = env.id("n");
    let own_id = env.id("m");
    let out = env
        .cmd()
        .args(["session", "replace", "n"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let away = env.root.join("away");
    let set_id = |id: &str| {
        edit_log(&env, "m", |v| {
            if v.get("session_id").is_some() {
                v["session_id"] = json!(id);
            }
        })
    };
    set_id(away.to_str().unwrap());
    let aimed = env.dir("m").join("ctx/koto/aimed").join(&old_id);
    std::fs::create_dir_all(&aimed).unwrap();
    std::fs::write(aimed.join("late"), "a record").unwrap();
    let out = env.replace(&["n"]);
    let said = text(&out);
    assert_ne!(out.status.code(), Some(0), "{said}");
    assert!(
        said.contains("session 'm'") && said.contains("session id"),
        "{said}"
    );
    assert!(!away.exists(), "{said}");
    // Once that session's log is right the same command finishes.
    set_id(&own_id);
    let out = env.replace(&["n"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let copies = env.dir("n").join("ctx/koto/copies").join(&own_id);
    assert_eq!(
        std::fs::read_to_string(copies.join("late")).unwrap(),
        "a record"
    );
}

/// A key in the log that leads out of the session's folder is refused before
/// anything is read: the answer is the same with a file there and without.
/// A changed file under an ordinary key is refused without its size or hash.
#[test]
fn a_logged_key_that_leads_outside_the_session_is_refused_unread() {
    let env = Env::new();
    let template = env.template.to_str().unwrap().to_string();
    let log_of = |name: &str| {
        env.koto_home
            .join(format!("sessions/{name}/koto-{name}.state.jsonl"))
    };
    for (i, key) in [
        "../../../../outside/note.txt",
        "notes/../../../../../outside/note.txt",
        "ABS",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("s{i}");
        env.ok(&["init", &name, "--template", &template]);
        let note = env.root.join("outside/note.txt");
        let key = key.replace("ABS", note.to_str().unwrap());
        let log = log_of(&name);
        let before = std::fs::read_to_string(&log).unwrap();
        let added = json!({
            "seq": before.lines().count(),
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "context_added",
            "payload": {"key": key, "hash": "0".repeat(64), "size": 1},
        });
        std::fs::write(&log, format!("{before}{added}\n")).unwrap();
        let logged = std::fs::read(&log).unwrap();

        let _ = std::fs::remove_dir_all(env.root.join("outside"));
        let without = env.run(&["session", "replace", &name]);
        std::fs::create_dir_all(env.root.join("outside")).unwrap();
        std::fs::write(&note, "thirty one bytes of other text\n").unwrap();
        let with = env.run(&["session", "replace", &name]);

        assert_eq!(with.status.code(), Some(3), "{with:?}");
        assert_eq!(with.stdout, without.stdout, "{key}");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&with.stdout),
            String::from_utf8_lossy(&with.stderr)
        );
        assert!(said.contains(&format!("session '{name}'")), "{said}");
        assert!(said.contains(&key), "{said}");
        assert!(
            !said.contains("context add") && !said.contains("bytes"),
            "{said}"
        );
        assert_eq!(std::fs::read(&log).unwrap(), logged, "{key}");
    }

    env.ok(&["init", "own", "--template", &template]);
    let value = env.root.join("value");
    std::fs::write(&value, "first").unwrap();
    let value = value.to_str().unwrap();
    env.ok(&["context", "add", "own", "note", "--from-file", value]);
    std::fs::write(env.koto_home.join("sessions/own/ctx/note"), "changed").unwrap();
    let out = env.run(&["session", "replace", "own"]);
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(out.status.code(), Some(3), "{said}");
    assert!(said.contains("'own'") && said.contains("'note'"), "{said}");
    assert!(!said.contains("bytes") && !said.contains("SHA"), "{said}");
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
/// passed it up to `director`, and it was closed. `manager` and `worker` can
/// then each be replaced. Returns `worker`'s and `manager`'s ids.
fn passed_up(env: &Env, closed: Closed) -> (String, String) {
    env.init("director");
    env.ok(&[
        "init",
        "manager",
        "--template",
        env.template.to_str().unwrap(),
        "--dispatched-by",
        "director",
    ]);
    env.init("worker");
    let q = env.ask("worker", "manager");
    env.ok(&[
        "decisions",
        "readdress",
        "worker",
        &q,
        "--in",
        "manager",
        "--to",
        "session:director",
        "--by",
        "session",
        "--reason",
        "up",
    ]);
    let close: &[&str] = match closed {
        Closed::Answered => &["answer", "worker", &q, "--in", "director", "--text", "a"],
        Closed::ByRaiser => &["moot", "worker", &q, "--in", "worker"],
    };
    let mut args = vec!["decisions"];
    args.extend(close);
    args.extend(["--by", "session", "--reason", "r"]);
    env.ok(&args);
    (env.id("worker"), env.id("manager"))
}

/// The one record `session` holds aimed at the session id `target`.
fn aimed_file(env: &Env, session: &str, target: &str) -> PathBuf {
    let dir = env.dir(session).join("ctx/koto/aimed").join(target);
    let files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| !p.to_string_lossy().ends_with(".lock"))
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    files[0].clone()
}

/// The files under `session`'s `koto/copies/`, as `<folder>/<name>`, with
/// their bytes.
fn copies(session_dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let root = session_dir.join("ctx/koto/copies");
    let mut out = Vec::new();
    if root.is_dir() {
        walk(&root, &root, &mut out);
    }
    out.retain(|(rel, _)| !rel.ends_with(".lock"));
    out.into_iter().collect()
}

/// Of those, the copies of `record`, under whatever name: the worker's own
/// sealed predecessor leaves copies too.
fn copies_of(session_dir: &Path, record: &str) -> Vec<Vec<u8>> {
    copies(session_dir)
        .into_iter()
        .filter(|(rel, _)| rel.split('/').nth(1).unwrap().starts_with(record))
        .map(|(_, bytes)| bytes)
        .collect()
}

fn unreadable(env: &Env, name: &str) -> Vec<Value> {
    let mut found = env.listed(name);
    found.retain(|d| d["status"] == "unreadable");
    found
}

/// How many pass-ups `name` lists.
fn pass_ups(env: &Env, name: &str) -> usize {
    env.listed(name)
        .iter()
        .filter(|d| d["decision"]["kind"] == "readdress")
        .count()
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// `<record>.<the start of its bytes' SHA-256>`, where a copy goes whose
/// place another has.
fn beside(record: &str, bytes: &[u8]) -> String {
    let hex = koto::session::sync_stamp::sha256_hex(bytes);
    format!("{record}.{}", &hex[..12])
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

/// `worker` holds an entry koto can't read, so the next replace refuses it
/// and changes nothing.
fn refuses_the_next(env: &Env) {
    let before = copies(&env.dir("worker"));
    let out = env.replace(&["worker"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("replace_not_alone"), "{}", text(&out));
    assert_eq!(copies(&env.dir("worker")), before);
}

/// Two sessions that share a question can both be replaced, in either
/// order: the pass-up is listed once and nothing is unreadable (koto#1234).
#[test]
fn replacing_two_sessions_that_share_a_question_keeps_its_pass_up_readable() {
    for (closed, order) in [
        (Closed::Answered, vec!["manager", "worker"]),
        (Closed::Answered, vec!["worker", "manager"]),
        // The worker's second replace meets the manager's successor.
        (Closed::ByRaiser, vec!["manager", "worker", "worker"]),
        (Closed::ByRaiser, vec!["worker", "manager", "worker"]),
    ] {
        let env = Env::new();
        let (_, manager) = passed_up(&env, closed);
        for name in &order {
            env.replaced(&[name]);
        }
        let case = format!("{closed:?} {order:?}");
        assert_eq!(unreadable(&env, "worker"), Vec::<Value>::new(), "{case}");
        assert_eq!(pass_ups(&env, "worker"), 1, "{case}");
        let held = copies(&env.dir("worker"));
        assert!(
            held.keys().any(|k| k.starts_with(&format!("{manager}/"))),
            "{case}: {:?}",
            held.keys()
        );
    }
}

/// The manager's sealed source is gone, so only its successor still holds
/// the pass-up, which names the earlier id.
#[test]
fn a_record_only_the_recorders_successor_holds_is_filed_under_the_id_it_names() {
    let env = Env::new();
    let (worker, manager) = passed_up(&env, Closed::Answered);
    env.replaced(&["manager"]);
    std::fs::remove_dir_all(env.dir("manager_r1")).unwrap();
    let record = file_name(&aimed_file(&env, "manager", &worker));
    env.replaced(&["worker"]);
    assert_eq!(unreadable(&env, "worker"), Vec::<Value>::new());
    assert_eq!(pass_ups(&env, "worker"), 1);
    assert!(copies(&env.dir("worker")).contains_key(&format!("{manager}/{record}")));
}

/// Stop a replace of `worker` just after the seal, change what its staged
/// successor holds with `change`, given its directory, and finish it.
fn late(env: &Env, change: impl Fn(&Path)) -> std::process::Output {
    let out = env
        .cmd()
        .args(["session", "replace", "worker"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let staging = staged(env, "worker");
    assert_eq!(staging.len(), 1, "{staging:?}");
    change(&staging[0].join("worker"));
    let out = env.replace(&["worker"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    out
}

/// Records the successor didn't have at the seal are filed the same way.
#[test]
fn a_record_that_arrives_after_the_seal_is_filed_under_the_id_it_names() {
    let env = Env::new();
    let (_, manager) = passed_up(&env, Closed::Answered);
    env.replaced(&["manager"]);
    late(&env, |succ| {
        std::fs::remove_dir_all(succ.join("ctx/koto/copies")).unwrap()
    });
    assert_eq!(unreadable(&env, "worker"), Vec::<Value>::new());
    assert_eq!(pass_ups(&env, "worker"), 1);
    assert!(copies(&env.dir("worker"))
        .keys()
        .any(|k| k.starts_with(&format!("{manager}/"))));
}

/// A record koto can't read is carried over unchanged, stays listed as
/// unreadable at the successor, and the command's output names it: damaged
/// bytes, and a record naming a session its recorder never was.
#[test]
fn a_record_that_cant_be_read_is_carried_unchanged_listed_and_named() {
    for damage in ["not a record", "another session"] {
        let env = Env::new();
        let (worker, _) = passed_up(&env, Closed::ByRaiser);
        env.replaced(&["manager"]);
        std::fs::remove_dir_all(env.dir("manager_r1")).unwrap();
        let file = aimed_file(&env, "manager", &worker);
        let record = file_name(&file);
        let bytes = if damage == "not a record" {
            damage.as_bytes().to_vec()
        } else {
            let mut body: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            body["session"]["id"] = json!("other-session-id");
            serde_json::to_vec(&body).unwrap()
        };
        std::fs::write(&file, &bytes).unwrap();
        let now = env.id("manager");
        let out = env.replace(&["worker"]);
        assert_eq!(out.status.code(), Some(0), "{damage}: {}", text(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let named = format!("record {record} of session 'manager' can't be read");
        assert_eq!(said.matches(&named).count(), 1, "{damage}: {said}");
        let held = copies(&env.dir("worker"));
        assert_eq!(
            held.get(&format!("{now}/{record}")),
            Some(&bytes),
            "{damage}: {:?}",
            held.keys()
        );
        assert_eq!(unreadable(&env, "worker").len(), 1, "{damage}");
        refuses_the_next(&env);
    }
}

/// One of the manager's two sessions holds a damaged copy of the pass-up
/// and the other a sound one. The pass-up stays readable, and the damaged
/// copy stays listed, whichever it is. A replace stopped after its seal and
/// run again files them under the same names.
#[test]
fn a_damaged_and_a_sound_copy_of_one_record_are_both_kept() {
    for (damaged, stopped) in [
        ("manager_r1", false),
        ("manager_r1", true),
        ("manager", false),
        ("manager", true),
    ] {
        let env = Env::new();
        let (worker, old) = passed_up(&env, Closed::ByRaiser);
        env.replaced(&["manager"]);
        let file = aimed_file(&env, damaged, &worker);
        let record = file_name(&file);
        let sound = std::fs::read(&file).unwrap();
        std::fs::write(&file, "damaged").unwrap();
        let kept = if damaged == "manager_r1" {
            format!("{old}/{}", beside(&record, b"damaged"))
        } else {
            format!("{}/{record}", env.id("manager"))
        };
        let expected: std::collections::BTreeMap<String, Vec<u8>> = [
            (format!("{old}/{record}"), sound),
            (kept.clone(), b"damaged".to_vec()),
        ]
        .into();
        let out = if stopped {
            late(&env, |_| {})
        } else {
            env.replace(&["worker"])
        };
        assert_eq!(out.status.code(), Some(0), "{damaged}: {}", text(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let at = |rel: &str| format!("{}/ctx/koto/copies/{rel}", env.dir("worker").display());
        assert!(said.contains(&at(&kept)), "{damaged}: {said}");
        if damaged == "manager_r1" {
            assert!(
                said.contains(&format!(
                    "{} and {}; koto uses the first",
                    at(&format!("{old}/{record}")),
                    at(&kept)
                )),
                "{said}"
            );
            assert!(said.contains("may say they can't decide"), "{said}");
            assert!(
                said.contains("can refuse to replace the session again while both are there"),
                "{said}"
            );
        }
        assert_eq!(copies(&env.dir("worker")), expected, "{damaged} {stopped}");
        assert_eq!(pass_ups(&env, "worker"), 1, "{damaged}");
        assert_eq!(unreadable(&env, "worker").len(), 1, "{damaged}");
        refuses_the_next(&env);
    }
}

/// The successor holds the damaged copy at the seal and the sound one comes
/// after it: the sound one takes the place and the damaged one moves beside.
#[test]
fn a_sound_record_that_arrives_after_a_damaged_copy_takes_its_place() {
    let env = Env::new();
    let (worker, old) = passed_up(&env, Closed::ByRaiser);
    env.replaced(&["manager"]);
    let file = aimed_file(&env, "manager", &worker);
    let record = file_name(&file);
    let sound = std::fs::read(&file).unwrap();
    late(&env, |succ| {
        let place = succ.join("ctx/koto/copies").join(&old).join(&record);
        assert_eq!(std::fs::read(&place).unwrap(), sound);
        std::fs::write(&place, "damaged").unwrap();
    });
    let expected: std::collections::BTreeMap<String, Vec<u8>> = [
        (format!("{old}/{record}"), sound),
        (
            format!("{old}/{}", beside(&record, b"damaged")),
            b"damaged".to_vec(),
        ),
    ]
    .into();
    assert_eq!(copies(&env.dir("worker")), expected);
    assert_eq!(pass_ups(&env, "worker"), 1);
    assert_eq!(unreadable(&env, "worker").len(), 1);
}

/// After the seal, a record that can't be compared with what the successor
/// holds, or can't be written there, holds up nothing. The output says it
/// wasn't checked, and not that anything was carried or kept.
#[test]
fn a_record_that_cant_be_carried_after_the_seal_is_named() {
    for fails in ["comparing", "writing"] {
        let env = Env::new();
        let (worker, old) = passed_up(&env, Closed::ByRaiser);
        let record = file_name(&aimed_file(&env, "manager", &worker));
        let out = late(&env, |succ| {
            let folder = succ.join("ctx/koto/copies").join(&old);
            let place = folder.join(&record);
            if fails == "comparing" {
                std::fs::remove_file(&place).unwrap();
                std::fs::create_dir(&place).unwrap();
            } else {
                // The damaged copy can't move to where a folder is.
                std::fs::write(&place, "damaged").unwrap();
                std::fs::create_dir(folder.join(beside(&record, b"damaged"))).unwrap();
            }
        });
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let line = unchecked(&format!("ctx/koto/aimed/{worker}/{record}"));
        says_only(&said, &line, fails);
        let held: Vec<Vec<u8>> = copies(&env.dir("worker")).into_values().collect();
        let left: &[&[u8]] = if fails == "comparing" {
            &[]
        } else {
            &[b"damaged"]
        };
        assert_eq!(held, left, "{fails}");
    }
}

/// A record filed under one of the worker's ids and aimed at another is
/// unreadable at its recorder, and stays so at the worker's successor,
/// whether or not the recorder was replaced.
#[test]
fn a_record_filed_under_an_id_it_isnt_aimed_at_stays_unreadable() {
    for replaced in [false, true] {
        let env = Env::new();
        let (first, _) = passed_up(&env, Closed::ByRaiser);
        if replaced {
            env.replaced(&["manager"]);
            std::fs::remove_dir_all(env.dir("manager_r1")).unwrap();
        }
        env.replaced(&["worker"]);
        // Only the misfiled record is left for the next successor.
        std::fs::remove_dir_all(env.dir("worker").join("ctx/koto/copies")).unwrap();
        let file = aimed_file(&env, "manager", &first);
        let record = file_name(&file);
        let bytes = std::fs::read(&file).unwrap();
        let under = env
            .dir("manager")
            .join("ctx/koto/aimed")
            .join(env.id("worker"));
        std::fs::create_dir_all(&under).unwrap();
        std::fs::rename(&file, under.join(&record)).unwrap();

        let out = env.replace(&["worker"]);
        assert_eq!(out.status.code(), Some(0), "{replaced}: {}", text(&out));
        let counts = |name: &str| (pass_ups(&env, name), unreadable(&env, name).len());
        assert_eq!(counts("manager"), (0, 1), "{replaced}");
        assert_eq!(counts("worker"), counts("manager"), "{replaced}");
        let held = copies_of(&env.dir("worker"), &record);
        assert_eq!(held, [bytes], "{replaced}");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let named = format!("record {record} of session 'manager' can't be read");
        assert_eq!(said.matches(&named).count(), 1, "{replaced}: {said}");
    }
}

/// When the successor holds a copy from before, a record that can't be
/// opened now is named the same way: the two weren't compared.
#[cfg(unix)]
#[test]
fn a_record_that_cant_be_opened_but_was_copied_before_is_named() {
    for earlier in [false, true] {
        let env = Env::new();
        let (worker, _) = passed_up(&env, Closed::ByRaiser);
        let file = aimed_file(&env, "manager", &worker);
        let record = file_name(&file);
        let link = || {
            let away = env.root.join("away");
            std::fs::rename(&file, &away).unwrap();
            std::os::unix::fs::symlink(&away, &file).unwrap();
        };
        let out = if earlier {
            env.replaced(&["worker"]);
            link();
            env.replace(&["worker"])
        } else {
            late(&env, |_| link())
        };
        assert_eq!(out.status.code(), Some(0), "{earlier}: {}", text(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        let line = unchecked(&format!("ctx/koto/aimed/{worker}/{record}"));
        says_only(&said, &line, &format!("earlier id: {earlier}"));
        assert_eq!(pass_ups(&env, "worker"), 1, "{earlier}");
        assert_eq!(copies_of(&env.dir("worker"), &record).len(), 1, "{earlier}");
    }
}

/// A symbolic link or a folder in a record's place, a record with no read
/// permission and a folder of records that can't be listed hold up nothing.
/// Each is named once with where it is, whichever of the worker's ids it is
/// filed under.
#[cfg(unix)]
#[test]
fn a_record_or_folder_that_cant_be_opened_is_named_and_the_replace_goes_on() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let allow = |file: &Path, mode: u32| {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    for (what, earlier) in [
        ("link", false),
        ("link", true),
        ("no permission", false),
        ("no permission", true),
        ("a folder in its place", false),
        ("a folder in its place", true),
        ("the folder of records", false),
        ("the folder of records", true),
    ] {
        let case = format!("{what}, earlier id: {earlier}");
        let env = Env::new();
        let (worker, _) = passed_up(&env, Closed::ByRaiser);
        if earlier {
            env.replaced(&["worker"]);
            std::fs::remove_dir_all(env.dir("worker").join("ctx/koto/copies")).unwrap();
        }
        let file = aimed_file(&env, "manager", &worker);
        let record = file_name(&file);
        let folder = file.parent().unwrap().to_path_buf();
        let away = env.root.join("away");
        let mut at = format!("ctx/koto/aimed/{worker}/{record}");
        match what {
            "link" => {
                std::fs::rename(&file, &away).unwrap();
                symlink(&away, &file).unwrap();
            }
            "no permission" => {
                allow(&file, 0o000);
                if std::fs::read(&file).is_ok() {
                    eprintln!("skipped ({case}): this user, root say, reads the file anyway");
                    continue;
                }
            }
            "a folder in its place" => {
                std::fs::rename(&file, &away).unwrap();
                std::fs::create_dir(&file).unwrap();
            }
            _ => {
                // A file where the folder was, so it can't be listed.
                std::fs::rename(&folder, &away).unwrap();
                std::fs::write(&folder, "").unwrap();
                at = format!("ctx/koto/aimed/{worker}");
            }
        }
        let out = env.replace(&["worker"]);
        if what == "no permission" {
            allow(&file, 0o600);
        }
        assert_eq!(out.status.code(), Some(0), "{case}: {}", text(&out));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        says_only(&said, &unchecked(&at), &case);
        assert!(copies_of(&env.dir("worker"), &record).is_empty(), "{case}");
    }
}

/// A record under an id the worker held earlier is looked at once, before
/// the seal. One that can't be opened is named then, so a run that stops
/// after the seal has said it.
#[cfg(unix)]
#[test]
fn a_record_that_cant_be_opened_is_named_by_a_run_that_stops_after_the_seal() {
    let env = Env::new();
    let (worker, _) = passed_up(&env, Closed::ByRaiser);
    env.replaced(&["worker"]);
    let file = aimed_file(&env, "manager", &worker);
    let record = file_name(&file);
    let away = env.root.join("away");
    std::fs::rename(&file, &away).unwrap();
    std::os::unix::fs::symlink(&away, &file).unwrap();
    let out = env
        .cmd()
        .args(["session", "replace", "worker"])
        .env("KOTO_TEST_REPLACE_FAULT", "after-seal")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let line = unchecked(&format!("ctx/koto/aimed/{worker}/{record}"));
    says_only(&said, &line, "stopped after the seal");
    assert_eq!(env.replaced(&["worker"])["resumed"], true);
}

/// A damaged record the build carried is named when the step after the seal
/// can no longer read the session that holds it.
#[test]
fn a_damaged_record_is_named_when_its_session_cant_be_read_after_the_seal() {
    let env = Env::new();
    let (worker, manager) = passed_up(&env, Closed::ByRaiser);
    let file = aimed_file(&env, "manager", &worker);
    let record = file_name(&file);
    std::fs::write(&file, "damaged").unwrap();
    let (child, go) = paused_at(&env, "sealed", &["worker"]);
    std::fs::write(env.log("manager"), "damaged").unwrap();
    std::fs::remove_file(&go).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    let rel = format!("{manager}/{record}");
    let at = env.dir("worker").join("ctx/koto/copies").join(&rel);
    let line = format!(
        "record {record} of session 'manager' can't be read; it is carried over unchanged and \
         stays listed as unreadable ({})\n",
        at.display()
    );
    says_only(&said, &line, "session unreadable after the seal");
    assert_eq!(
        copies(&env.dir("worker")).get(&rel).map(Vec::as_slice),
        Some(&b"damaged"[..])
    );
}

/// Two copies koto can read that differ are both kept, and a replace
/// stopped after its seal and run again adds no third.
#[test]
fn two_sound_copies_that_differ_are_both_kept() {
    let env = Env::new();
    let (worker, old) = passed_up(&env, Closed::ByRaiser);
    env.replaced(&["manager"]);
    let file = aimed_file(&env, "manager_r1", &worker);
    let record = file_name(&file);
    let mut body: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    body["reason"] = json!("another reason");
    std::fs::write(&file, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = late(&env, |_| {});
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        said.contains(&format!(
            "two copies of record {record} of session id {old} differ"
        )),
        "{said}"
    );
    let held = copies(&env.dir("worker"));
    assert_eq!(held.len(), 2, "{:?}", held.keys());
    assert!(held.contains_key(&format!("{old}/{record}")));
    assert_eq!(pass_ups(&env, "worker"), 1);
    assert_eq!(unreadable(&env, "worker").len(), 1);
    refuses_the_next(&env);
}
