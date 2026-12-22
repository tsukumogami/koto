//! `koto session list --execution-dir`, `--state` and `--steps`, driven
//! through the real binary against sessions koto itself created, in a
//! scratch HOME. The cloud cases run against the in-process fake S3
//! endpoint.

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/project_trust.rs"]
mod project_trust;

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use fake_s3::FakeS3;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// `start` waits for `go`; `yes` reaches the success terminal `done`, `fail`
/// the failure terminal `failed`.
const TEMPLATE: &str = r#"---
name: list-state
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes", "fail"]
    transitions:
      - target: done
        when:
          go: "yes"
      - target: failed
        when:
          go: "fail"
  done:
    terminal: true
  failed:
    terminal: true
    failure: true
---

## start

Start.

## done

Done.

## failed

Failed.
"#;

struct Env {
    _tmp: TempDir,
    home: PathBuf,
    cache: PathBuf,
    root: PathBuf,
    template: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let cache = root.join("cache");
        for d in [&home, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("list-state.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        Env {
            _tmp: tmp,
            home,
            cache,
            root,
            template,
        }
    }

    /// A directory under the scratch root, created and canonical.
    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.root.join(rel);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(d).unwrap()
    }

    fn cmd(&self, cwd: &Path) -> Command {
        let mut cmd = koto_command::koto();
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_WORKFLOWS_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("KOTO_ANCHOR")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env_remove("KOTO_DISPATCHER_PREFIX");
        // Nothing of the host's session settings (its backend among them)
        // reaches the run.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("KOTO_SESSION_") {
                cmd.env_remove(name);
            }
        }
        cmd
    }

    fn koto(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        self.cmd(cwd).args(args).output().unwrap()
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> Value {
        let out = self.koto(cwd, args);
        assert!(
            out.status.success(),
            "koto {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    fn init(&self, cwd: &Path, name: &str) {
        self.ok(
            cwd,
            &["init", name, "--template", self.template.to_str().unwrap()],
        );
    }

    fn next(&self, cwd: &Path, name: &str, go: &str) {
        let data = format!("{{\"go\": \"{go}\"}}");
        self.ok(cwd, &["next", name, "--with-data", &data, "--no-cleanup"]);
    }

    fn state_path(&self, name: &str) -> PathBuf {
        self.home
            .join(".koto/sessions")
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    fn list(&self, args: &[&str]) -> Value {
        let mut all = vec!["session", "list"];
        all.extend_from_slice(args);
        self.ok(&self.root, &all)
    }
}

fn names(rows: &Value) -> Vec<String> {
    let mut names: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

/// Point `w` at a cloud backend on `s3`'s bucket and trust it.
fn cloud_workspace(env: &Env, s3: &FakeS3, bucket: &str, w: &Path) {
    std::fs::create_dir_all(w.join(".koto")).unwrap();
    std::fs::write(
        w.join(".koto/config.toml"),
        format!(
            "[session]\nbackend = \"cloud\"\n\n[session.cloud]\nendpoint = {:?}\n\
             bucket = {:?}\nregion = \"us-east-1\"\npath_style = true\n",
            s3.endpoint(),
            bucket
        ),
    )
    .unwrap();
    project_trust::trust(&env.home.join(".koto"), w);
}

/// The workspace prefix the cloud backend keys `w`'s sessions under.
fn bucket_prefix(w: &Path) -> String {
    let digest = Sha256::digest(w.to_string_lossy().as_bytes());
    hex::encode(digest)[..16].to_string()
}

fn row<'a>(rows: &'a Value, id: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no row {id} in {rows}"))
}

#[test]
fn execution_dir_matches_whole_path_components() {
    let env = Env::new();
    let b = env.dir("x/a/b");
    let c = env.dir("x/a/b/c");
    let bc = env.dir("x/a/bc");
    env.init(&b, "in-b");
    env.init(&c, "in-c");
    env.init(&bc, "in-bc");

    let arg = b.to_str().unwrap().to_string();
    let out = env.list(&["--execution-dir", &arg]);
    assert_eq!(names(&out["sessions"]), vec!["in-b", "in-c"]);
    assert_eq!(out["excluded_remote_only"], 0);

    // A trailing slash gives the same answer.
    let slashed = format!("{arg}/");
    let out = env.list(&["--execution-dir", &slashed]);
    assert_eq!(names(&out["sessions"]), vec!["in-b", "in-c"]);

    // A symlink to the directory resolves to it.
    let link = env.root.join("link-to-b");
    std::os::unix::fs::symlink(&b, &link).unwrap();
    let out = env.list(&["--execution-dir", link.to_str().unwrap()]);
    assert_eq!(names(&out["sessions"]), vec!["in-b", "in-c"]);

    // A directory that doesn't exist here is matched as given.
    let out = env.list(&["--execution-dir", "/no/such/dir/for/koto"]);
    assert!(out["sessions"].as_array().unwrap().is_empty());

    // `/` matches every session.
    let out = env.list(&["--execution-dir", "/"]);
    assert_eq!(names(&out["sessions"]), vec!["in-b", "in-bc", "in-c"]);
}

#[test]
fn filtered_rows_carry_state_for_every_status() {
    let env = Env::new();
    let w = env.dir("work");
    env.init(&w, "running");
    env.init(&w, "succeeded");
    env.next(&w, "succeeded", "yes");
    env.init(&w, "failed");
    env.next(&w, "failed", "fail");
    env.init(&w, "cancelled");
    env.ok(&w, &["cancel", "cancelled"]);
    env.init(&w, "broken");

    // Break the log after the header: a line that isn't an event, followed
    // by a valid one, so the read refuses the log but the header still parses.
    let path = env.state_path("broken");
    let text = std::fs::read_to_string(&path).unwrap();
    let last = text.lines().last().unwrap().to_string();
    std::fs::write(&path, format!("{text}not an event\n{last}\n")).unwrap();

    let out = env.list(&["--execution-dir", w.to_str().unwrap()]);
    let rows = &out["sessions"];
    let expect = |id: &str, status: &str, state: Value, failure: bool| {
        let r = row(rows, id);
        assert_eq!(r["status"], status, "{id}: {r}");
        assert_eq!(r["state"], state, "{id}: {r}");
        assert_eq!(r["failure"], failure, "{id}: {r}");
        assert_eq!(r["execution_dir"], w.to_str().unwrap(), "{id}: {r}");
        assert!(
            r["session_id"].as_str().is_some_and(|s| !s.is_empty()),
            "{id}: {r}"
        );
    };
    expect("running", "running", Value::from("start"), false);
    expect("succeeded", "terminal", Value::from("done"), false);
    expect("failed", "terminal", Value::from("failed"), true);
    expect("cancelled", "cancelled", Value::from("start"), false);
    expect("broken", "unreadable", Value::Null, false);
    for id in ["running", "succeeded", "failed", "cancelled"] {
        assert!(row(rows, id)["finished_at"].is_string(), "{id}");
    }
}

#[test]
fn state_without_a_filter_keeps_the_array_shape() {
    let env = Env::new();
    let w = env.dir("work");
    env.init(&w, "one");
    let rows = env.list(&["--state"]);
    assert!(rows.is_array());
    assert_eq!(row(&rows, "one")["status"], "running");
}

#[test]
fn plain_list_keeps_every_field_and_adds_two() {
    let env = Env::new();
    let w = env.dir("work");
    env.init(&w, "plain");
    let header: Value = serde_json::from_str(
        std::fs::read_to_string(env.state_path("plain"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();

    let rows = env.list(&[]);
    let r = row(&rows, "plain");
    let mut keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "created_at",
            "execution_dir",
            "id",
            "parent_workflow",
            "session_id",
            "template_hash",
            "template_source_status",
        ]
    );
    assert_eq!(r["created_at"], header["created_at"]);
    assert_eq!(r["template_hash"], header["template_hash"]);
    assert_eq!(r["parent_workflow"], Value::Null);
    assert_eq!(r["session_id"], header["session_id"]);
    assert_eq!(r["execution_dir"], header["execution_dir"]);
}

#[test]
fn a_bucket_only_session_is_left_out_and_counted() {
    const BUCKET: &str = "koto-session-list";
    let s3 = FakeS3::start(BUCKET);
    let env = Env::new();
    let w = env.dir("ws");
    std::fs::create_dir_all(w.join(".koto")).unwrap();
    std::fs::write(
        w.join(".koto/config.toml"),
        format!(
            "[session]\nbackend = \"cloud\"\n\n[session.cloud]\nendpoint = {:?}\n\
             bucket = {:?}\nregion = \"us-east-1\"\npath_style = true\n",
            s3.endpoint(),
            BUCKET
        ),
    )
    .unwrap();
    project_trust::trust(&env.home.join(".koto"), &w);
    let prefix = {
        let digest = Sha256::digest(w.to_string_lossy().as_bytes());
        hex::encode(digest)[..16].to_string()
    };
    s3.put(
        &format!("{prefix}/remote-only/koto-remote-only.state.jsonl"),
        b"{}\n",
    );

    let mut cmd = env.cmd(&w);
    cmd.env("AWS_ACCESS_KEY_ID", "test-access-key")
        .env("AWS_SECRET_ACCESS_KEY", "test-secret-key")
        .args([
            "init",
            "local-one",
            "--template",
            env.template.to_str().unwrap(),
        ]);
    assert!(cmd.output().unwrap().status.success());

    let mut cmd = env.cmd(&w);
    cmd.env("AWS_ACCESS_KEY_ID", "test-access-key")
        .env("AWS_SECRET_ACCESS_KEY", "test-secret-key")
        .args(["session", "list", "--execution-dir", "/"]);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(names(&out["sessions"]), vec!["local-one"]);
    assert_eq!(out["excluded_remote_only"], 1);

    // Without the filter the placeholder row is listed, with null state.
    let mut cmd = env.cmd(&w);
    cmd.env("AWS_ACCESS_KEY_ID", "test-access-key")
        .env("AWS_SECRET_ACCESS_KEY", "test-secret-key")
        .args(["session", "list", "--state"]);
    let rows: Value = serde_json::from_slice(&cmd.output().unwrap().stdout).unwrap();
    let r = row(&rows, "remote-only");
    assert_eq!(r["status"], Value::Null);
    assert_eq!(r["execution_dir"], Value::Null);
}

/// One state that loops on evidence, so a session's log can grow without new
/// states.
const LOOP_TEMPLATE: &str = r#"---
name: list-loop
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      again:
        type: enum
        required: true
        values: ["yes", "no"]
    transitions:
      - target: work
        when:
          again: "yes"
      - target: done
        when:
          again: "no"
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

/// The store-scale measurement: 1,000 sessions, each a copy of one koto drove through
/// at least 20 events, listed with `--execution-dir`. Run it with
/// `cargo test --release --test session_list_test -- --ignored --nocapture`;
/// it prints the time and fails above 2 seconds.
#[test]
#[ignore]
fn a_thousand_sessions_list_with_state_in_under_two_seconds() {
    let env = Env::new();
    let w = env.dir("work");
    let template = env.root.join("list-loop.md");
    std::fs::write(&template, LOOP_TEMPLATE).unwrap();
    env.ok(
        &w,
        &["init", "seed", "--template", template.to_str().unwrap()],
    );
    for _ in 0..10 {
        env.ok(
            &w,
            &[
                "next",
                "seed",
                "--with-data",
                r#"{"again": "yes"}"#,
                "--no-cleanup",
            ],
        );
    }
    let seed = std::fs::read_to_string(env.state_path("seed")).unwrap();
    let events = seed.lines().count() - 1;
    assert!(events >= 20, "seed log has {events} events");

    let sessions = env.home.join(".koto/sessions");
    let seed_dir = sessions.join("seed");
    for i in 0..1000 {
        let name = format!("copy-{i:04}");
        let dir = sessions.join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lines = seed.lines();
        let mut header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        header["workflow"] = Value::from(name.clone());
        let mut body = serde_json::to_string(&header).unwrap();
        body.push('\n');
        for l in lines {
            body.push_str(l);
            body.push('\n');
        }
        std::fs::write(dir.join(format!("koto-{name}.state.jsonl")), body).unwrap();
        for entry in std::fs::read_dir(&seed_dir).unwrap().flatten() {
            let f = entry.file_name();
            if f.to_string_lossy().starts_with("koto-") || entry.path().is_dir() {
                continue;
            }
            std::fs::copy(entry.path(), dir.join(f)).unwrap();
        }
    }

    let started = std::time::Instant::now();
    let out = env.list(&["--execution-dir", w.to_str().unwrap()]);
    let elapsed = started.elapsed();
    assert_eq!(out["sessions"].as_array().unwrap().len(), 1001);
    println!("listed 1001 sessions with state in {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
}

/// `a` goes to `b`; `b` goes back to `a` or on to the terminal `end`.
const STEPS_TEMPLATE: &str = r#"---
name: list-steps
version: "1.0"
initial_state: a
states:
  a:
    accepts:
      go:
        type: enum
        required: true
        values: ["next"]
    transitions:
      - target: b
        when:
          go: "next"
  b:
    accepts:
      go:
        type: enum
        required: true
        values: ["back", "finish"]
    transitions:
      - target: a
        when:
          go: "back"
      - target: end
        when:
          go: "finish"
  end:
    terminal: true
---

## a

A.

## b

B.

## end

End.
"#;

impl Env {
    fn steps_template(&self) -> PathBuf {
        let path = self.root.join("list-steps.md");
        std::fs::write(&path, STEPS_TEMPLATE).unwrap();
        path
    }

    fn init_steps(&self, cwd: &Path, name: &str) {
        let template = self.steps_template();
        self.ok(
            cwd,
            &["init", name, "--template", template.to_str().unwrap()],
        );
    }

    /// The `(state, timestamp)` of every event in `name`'s log that moved
    /// it into a state, read straight from the file.
    fn state_changes(&self, name: &str) -> Vec<(String, String)> {
        std::fs::read_to_string(self.state_path(name))
            .unwrap()
            .lines()
            .skip(1)
            .filter_map(|l| {
                let e: Value = serde_json::from_str(l).ok()?;
                match e["type"].as_str()? {
                    "transitioned" | "directed_transition" | "rewound" => Some((
                        e["payload"]["to"].as_str()?.to_string(),
                        e["timestamp"].as_str()?.to_string(),
                    )),
                    _ => None,
                }
            })
            .collect()
    }
}

fn step_entries(r: &Value) -> Vec<(String, String)> {
    r["steps"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("no steps entries in {r}"))
        .iter()
        .map(|e| {
            let keys: Vec<&String> = e.as_object().unwrap().keys().collect();
            assert_eq!(keys, vec!["entered_at", "state"], "{e}");
            (
                e["state"].as_str().unwrap().to_string(),
                e["entered_at"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// RFC 3339 UTC with milliseconds: `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn is_utc_millis(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

#[test]
fn steps_follow_loops_and_rewinds_with_the_time_each_state_was_entered() {
    let env = Env::new();
    let w = env.dir("work");
    env.init_steps(&w, "looped");
    let go = |v: &str| {
        let data = format!("{{\"go\": \"{v}\"}}");
        env.ok(
            &w,
            &["next", "looped", "--with-data", &data, "--no-cleanup"],
        );
    };
    go("next");
    go("back");
    go("next");
    env.ok(&w, &["rewind", "looped"]);
    // Neither a context write nor a read moves the session, so neither is
    // an entry.
    let mut add = env.cmd(&w);
    add.args(["context", "add", "looped", "note"])
        .write_stdin("hello");
    assert!(add.output().unwrap().status.success());
    env.ok(&w, &["status", "looped"]);
    env.init_steps(&w, "fresh");

    let out = env.list(&["--execution-dir", w.to_str().unwrap(), "--steps"]);
    let looped = row(&out["sessions"], "looped");
    assert_eq!(looped["steps"]["complete"], true, "{looped}");
    assert!(looped["steps"].get("reason").is_none(), "{looped}");
    let entries = step_entries(looped);
    let states: Vec<&str> = entries.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(states, vec!["a", "b", "a", "b", "a"]);
    // Each time is the one the log records for the event that moved the
    // session there, oldest first.
    assert_eq!(entries, env.state_changes("looped"));
    assert!(entries.iter().all(|(_, t)| is_utc_millis(t)), "{entries:?}");
    assert!(entries.windows(2).all(|p| p[0].1 <= p[1].1), "{entries:?}");
    // The last entry is the row's current state.
    assert_eq!(looped["state"], "a");
    assert_eq!(looped["status"], "running");

    // A session only initialized has its initial state, entered at init.
    let fresh = row(&out["sessions"], "fresh");
    assert_eq!(fresh["steps"]["complete"], true);
    let entries = step_entries(fresh);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "a");
    assert_eq!(entries, env.state_changes("fresh"));
}

#[test]
fn steps_add_one_field_and_change_nothing_else() {
    let env = Env::new();
    let w = env.dir("work");
    env.init_steps(&w, "one");
    env.init(&w, "two");
    env.next(&w, "two", "yes");
    let dir = w.to_str().unwrap();

    let plain = env.list(&["--execution-dir", dir]);
    let mut with = env.list(&["--execution-dir", dir, "--steps"]);
    for r in with["sessions"].as_array_mut().unwrap() {
        assert!(r.as_object_mut().unwrap().remove("steps").is_some(), "{r}");
    }
    assert_eq!(plain, with);
    assert!(plain["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r.get("steps").is_none()));

    // `--state` with `--execution-dir` is the same listing.
    let stated = env.list(&["--execution-dir", dir, "--state", "--steps"]);
    let steps = env.list(&["--execution-dir", dir, "--steps"]);
    assert_eq!(stated, steps);
}

#[test]
fn steps_say_how_much_of_a_damaged_log_was_read() {
    let env = Env::new();
    let w = env.dir("work");
    for name in ["broken", "torn", "fine"] {
        env.init_steps(&w, name);
        env.ok(
            &w,
            &[
                "next",
                name,
                "--with-data",
                r#"{"go": "next"}"#,
                "--no-cleanup",
            ],
        );
    }

    // A line that isn't an event before the last: the listing reads the
    // session as unreadable, as it always has; the steps hold what came
    // before the line.
    let path = env.state_path("broken");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    let first_move = lines
        .iter()
        .position(|l| l.contains("\"evidence_submitted\""))
        .unwrap();
    lines.insert(first_move, "not an event");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();

    // A final line cut short: the listing recovers the rest, and the steps
    // say a line was lost.
    let path = env.state_path("torn");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}{{\"seq\":99,\"timest\n")).unwrap();

    let out = env.list(&["--execution-dir", w.to_str().unwrap(), "--steps"]);
    let rows = &out["sessions"];

    let broken = row(rows, "broken");
    assert_eq!(broken["status"], "unreadable");
    assert_eq!(broken["state"], Value::Null);
    assert_eq!(broken["steps"]["complete"], false, "{broken}");
    assert_eq!(broken["steps"]["reason"], "malformed_event", "{broken}");
    let entries = step_entries(broken);
    assert_eq!(entries.len(), 1, "{broken}");
    assert_eq!(entries[0].0, "a");

    let torn = row(rows, "torn");
    assert_eq!(torn["status"], "running");
    assert_eq!(torn["steps"]["complete"], false, "{torn}");
    assert_eq!(torn["steps"]["reason"], "truncated_tail", "{torn}");
    let entries = step_entries(torn);
    let states: Vec<&str> = entries.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(states, vec!["a", "b"]);
    assert_eq!(torn["state"], "b");

    let fine = row(rows, "fine");
    assert_eq!(fine["steps"]["complete"], true);
    assert_eq!(step_entries(fine), env.state_changes("fine"));
}

#[test]
fn an_anchor_row_has_no_steps() {
    let env = Env::new();
    let w = env.dir("work");
    env.ok(
        &w,
        &[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "h1",
            "--source",
            "startup",
        ],
    );
    env.init_steps(&w, "run");
    let out = env.list(&["--execution-dir", w.to_str().unwrap(), "--steps"]);
    let rows = &out["sessions"];
    let anchor = row(rows, "anchor-h1");
    assert_eq!(anchor["kind"], "anchor", "{anchor}");
    assert!(anchor.get("steps").is_none(), "{anchor}");
    assert!(row(rows, "run")["steps"]["entries"].is_array());
}

#[test]
fn steps_refusals_are_one_json_object_on_stderr() {
    let env = Env::new();
    let w = env.dir("work");
    env.init_steps(&w, "one");
    let refused = |args: &[&str], code: i32| {
        let mut all = vec!["session", "list"];
        all.extend_from_slice(args);
        let out = env.koto(&env.root, &all);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 1, "{args:?}: {stderr}");
        let body: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(body["command"], "session list", "{body}");
        body["error"].as_str().unwrap().to_string()
    };

    let error = refused(&["--steps"], 2);
    assert!(error.contains("--execution-dir"), "{error}");
    refused(&["--state", "--steps"], 2);
    refused(&["--steps", "--pinned"], 2);
    refused(&["--execution-dir", "/", "--steps", "--bogus"], 2);

    // Without `--steps` a usage error is clap's text, as before.
    let out = env.koto(&env.root, &["session", "list", "--pinned", "--state"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("error:"));

    // A store that can't be opened is exit 3: here the user config the
    // backend is chosen from doesn't parse.
    let broken = Env::new();
    std::fs::create_dir_all(broken.home.join(".koto")).unwrap();
    std::fs::write(broken.home.join(".koto/config.toml"), "not [toml\n").unwrap();
    let out = broken.koto(
        &broken.root,
        &["session", "list", "--execution-dir", "/", "--steps"],
    );
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let body: Value = serde_json::from_str(stderr.trim()).unwrap();
    assert_eq!(body["command"], "session list");
    // Without `--steps` the same failure is what it was: text, exit 1.
    let out = broken.koto(&broken.root, &["session", "list", "--execution-dir", "/"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn steps_under_the_cloud_backend_read_the_local_copies() {
    const BUCKET: &str = "koto-session-list-steps";
    let s3 = FakeS3::start(BUCKET);
    let env = Env::new();
    let w = env.dir("ws");
    cloud_workspace(&env, &s3, BUCKET, &w);
    s3.put(
        &format!(
            "{}/remote-only/koto-remote-only.state.jsonl",
            bucket_prefix(&w)
        ),
        b"{}\n",
    );
    let template = env.steps_template();
    let run = |args: &[&str]| {
        let mut cmd = env.cmd(&w);
        cmd.env("AWS_ACCESS_KEY_ID", "test-access-key")
            .env("AWS_SECRET_ACCESS_KEY", "test-secret-key")
            .args(args);
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    run(&[
        "init",
        "cloud-one",
        "--template",
        template.to_str().unwrap(),
    ]);
    run(&[
        "next",
        "cloud-one",
        "--with-data",
        r#"{"go": "next"}"#,
        "--no-cleanup",
    ]);
    run(&["rewind", "cloud-one"]);

    let out: Value = serde_json::from_slice(&run(&[
        "session",
        "list",
        "--execution-dir",
        "/",
        "--steps",
    ]))
    .unwrap();
    assert_eq!(names(&out["sessions"]), vec!["cloud-one"]);
    assert_eq!(out["excluded_remote_only"], 1);
    let r = row(&out["sessions"], "cloud-one");
    assert_eq!(r["steps"]["complete"], true, "{r}");
    let entries = step_entries(r);
    let states: Vec<&str> = entries.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(states, vec!["a", "b", "a"]);
    assert_eq!(entries, env.state_changes("cloud-one"));
    assert_eq!(r["state"], "a");
}

/// The budget the first consumer set: about ten runs of up to 500 events
/// each, listed with their steps in under a second from the local store.
/// Each run is a copy of one koto initialized, grown to 500 events by
/// looping between two states.
#[test]
fn ten_runs_of_five_hundred_events_list_with_steps_in_under_a_second() {
    let env = Env::new();
    let w = env.dir("work");
    env.init_steps(&w, "seed");
    let seed = std::fs::read_to_string(env.state_path("seed")).unwrap();
    let mut lines = seed.lines();
    let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let mut events: Vec<String> = lines.map(str::to_string).collect();
    let mut seq = events.len() as u64;
    let mut at = "b";
    while events.len() < 500 {
        seq += 1;
        let from = if at == "b" { "a" } else { "b" };
        events.push(format!(
            "{{\"seq\":{seq},\"timestamp\":\"2026-12-13T14:{:02}:{:02}.{:03}Z\",\
             \"type\":\"transitioned\",\"payload\":{{\"from\":\"{from}\",\"to\":\"{at}\",\
             \"condition_type\":\"evidence\"}}}}",
            seq / 3600 % 60,
            seq / 60 % 60,
            seq % 1000
        ));
        at = from;
    }

    let sessions = env.home.join(".koto/sessions");
    let seed_dir = sessions.join("seed");
    for i in 0..10 {
        let name = format!("run-{i}");
        let dir = sessions.join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = header.clone();
        h["workflow"] = Value::from(name.clone());
        let mut body = serde_json::to_string(&h).unwrap();
        body.push('\n');
        for l in &events {
            body.push_str(l);
            body.push('\n');
        }
        std::fs::write(dir.join(format!("koto-{name}.state.jsonl")), body).unwrap();
        for entry in std::fs::read_dir(&seed_dir).unwrap().flatten() {
            let f = entry.file_name();
            if f.to_string_lossy().starts_with("koto-") || entry.path().is_dir() {
                continue;
            }
            std::fs::copy(entry.path(), dir.join(f)).unwrap();
        }
    }

    let dir = w.to_str().unwrap();
    // Warm the store and the binary once, then time the read.
    env.list(&["--execution-dir", dir, "--steps"]);
    let started = std::time::Instant::now();
    let out = env.list(&["--execution-dir", dir, "--steps"]);
    let elapsed = started.elapsed();
    let rows = out["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 11);
    for i in 0..10 {
        let r = row(&out["sessions"], &format!("run-{i}"));
        assert_eq!(r["steps"]["complete"], true, "{r}");
        let name = format!("run-{i}");
        assert_eq!(step_entries(r), env.state_changes(&name), "{name}");
        assert!(step_entries(r).len() > 450, "{name}");
        assert_eq!(
            step_entries(r).last().unwrap().0,
            r["state"].as_str().unwrap()
        );
    }
    println!("listed 10 runs of 500 events with steps in {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
}

/// A session whose directory permissions hide is left out with a warning
/// naming it, and every other session is still listed.
#[test]
fn a_session_whose_directory_cannot_be_read_is_warned_of_and_the_rest_listed() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let work = env.dir("work");
    env.init(&work, "fine");
    env.init(&work, "hidden");
    let dir = env.state_path("hidden").parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&dir).is_ok();
    let listings = [
        env.koto(&work, &["session", "list"]),
        env.koto(&work, &["session", "list", "--state"]),
        env.koto(&work, &["workflows"]),
    ];
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return; // root: permissions don't bind
    }
    for out in listings {
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{stderr}");
        let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let name = rows[0].get("id").or(rows[0].get("name")).unwrap();
        assert_eq!(name, "fine");
        assert_eq!(
            stderr,
            "warning: the directory of session hidden can't be read, so it isn't listed\n"
        );
    }
    // Readable again, both are listed and nothing is said.
    let out = env.koto(&work, &["session", "list"]);
    assert_eq!(
        names(&serde_json::from_slice(&out.stdout).unwrap()),
        ["fine", "hidden"]
    );
    assert!(out.stderr.is_empty());
}

/// Neither koto's own anchor sessions, which `koto workflows` hides, nor a
/// symlinked session directory, which every listing skips, is unreadable, so
/// no listing warns of one.
#[test]
fn a_readable_session_a_listing_leaves_out_is_not_warned_of() {
    let env = Env::new();
    let w = env.dir("work");
    let open = "session anchor open --harness-session h1 --source startup";
    env.ok(&w, &open.split(' ').collect::<Vec<_>>());
    env.init(&w, "run");
    env.init(&w, "linked");
    let dir = env.state_path("linked").parent().unwrap().to_path_buf();
    let target = env.dir("elsewhere").join("linked");
    std::fs::rename(&dir, &target).unwrap();
    std::os::unix::fs::symlink(&target, &dir).unwrap();
    for args in [&["workflows"][..], &["session", "list"]] {
        let out = env.koto(&w, args);
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{stderr}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("\"run\""));
        assert_eq!(stderr, "", "{args:?}");
    }
}
