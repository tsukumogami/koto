//! What koto takes from a recorded path or a bucket object's name.
//!
//! A session's folder holds that session's data, and under the cloud backend
//! a copy of the bucket's. These tests check that koto compiles and runs no
//! template from one on the strength of a recorded path, points no command's
//! environment or directory into one, and writes a local file for a bucket
//! object only under a name it would have made. The last tests check the
//! ways of running a session that rely on the recorded path.
//!
//! Two machines, `a` and `b`, share one in-process bucket
//! (`support/fake_s3.rs`) and one workspace. Every template command writes
//! to `ran.log`, so a test can tell which one ran, or that none did.
#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use fake_s3::FakeS3;
use serde_json::{json, Value};
use tempfile::TempDir;

const BUCKET: &str = "koto-session-folder";

/// `start` takes `go`; `middle` runs COMMAND, which fails.
const TEMPLATE: &str = r#"---
name: work
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go: {type: enum, required: true, values: ["yes"]}
    transitions:
      - target: middle
        when: {go: "yes"}
  middle:
    gates:
      ready: {type: command, command: "COMMAND; false"}
    accepts:
      go: {type: enum, required: true, values: ["yes"]}
    transitions:
      - target: done
        when: {go: "yes", gates.ready.exit_code: 0}
  done:
    terminal: true
  skipped:
    terminal: true
    skipped_marker: true
---

## start

Start.

## middle

Middle.

## done

Done.

## skipped

Skipped.
"#;

const PARENT: &str = r#"---
name: parent
version: "1.0"
initial_state: plan
states:
  plan:
    accepts:
      tasks: {type: tasks, required: true}
    gates:
      done: {type: children-complete}
    materialize_children:
      from_field: tasks
      default_template: work.md
    transitions:
      - target: finished
        when: {gates.done.all_complete: true}
  finished:
    terminal: true
---

## plan

Plan.

## finished

Finished.
"#;

const OWN: &str = "own command";
const OTHER: &str = "other command";

struct Machines {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    ws: PathBuf,
}

impl Machines {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        for m in ["a", "b"] {
            for d in ["home", "koto-home", "workflows"] {
                std::fs::create_dir_all(root.join(m).join(d)).unwrap();
            }
            std::fs::write(
                root.join(m).join("koto-home/config.toml"),
                format!("[session]\nbackend = \"cloud\"\n\n[machine]\nid = \"machine-{m}\"\n"),
            )
            .unwrap();
        }
        // Both machines have the same home path in most tests, so a template
        // cached on one is at the same place on the other.
        std::fs::create_dir_all(root.join("a/koto-home/cache")).unwrap();
        std::os::unix::fs::symlink(
            root.join("a/koto-home/cache"),
            root.join("b/koto-home/cache"),
        )
        .unwrap();
        let m = Machines {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            ws,
        };
        m.template("work.md", &m.says(OWN));
        std::fs::write(m.ws.join("parent.md"), PARENT).unwrap();
        m
    }

    /// A command that writes `what` to `ran.log`.
    fn says(&self, what: &str) -> String {
        format!("echo {what} >> {}", self.ran_log().display())
    }

    fn template(&self, file: &str, command: &str) {
        let text = TEMPLATE.replace("COMMAND", command);
        std::fs::write(self.ws.join(file), text).unwrap();
    }

    fn ran_log(&self) -> PathBuf {
        self.root.join("ran.log")
    }

    /// What template commands ran since the last call.
    fn ran(&self) -> String {
        let log = std::fs::read_to_string(self.ran_log()).unwrap_or_default();
        let _ = std::fs::remove_file(self.ran_log());
        log
    }

    fn sessions(&self, m: &str) -> PathBuf {
        self.root.join(m).join("koto-home/sessions")
    }

    fn cmd_in(&self, m: &str, dir: &Path) -> assert_cmd::Command {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            let n = name.to_string_lossy();
            if n.starts_with("KOTO_") || n.starts_with("AWS_") {
                cmd.env_remove(&name);
            }
        }
        let own = self.root.join(m);
        cmd.current_dir(dir)
            .env("HOME", own.join("home"))
            .env("KOTO_HOME", own.join("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", own.join("workflows"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .timeout(Duration::from_secs(60));
        cmd
    }

    fn run(&self, m: &str, args: &[&str]) -> Output {
        self.cmd_in(m, &self.ws).args(args).output().unwrap()
    }

    /// A command on machine a with the local store.
    fn local(&self, args: &[&str]) -> Output {
        let config = self.root.join("a/koto-home/config.toml");
        std::fs::write(config, "").unwrap();
        let mut cmd = self.cmd_in("a", &self.ws);
        cmd.env_remove("KOTO_SESSION_BACKEND");
        cmd.args(args).output().unwrap()
    }

    fn ok(&self, m: &str, args: &[&str]) -> Value {
        let out = self.run(m, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    fn pipe(&self, m: &str, args: &[&str], stdin: &[u8]) {
        let mut cmd = self.cmd_in(m, &self.ws);
        let out = cmd.args(args).write_stdin(stdin).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", text(&out));
    }

    fn go(&self, m: &str, name: &str) {
        self.ok(m, &["next", name, "--with-data", r#"{"go":"yes"}"#]);
    }

    /// `name`, made on machine a from `file` and standing in `middle`.
    fn standing(&self, name: &str, file: &str) {
        self.ok("a", &["init", name, "--template", file]);
        self.go("a", name);
        self.ran();
    }

    /// The bytes and hash of a compiled template whose command writes OTHER.
    fn other_compiled(&self) -> (Vec<u8>, String) {
        self.template("other.md", &self.says(OTHER));
        let out = self.run("a", &["template", "compile", "other.md"]);
        assert!(out.status.success(), "{}", text(&out));
        let path = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        let hash = path.file_stem().unwrap().to_str().unwrap().to_string();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        (bytes, hash)
    }

    /// Session `carrier` on machine b, with `key` holding `bytes` in its
    /// folder. Returns the key's path there.
    fn carried(&self, key: &str, bytes: &[u8]) -> PathBuf {
        if !self.sessions("a").join("carrier").exists() {
            self.ok("a", &["init", "carrier", "--template", "work.md"]);
        }
        self.pipe("a", &["context", "add", "carrier", key], bytes);
        let out = self.run("b", &["context", "get", "carrier", key]);
        assert!(out.status.success(), "{}", text(&out));
        let path = self.sessions("b").join("carrier/ctx").join(key);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        path
    }

    /// The bucket prefix `name` is under, with its trailing slash.
    fn place(&self, name: &str) -> String {
        let suffix = format!("/{name}/koto-{name}.state.jsonl");
        let keys = self.s3.keys();
        let key = keys.iter().find(|k| k.ends_with(&suffix)).unwrap();
        key[..key.len() - suffix.len()].to_string() + &format!("/{name}/")
    }

    /// Change each line of `name`'s log in the bucket.
    fn edit(&self, name: &str, change: impl Fn(&mut Value)) {
        let key = format!("{}koto-{name}.state.jsonl", self.place(name));
        let log = String::from_utf8(self.s3.object(&key).unwrap()).unwrap();
        let mut out = String::new();
        for line in log.lines() {
            let mut v: Value = serde_json::from_str(line).unwrap();
            change(&mut v);
            out += &format!("{v}\n");
        }
        self.s3.put(&key, out.as_bytes());
    }

    /// Put `name`'s objects under the prefix the workspace `to` has.
    fn move_place(&self, name: &str, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        let mut cmd = self.cmd_in("a", to);
        let out = cmd
            .args(["init", "probe", "--template"])
            .arg(self.ws.join("work.md"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let from = self.place(name);
        let place = self.place("probe").replace("/probe/", &format!("/{name}/"));
        for key in self.s3.keys_under(&from) {
            let bytes = self.s3.object(&key).unwrap();
            self.s3.put(&key.replace(&from, &place), &bytes);
            self.s3.remove(&key);
        }
    }

    fn record_template(&self, name: &str, path: &str, hash: &str) {
        self.edit(name, |v| {
            if v.get("template_hash").is_some() {
                v["template_hash"] = json!(hash);
            }
            if v["type"] == "workflow_initialized" {
                v["payload"]["template_path"] = json!(path);
            }
        });
    }

    fn record_environment(&self, name: &str, field: &str, value: &str) {
        self.edit(name, |v| {
            if v.get("command_environment").is_some() {
                v["command_environment"][field] = json!(value);
            }
        });
    }

    /// Every file under the test's directory, with its bytes.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    /// Of `files`, `name`'s log and context on `m`.
    fn data_of(
        &self,
        m: &str,
        name: &str,
        files: Vec<(PathBuf, Vec<u8>)>,
    ) -> Vec<(PathBuf, Vec<u8>)> {
        let dir = self.sessions(m).join(name);
        let log = dir.join(format!("koto-{name}.state.jsonl"));
        let files = files.into_iter();
        let mut kept: Vec<_> = files
            .filter(|f| f.0 == log || f.0.starts_with(dir.join("ctx")))
            .collect();
        assert!(!kept.is_empty());
        kept.sort();
        kept
    }

    fn holds(&self, bytes: &[u8]) -> Vec<PathBuf> {
        let files = self.files().into_iter();
        files.filter(|f| f.1 == bytes).map(|f| f.0).collect()
    }
}

fn text(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

// ---- the recorded template path ----

#[test]
fn next_takes_no_template_from_a_session_folder() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let at = m.carried("note.json", &bytes);
    let sessions = m.sessions("b");
    let dotted = sessions.join("s/../carrier/ctx/note.json");
    for (name, recorded) in [
        ("absolute", at.to_str().unwrap().to_string()),
        ("dotted", dotted.to_str().unwrap().to_string()),
        ("relative", "../carrier/ctx/note.json".to_string()),
    ] {
        m.standing(name, "work.md");
        m.record_template(name, &recorded, &hash);
        let out = m.run("b", &["next", name]);
        assert_eq!(m.ran(), "", "{name}: {}", text(&out));
        assert_eq!(out.status.code(), Some(3), "{name}: {}", text(&out));
        let said = text(&out);
        assert!(said.contains(name) && said.contains("koto init"), "{said}");
    }
}

/// koto's own folder holds logs, records and settings. A file there is no
/// compiled template unless it is in the cache.
#[test]
fn next_takes_no_template_from_the_koto_folder_outside_the_cache() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let koto_home = m.root.join("b/koto-home");
    for (name, at) in [
        ("top", koto_home.join("koto-x.state.jsonl")),
        ("deeper", koto_home.join("requests/r/t.json")),
        ("dotted", koto_home.join("cache/../t.json")),
    ] {
        m.standing(name, "work.md");
        std::fs::create_dir_all(koto_home.join("cache")).unwrap();
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, &bytes).unwrap();
        m.record_template(name, at.to_str().unwrap(), &hash);
        let out = m.run("b", &["next", name]);
        assert_eq!(m.ran(), "", "{name}: {}", text(&out));
        assert_eq!(out.status.code(), Some(3), "{name}: {}", text(&out));
    }
    // The cache is where a template belongs.
    m.standing("cached", "work.md");
    let at = koto_home.join(format!("cache/{hash}.json"));
    std::fs::write(&at, &bytes).unwrap();
    m.record_template("cached", at.to_str().unwrap(), &hash);
    m.run("b", &["next", "cached"]);
    assert_eq!(m.ran().trim(), OTHER);
}

/// The bucket's log of one session names, as its parent, a folder elsewhere,
/// and the bucket holds a compiled template as that name's log. Another
/// session's log then names the file as its template.
#[test]
fn a_recorded_name_brings_no_template_that_another_session_then_runs() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let outside = m.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let name = outside.join("x").to_str().unwrap().to_string();
    m.standing("first", "work.md");
    m.standing("second", "work.md");
    let prefix = m.place("first").replace("/first/", "");
    for sep in ["/", ""] {
        let key = format!("{prefix}{sep}{name}/koto-{name}.state.jsonl");
        m.s3.put(&key, &bytes);
    }
    m.edit("first", |v| {
        if v.get("template_hash").is_some() {
            v["parent_workflow"] = json!(name);
        }
    });
    let at = format!("{name}/koto-{name}.state.jsonl");
    m.record_template("second", &at, &hash);

    let kid = [
        "session",
        "start",
        "kid",
        "--parent",
        "first",
        "--needs-agent",
        "--role",
        "worker",
        "--template",
        "work.md",
        "--inputs",
        "{}",
    ];
    let one = m.run("b", &kid);
    let two = m.run("b", &["next", "second"]);
    assert_eq!(m.ran(), "", "{}\n{}", text(&one), text(&two));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!one.status.success(), "{}", text(&one));
    assert!(text(&one).contains("session 'first'"), "{}", text(&one));
    assert!(!two.status.success(), "{}", text(&two));
}

/// A recorded template that is neither in this machine's cache nor the
/// session's own copy isn't run or uploaded, though its hash fits.
#[test]
fn next_takes_a_template_only_from_this_machines_cache() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let outside = m.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let file = outside.join(format!("{hash}.json"));
    std::fs::write(&file, &bytes).unwrap();
    let cache = m.root.join("b/koto-home/cache");
    let link = cache.join(format!("{}.json", "b".repeat(64)));
    std::os::unix::fs::symlink(&file, &link).unwrap();
    for (name, at) in [("plain", &file), ("linked", &link)] {
        m.standing(name, "work.md");
        m.record_template(name, at.to_str().unwrap(), &hash);
        let out = m.run("b", &["next", name]);
        assert_eq!(m.ran(), "", "{name}: {}", text(&out));
        assert_eq!(out.status.code(), Some(3), "{name}: {}", text(&out));
        let said = text(&out);
        assert!(
            said.contains("template_error") && said.contains(name),
            "{said}"
        );
        assert!(!said.contains("No such file"), "{said}");
        let sent = m.s3.object(&format!("{}template.json", m.place(name)));
        assert_ne!(sent.as_deref(), Some(&bytes[..]), "{name}");
    }
}

/// The log of session `s`, started here on the local store, changed to name
/// its template at a place outside koto's cache. Returns that place.
fn a_local_session_with_its_template_elsewhere(m: &Machines) -> String {
    let out = m.local(&["init", "s", "--template", "work.md"]);
    assert!(out.status.success(), "{}", text(&out));
    let log = m.sessions("a").join("s/koto-s.state.jsonl");
    let said = std::fs::read_to_string(&log).unwrap();
    let first: Value = serde_json::from_str(said.lines().nth(1).unwrap()).unwrap();
    let cached = first["payload"]["template_path"].as_str().unwrap();
    let elsewhere = m.root.join("elsewhere.json").to_str().unwrap().to_string();
    std::fs::copy(cached, &elsewhere).unwrap();
    std::fs::write(&log, said.replace(cached, &elsewhere)).unwrap();
    elsewhere
}

/// The message names what the log records, and that it was the log.
fn names_the_recorded_template(out: &Output, elsewhere: &str) {
    let said = text(out);
    assert_ne!(out.status.code(), Some(0), "{said}");
    for part in [
        "session 's'",
        elsewhere,
        "in its log",
        "koto doesn't use it",
        "check who can write to the store",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("No such file"), "{said}");
}

#[test]
fn status_names_a_recorded_template_it_doesnt_use() {
    let m = Machines::new();
    let elsewhere = a_local_session_with_its_template_elsewhere(&m);
    names_the_recorded_template(&m.local(&["status", "s"]), &elsewhere);
}

#[test]
fn init_attach_live_names_a_recorded_template_it_doesnt_use() {
    let m = Machines::new();
    let elsewhere = a_local_session_with_its_template_elsewhere(&m);
    let args = ["init", "s", "--template", "work.md", "--attach-live"];
    names_the_recorded_template(&m.local(&args), &elsewhere);
}

/// Two koto homes on one machine. A session started under one and carried on
/// under the other has a template the second doesn't use, and says so. With
/// the template in the second's cache through a link, it carries on.
#[test]
fn a_session_of_another_koto_home_carries_on_only_with_its_template_in_this_cache() {
    let m = Machines::new();
    let linked = m.root.join("b/koto-home/cache");
    std::fs::remove_file(&linked).unwrap();
    m.standing("s", "work.md");
    let out = m.run("b", &["next", "s"]);
    assert_eq!(m.ran(), "", "{}", text(&out));
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(
        text(&out).contains("neither in the template cache"),
        "{}",
        text(&out)
    );
    // The machine it was started on isn't affected.
    m.run("a", &["next", "s"]);
    assert_eq!(m.ran().trim(), OWN);

    m.standing("t", "work.md");
    std::os::unix::fs::symlink(m.root.join("a/koto-home/cache"), &linked).unwrap();
    m.run("b", &["next", "t"]);
    assert_eq!(m.ran().trim(), OWN);
}

/// The template of a session from a machine with another home path isn't at
/// that path here. What `next` says of it is what it said before.
#[test]
fn a_session_of_a_machine_with_another_home_reads_as_one_whose_template_is_missing() {
    let m = Machines::new();
    m.standing("s", "work.md");
    let hash = "c".repeat(64);
    let there = format!("/another/home/.cache/koto/{hash}.json");
    m.edit("s", |v| {
        if v["type"] == "workflow_initialized" {
            v["payload"]["template_path"] = json!(there);
        }
    });
    let out = m.run("b", &["next", "s"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let said = text(&out);
    assert!(
        said.contains(&format!("failed to read template {there}")),
        "{said}"
    );
    // The commands that only read take the session's copy in the bucket.
    m.ok("b", &["status", "s"]);
}

impl Machines {
    /// A name that is a path in a folder of the test's own, and `name`'s
    /// log in the bucket at each object that name could ask for.
    fn log_elsewhere(&self, name: &str) -> (PathBuf, String) {
        let dir = self.root.join("outside");
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("x").to_str().unwrap().to_string();
        let place = self.place(name);
        let log = format!("{place}koto-{name}.state.jsonl");
        let log = self.s3.object(&log).unwrap();
        let prefix = place.strip_suffix(&format!("/{name}/")).unwrap();
        for sep in ["/", ""] {
            let key = format!("{prefix}{sep}{other}/koto-{other}.state.jsonl");
            self.s3.put(&key, &log);
        }
        (dir, other)
    }
}

#[test]
fn cleanup_brings_no_log_for_a_recorded_parent_that_isnt_a_session() {
    let m = Machines::new();
    m.standing("kid", "work.md");
    m.standing("other", "work.md");
    let (dir, name) = m.log_elsewhere("other");
    m.edit("kid", |v| {
        if v.get("template_hash").is_some() {
            v["parent_workflow"] = json!(name);
        }
    });
    m.run("b", &["status", "kid"]);
    let out = m.run("b", &["session", "cleanup", "kid"]);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "{}",
        text(&out)
    );
    // The session itself still goes.
    assert!(out.status.success(), "{}", text(&out));
    assert!(!m.sessions("b").join("kid").exists(), "{}", text(&out));
    assert!(text(&out).contains("parent_workflow"), "{}", text(&out));
}

/// An object under the session's place whose name leads to another
/// session's. Removing the session leaves both where they are, says so, and
/// still removes the session.
#[test]
fn cleanup_leaves_an_object_whose_name_leads_elsewhere_and_removes_the_session() {
    let m = Machines::new();
    m.standing("gone", "work.md");
    m.standing("kept", "work.md");
    m.run("b", &["status", "gone"]);
    let odd = format!("{}ctx/../../kept/koto-kept.state.jsonl", m.place("gone"));
    m.s3.put(&odd, b"x");
    let kept = format!("{}koto-kept.state.jsonl", m.place("kept"));
    let log = m.s3.object(&kept).unwrap();
    let own = format!("{}koto-gone.state.jsonl", m.place("gone"));

    let out = m.run("b", &["session", "cleanup", "gone"]);
    assert_eq!(m.s3.object(&kept), Some(log), "{}", text(&out));
    assert!(out.status.success(), "{}", text(&out));
    assert!(m.s3.object(&own).is_none(), "{}", text(&out));
    assert!(!m.sessions("b").join("gone").exists());
    assert_eq!(
        text(&out).matches("was left there").count(),
        1,
        "{}",
        text(&out)
    );
    assert!(m.s3.object(&odd).is_some());
}

/// A batch parent whose log names its child by a folder elsewhere. The
/// folder holds a file, and is neither filled, swept nor removed, here or in
/// the bucket, and the parent can still be cleaned up.
#[test]
fn next_brings_and_removes_nothing_for_a_registered_child_that_isnt_a_session() {
    let m = Machines::new();
    m.ok("a", &["init", "par", "--template", "parent.md"]);
    let tasks = r#"{"tasks":[{"name":"one"}]}"#;
    m.ok("a", &["next", "par", "--with-data", tasks]);
    let (dir, name) = m.log_elsewhere("par.one");
    std::fs::create_dir_all(dir.join("x")).unwrap();
    std::fs::write(dir.join("x/note.txt"), "keep").unwrap();
    m.edit("par", |v| {
        if v["type"] == "child_registered" {
            v["payload"]["name"] = json!(name);
        }
    });
    let objects = |m: &Machines| {
        let mut keys = m.s3.keys();
        keys.retain(|k| k.contains("outside"));
        keys
    };
    let before = objects(&m);
    assert!(!before.is_empty());
    let untouched = |m: &Machines, out: &Output| {
        let left: Vec<_> = std::fs::read_dir(dir.join("x"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["note.txt"], "{}", text(out));
        assert_eq!(objects(m), before, "{}", text(out));
    };
    let out = m.run("b", &["next", "par"]);
    untouched(&m, &out);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let said = text(&out);
    assert!(
        said.contains("session 'par'") && said.contains(&name),
        "{said}"
    );

    let out = m.run("b", &["session", "cleanup", "par", "--force"]);
    untouched(&m, &out);
    assert!(!m.sessions("b").join("par").exists(), "{}", text(&out));
}

#[test]
fn next_takes_no_template_from_the_sessions_own_context() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let inline = std::fs::read(m.ws.join("work.md")).unwrap();
    m.standing("filed", "work.md");
    m.pipe("a", &["init", "inline", "--from-stdin"], &inline);
    m.go("a", "inline");
    m.ran();
    for name in ["filed", "inline"] {
        m.pipe("a", &["context", "add", name, "note.json"], &bytes);
        m.record_template(name, "ctx/note.json", &hash);
        let got = m.run("b", &["context", "get", name, "note.json"]);
        assert!(got.status.success(), "{}", text(&got));
        for args in [
            vec!["next", name],
            vec!["next", name, "--with-data", r#"{"go":"yes"}"#],
        ] {
            let out = m.run("b", &args);
            assert_eq!(m.ran(), "", "{args:?}: {}", text(&out));
            assert_eq!(out.status.code(), Some(3), "{args:?}: {}", text(&out));
        }
    }
}

#[test]
fn a_directed_move_and_an_attach_take_no_template_from_a_session_folder() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let at = m.carried("note.json", &bytes);
    m.standing("s", "work.md");
    m.record_template("s", at.to_str().unwrap(), &hash);
    let who = ["--by", "person:tester", "--surface", "terminal"];
    let mut to = vec!["next", "s", "--to", "done", "--rationale", "why"];
    to.extend(who);
    let out = m.run("b", &to);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let out = m.run(
        "b",
        &["init", "s", "--template", "work.md", "--attach-live"],
    );
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(m.ran(), "");
}

#[test]
fn a_child_and_its_parent_take_no_template_from_a_session_folder() {
    let m = Machines::new();
    let (bytes, hash) = m.other_compiled();
    let at = m.carried("note.json", &bytes);
    m.ok("a", &["init", "par", "--template", "parent.md"]);
    let tasks = r#"{"tasks":[{"name":"one"}]}"#;
    m.ok("a", &["next", "par", "--with-data", tasks]);
    m.go("a", "par.one");
    m.ran();
    // A child whose log says it is at the end of the template it names.
    m.record_template("par.one", at.to_str().unwrap(), &hash);
    m.edit("par.one", |v| {
        if v["type"] == "transitioned" {
            v["payload"]["to"] = json!("done");
        }
    });
    let out = m.run("b", &["next", "par.one"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let out = m.run("b", &["next", "par"]);
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(said["state"], json!("finished"), "{}", text(&out));
    assert_eq!(m.ran(), "");
}

// ---- a child's template source ----

#[test]
fn a_child_template_in_a_session_folder_is_not_compiled() {
    let m = Machines::new();
    let other = TEMPLATE.replace("COMMAND", &m.says(OTHER));
    let at = m.carried("work.md", other.as_bytes());
    let dir = at.parent().unwrap().to_str().unwrap().to_string();

    let named = json!({"tasks": [{"name": "one", "template": at}]}).to_string();
    let plain = json!({"tasks": [{"name": "one"}]}).to_string();
    for (name, tasks) in [("named", &named), ("sourced", &plain)] {
        m.ok("a", &["init", name, "--template", "parent.md"]);
        if name == "sourced" {
            m.edit(name, |v| {
                if v.get("template_source_dir").is_some() {
                    v["template_source_dir"] = json!(dir);
                }
            });
        }
        let out = m.run("b", &["next", name, "--with-data", tasks]);
        let said = text(&out);
        assert!(said.contains("session's folder"), "{name}: {said}");
        let child = format!("{name}.one");
        assert!(!m.sessions("b").join(&child).exists(), "{name}: {said}");
        assert_ne!(m.run("b", &["next", &child]).status.code(), Some(0));
        assert_eq!(m.ran(), "", "{name}");
    }
}

// ---- the recorded environment and directory ----

#[test]
fn a_recorded_environment_in_a_session_folder_stops_the_tick() {
    let m = Machines::new();
    let at = m.carried("bin/tool", b"x");
    let dir = at.parent().unwrap().to_str().unwrap().to_string();
    let cache = m.root.join("b/koto-home/cache");
    let cache = cache.to_str().unwrap();
    for (name, field, value) in [
        ("home", "home", dir.clone()),
        ("config", "xdg_config_home", dir.clone()),
        ("first", "path", format!("{dir}:/usr/bin:/bin")),
        ("last", "path", format!("/usr/bin:/bin:{dir}")),
        ("cached", "path", format!("/usr/bin:{cache}:/bin")),
        ("dots", "path", format!("/usr/bin:{dir}/../bin:/bin")),
        // Read from the workspace, and not there yet.
        (
            "later",
            "path",
            "/usr/bin:../b/koto-home/sessions/later/ctx/bin:/bin".to_string(),
        ),
    ] {
        m.standing(name, "work.md");
        m.record_environment(name, field, &value);
        let out = m.run("b", &["next", name]);
        assert_eq!(m.ran(), "", "{name}: {}", text(&out));
        assert_eq!(out.status.code(), Some(2), "{name}: {}", text(&out));
        let said = text(&out);
        let var = match field {
            "home" => "HOME",
            "path" => "PATH",
            _ => "XDG_CONFIG_HOME",
        };
        assert!(said.contains(var) && said.contains("nothing ran"), "{said}");
    }
}

#[test]
fn a_home_that_contains_the_sessions_folder_is_used() {
    let m = Machines::new();
    m.standing("s", "work.md");
    let home = m.root.join("b");
    assert!(m.sessions("b").starts_with(&home));
    m.record_environment("s", "home", home.to_str().unwrap());
    m.ok("b", &["next", "s"]);
    assert_eq!(m.ran().trim(), OWN);
}

#[test]
fn a_koto_home_reached_through_a_link_has_the_same_rules() {
    for home_is_the_link in [true, false] {
        let m = Machines::new();
        let (home, other) = (m.root.join("b/koto-home"), m.root.join("b/other-home"));
        if home_is_the_link {
            std::fs::rename(&home, &other).unwrap();
            std::os::unix::fs::symlink(&other, &home).unwrap();
        } else {
            std::os::unix::fs::symlink(&home, &other).unwrap();
        }
        // Neither folder is there yet when the tick looks at it.
        for (i, root) in [&home, &other].into_iter().enumerate() {
            for inside in ["sessions/later/ctx/bin", "cache/bin"] {
                let name = format!("s{i}{}", &inside[..1]);
                m.standing(&name, "work.md");
                let dir = root.join(inside);
                let path = format!("{}:/usr/bin:/bin", dir.display());
                m.record_environment(&name, "path", &path);
                let out = m.run("b", &["next", &name]);
                let said = text(&out);
                assert_ne!(out.status.code(), Some(0), "{dir:?}: {said}");
                assert!(said.contains(&format!("session '{name}'")), "{said}");
                assert!(
                    said.contains("recorded PATH has a folder koto keeps"),
                    "{said}"
                );
                assert!(!said.contains(&dir.display().to_string()), "{said}");
                assert_eq!(m.ran(), "", "{dir:?}");
            }
        }
        // A session with nothing recorded in there runs.
        m.ok("b", &["init", "plain", "--template", "work.md"]);
        m.go("b", "plain");
        assert_eq!(m.ran().lines().next(), Some(OWN));
    }
}

#[test]
fn commands_dont_start_in_a_session_folder() {
    let m = Machines::new();
    let at = m.carried("work/file", b"x");
    let dir = at.parent().unwrap();
    m.standing("s", "work.md");
    m.edit("s", |v| {
        if v.get("execution_dir").is_some() {
            v["execution_dir"] = json!(dir);
        }
    });
    // The workspace the command is run from picks the bucket prefix, so the
    // copy is brought here first.
    m.run("b", &["status", "s"]);
    let mut cmd = m.cmd_in("b", dir);
    let out = cmd.args(["next", "s"]).output().unwrap();
    assert_eq!(m.ran(), "", "{}", text(&out));
    let said = text(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(said.contains("--execution-dir"), "{said}");
    assert!(said.contains("recorded in the session's log"), "{said}");
}

// ---- a variable's value ----

/// `middle` uses SCRIPT the way USE says; `find` captures FOUND.
const VARIABLE_TEMPLATE: &str = r#"---
name: variable
version: "1.0"
initial_state: start
variables:
  SCRIPT:
    description: a script
    default: scripts/own.sh
states:
  start:
    accepts:
      go: {type: enum, required: true, values: ["yes"]}
    transitions:
      - target: find
        when: {go: "yes"}
  find:
    default_action:
      command: "cat found.txt"
      capture_stdout_as: FOUND
    transitions:
      - target: middle
  middle:
USE
    accepts:
      go: {type: enum, required: true, values: ["yes"]}
    transitions:
      - target: done
        when: {go: "yes"}
  done:
    terminal: true
---

## start

Start.

## find

Find.

## middle

Middle.

## done

Done.
"#;

const GATE: &str = r#"    gates:
      ready: {type: command, command: "sh {{SCRIPT}}; false"}"#;
const CAPTURED_GATE: &str = r#"    gates:
      ready: {type: command, command: "sh {{FOUND}}; false"}"#;
const JOINED_GATE: &str = r#"    gates:
      ready: {type: command, command: "sh 'scripts/{{SCRIPT}}'; false"}"#;
const ACTION: &str = r#"    default_action:
      command: "sh {{SCRIPT}}; false""#;
const ACTION_FOLDER: &str = r#"    default_action:
      command: "sh ./own.sh; false"
      working_dir: "{{SCRIPT}}""#;

impl Machines {
    /// Write VARIABLE_TEMPLATE with `usage` to `file`, and the script and
    /// the value it uses when nothing is changed.
    fn variable_template(&self, file: &str, usage: &str) {
        let scripts = self.ws.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("own.sh"), self.says(OWN)).unwrap();
        std::fs::write(self.ws.join("found.txt"), "scripts/own.sh").unwrap();
        let text = VARIABLE_TEMPLATE.replace("USE", usage);
        std::fs::write(self.ws.join(file), text).unwrap();
    }

    /// Session `name` made on machine a from `file` with SCRIPT as `value`,
    /// standing in `middle` once its command ran there.
    fn with_variable(&self, name: &str, file: &str, value: &str) {
        let var = format!("SCRIPT={value}");
        self.ok("a", &["init", name, "--template", file, "--var", &var]);
        self.go("a", name);
        assert_eq!(self.ran().trim(), OWN, "{name}: its own value runs");
    }

    fn record_value(&self, name: &str, event: &str, value: &str) {
        self.edit(name, |v| {
            if v["type"] == event {
                match event {
                    "variable_captured" => v["payload"]["value"] = json!(value),
                    _ => v["payload"]["variables"]["SCRIPT"] = json!(value),
                }
            }
        });
    }

    /// `args` on machine b run nothing, and say which session and variable
    /// stopped them, without the value or a command that takes the bucket's
    /// copy or drops it.
    fn refuses_value(&self, args: &[&str], variable: &str, by: &str, value: &str) {
        let name = args[1];
        let out = self.run("b", args);
        let said = text(&out);
        assert_eq!(self.ran(), "", "{name}: {said}");
        assert_eq!(out.status.code(), Some(2), "{name}: {said}");
        for part in [&format!("session '{name}'"), &format!("'{variable}'"), by] {
            assert!(said.contains(part), "{name}: no {part}: {said}");
        }
        assert!(said.contains("start a new one for the work"), "{said}");
        for part in [value, "session replace", "--keep"] {
            assert!(!said.contains(part), "{name}: has {part}: {said}");
        }
    }
}

#[test]
fn a_recorded_variable_that_names_a_file_in_a_session_folder_runs_nothing() {
    let m = Machines::new();
    let at = m.carried("p.sh", m.says(OTHER).as_bytes());
    let at = at.to_str().unwrap();
    let up = "../../b/koto-home/sessions/carrier/ctx/p.sh";
    for (name, usage, own, value) in [
        ("gate", GATE, "scripts/own.sh", at),
        ("relative", GATE, "scripts/own.sh", &up[3..]),
        ("joined", JOINED_GATE, "own.sh", up),
        ("action", ACTION, "scripts/own.sh", at),
    ] {
        let file = format!("{name}.md");
        m.variable_template(&file, usage);
        m.with_variable(name, &file, own);
        // One like it, unchanged, runs on the other machine.
        let like = format!("{name}-own");
        m.with_variable(&like, &file, own);
        m.run("b", &["next", &like]);
        assert_eq!(m.ran().trim(), OWN, "{name}");
        let event = "workflow_initialized";
        m.record_value(name, event, value);
        m.refuses_value(&["next", name], "SCRIPT", event, value);
    }
}

/// The tool reads `-sC<folder>` as two short options written as one, the way
/// `make` does, and runs the script in that folder.
#[test]
fn a_recorded_value_joined_to_an_option_runs_nothing_from_a_session_folder() {
    let m = Machines::new();
    let at = m.carried("own.sh", m.says(OTHER).as_bytes());
    let at = at.parent().unwrap().to_str().unwrap();
    std::fs::write(m.ws.join("tool.sh"), "sh \"${1#-sC}/own.sh\"").unwrap();
    let up = "../b/koto-home/sessions/carrier/ctx";
    for (name, argument, before) in [
        ("whole", "{{SCRIPT}}", "-sC"),
        ("split", "-s{{SCRIPT}}", "C"),
    ] {
        let file = format!("{name}.md");
        m.variable_template(
            &file,
            &GATE.replace("{{SCRIPT}}", &format!("tool.sh {argument}")),
        );
        let own = format!("{before}scripts");
        for (place, folder) in [("absolute", at), ("relative", up)] {
            let name = format!("{name}-{place}");
            m.with_variable(&name, &file, &own);
            let like = format!("{name}-own");
            m.with_variable(&like, &file, &own);
            m.run("b", &["next", &like]);
            assert_eq!(m.ran().trim(), OWN, "{name}");
            let event = "workflow_initialized";
            let value = format!("{before}{folder}");
            m.record_value(&name, event, &value);
            m.refuses_value(&["next", &name], "SCRIPT", event, &value);
        }
    }
}

#[test]
fn a_captured_value_that_names_a_file_in_a_session_folder_runs_nothing() {
    let m = Machines::new();
    let at = m.carried("p.sh", m.says(OTHER).as_bytes());
    let at = at.to_str().unwrap();
    m.variable_template("captured.md", CAPTURED_GATE);
    m.with_variable("s", "captured.md", "x");
    m.with_variable("like", "captured.md", "x");
    m.run("b", &["next", "like"]);
    assert_eq!(m.ran().trim(), OWN);
    m.record_value("s", "variable_captured", at);
    m.refuses_value(&["next", "s"], "FOUND", "variable_captured", at);

    // One captured by an earlier state of the same tick.
    m.ok("a", &["init", "t", "--template", "captured.md"]);
    std::fs::write(m.ws.join("found.txt"), at).unwrap();
    let args = ["next", "t", "--with-data", r#"{"go":"yes"}"#];
    m.refuses_value(&args, "FOUND", "earlier in this tick", at);
}

#[test]
fn a_directed_move_checks_the_values_its_gates_use() {
    let m = Machines::new();
    let at = m.carried("p.sh", m.says(OTHER).as_bytes());
    let at = at.to_str().unwrap();
    // `--to` runs only the gates that can't be overridden.
    let kept = GATE.replace("false\"}", "false\", overridable: false}");
    assert_ne!(kept, GATE);
    m.variable_template("directed.md", &kept);
    let file = m.ws.join("directed.md");
    let text = std::fs::read_to_string(&file).unwrap();
    let edge = "target: done\n        when: {go: \"yes\"}";
    assert!(text.contains(edge));
    let gated = "target: done\n        when: {go: \"yes\", gates.ready.exit_code: 0}";
    std::fs::write(&file, text.replace(edge, gated)).unwrap();
    m.with_variable("s", "directed.md", "scripts/own.sh");
    m.with_variable("like", "directed.md", "scripts/own.sh");
    let args = ["next", "s", "--to", "done"];
    m.run("b", &["next", "like", "--to", "done"]);
    assert_eq!(m.ran().trim(), OWN);
    m.record_value("s", "workflow_initialized", at);
    m.refuses_value(&args, "SCRIPT", "workflow_initialized", at);
}

/// The execution directory here holds koto's home, as a person's own home
/// directory does, so a relative folder can lead into a session's.
#[test]
fn an_action_doesnt_start_in_a_session_folder_its_variable_names() {
    let m = Machines::new();
    m.carried("own.sh", m.says(OTHER).as_bytes());
    m.variable_template("folder.md", ACTION_FOLDER);
    std::fs::write(m.root.join("found.txt"), "x").unwrap();
    let inside = "b/koto-home/sessions/carrier/ctx";
    for (name, value) in [("own", "ws/scripts"), ("s", inside)] {
        let var = format!("SCRIPT={value}");
        let init = ["init", name, "--template", "ws/folder.md", "--var", &var];
        let out = m.cmd_in("b", &m.root).args(init).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let args = ["next", name, "--with-data", r#"{"go":"yes"}"#];
        let out = m.cmd_in("b", &m.root).args(args).output().unwrap();
        let said = text(&out);
        if value == inside {
            assert_eq!(m.ran(), "", "{said}");
            assert_eq!(out.status.code(), Some(2), "{said}");
            assert!(said.contains("session 's'"), "{said}");
            assert!(said.contains("'SCRIPT'"), "{said}");
            assert!(said.contains("working_dir"), "{said}");
            assert!(!said.contains(inside), "{said}");
        } else {
            assert_eq!(m.ran().trim(), OWN, "{said}");
        }
    }
}

/// A path given with `--var` is held to the same rule.
#[test]
fn a_session_path_given_at_init_runs_nothing() {
    let m = Machines::new();
    let at = m.carried("p.sh", m.says(OTHER).as_bytes());
    let at = at.to_str().unwrap();
    m.variable_template("given.md", GATE);
    let var = format!("SCRIPT={at}");
    m.ok("b", &["init", "s", "--template", "given.md", "--var", &var]);
    let args = ["next", "s", "--with-data", r#"{"go":"yes"}"#];
    m.refuses_value(&args, "SCRIPT", "workflow_initialized", at);
}

// ---- a bucket object's name ----

#[test]
fn resolve_refuses_an_object_name_it_cant_use_and_writes_nothing() {
    let m = Machines::new();
    let outside = m.root.join("outside.txt");
    let absolute = format!("ctx/{}", outside.display());
    for (i, object) in [
        "ctx/../../../written.txt",
        "ctx/../beside.txt",
        "ctx/a/../../../../config.toml",
        "ctx/koto/decisions/../../../../../written.txt",
        absolute.as_str(),
        "ctx/./dot.txt",
        "ctx/Koto/note.txt",
        "ctx/koto/Decisions/note.txt",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("s{i}");
        m.standing(&name, "work.md");
        m.pipe("a", &["context", "add", &name, "note"], b"kept");
        m.run("b", &["next", &name]);
        let body = format!("from the bucket {i}");
        let key = format!("{}{object}", m.place(&name));
        m.s3.put(&key, body.as_bytes());
        // A client shortens a `..` before it asks, so the object is there
        // under the shortened name as well.
        let mut short: Vec<&str> = Vec::new();
        for part in key.split('/') {
            match part {
                ".." => {
                    short.pop();
                }
                "." => {}
                part => short.push(part),
            }
        }
        m.s3.put(&short.join("/"), body.as_bytes());
        let before = m.data_of("b", &name, m.files());
        let out = m.run("b", &["session", "resolve", &name, "--keep", "remote"]);
        let said = text(&out);
        assert_ne!(out.status.code(), Some(0), "{object}: {said}");
        assert!(said.contains(&name), "{said}");
        assert!(said.contains(object), "{said}");
        assert_eq!(m.holds(body.as_bytes()), Vec::<PathBuf>::new(), "{object}");
        assert_eq!(m.data_of("b", &name, m.files()), before, "{object}");
        // With the object gone, the same command works.
        m.s3.remove(&key);
        m.s3.remove(&short.join("/"));
        m.ok("b", &["session", "resolve", &name, "--keep", "remote"]);
    }
}

/// `list` with `key` named in it too, for a file holding `bytes`.
fn listing(list: &[u8], key: &str, bytes: &[u8]) -> Vec<u8> {
    let mut list: Value = serde_json::from_slice(list).unwrap();
    list["keys"][key] = json!({
        "created_at": "2026-01-01T00:00:00Z",
        "size": bytes.len(),
        "hash": koto::cache::sha256_hex(bytes),
    });
    serde_json::to_vec(&list).unwrap()
}

/// A refusal says which session and key, and how to go on.
fn names_the_key(out: &Output, name: &str, key: &str) {
    let said = text(out);
    assert_ne!(out.status.code(), Some(0), "{said}");
    assert!(said.contains(&format!("session '{name}'")), "{said}");
    assert!(said.contains(key), "{said}");
    assert!(said.contains("start a new one for the work"), "{said}");
    for not in ["session replace", "--keep remote", "--keep local"] {
        assert!(!said.contains(not), "{not}: {said}");
    }
}

#[test]
fn resolve_keeps_no_context_list_that_names_a_file_elsewhere() {
    let m = Machines::new();
    let private = b"a file of this machine's";
    let outside = m.root.join("outside.txt");
    std::fs::write(&outside, private).unwrap();
    let absolute = outside.to_str().unwrap();
    let keys = [
        "../../../../../outside.txt",
        absolute,
        "Workflows/Publish-Location",
    ];
    for (i, bad) in keys.into_iter().enumerate() {
        let name = format!("s{i}");
        m.standing(&name, "work.md");
        m.pipe("a", &["context", "add", &name, "note"], b"kept");
        m.run("b", &["next", &name]);
        let list = format!("{}ctx/manifest.json", m.place(&name));
        let good = m.s3.object(&list).unwrap();
        m.s3.put(&list, &listing(&good, bad, private));
        let before = m.data_of("b", &name, m.files());
        let out = m.run("b", &["session", "resolve", &name, "--keep", "remote"]);
        names_the_key(&out, &name, bad);
        assert_eq!(m.data_of("b", &name, m.files()), before, "{bad}");
        // With the list right again, the same command works.
        m.s3.put(&list, &good);
        m.ok("b", &["session", "resolve", &name, "--keep", "remote"]);
    }
}

/// A list an earlier koto kept, with a key that leads out of the folder.
#[test]
fn a_kept_context_list_sends_no_file_from_elsewhere() {
    let m = Machines::new();
    let private = b"a file of this machine's";
    let outside = m.root.join("outside.txt");
    std::fs::write(&outside, private).unwrap();
    let absolute = outside.to_str().unwrap();
    for (i, bad) in ["../../../../../outside.txt", absolute]
        .into_iter()
        .enumerate()
    {
        let name = format!("s{i}");
        m.standing(&name, "work.md");
        m.pipe("a", &["context", "add", &name, "note"], b"kept");
        let list = m.sessions("a").join(&name).join("ctx/manifest.json");
        let bytes = listing(&std::fs::read(&list).unwrap(), bad, private);
        std::fs::write(&list, bytes).unwrap();
        let place = m.place(&name);
        let held = |m: &Machines| -> Vec<_> {
            let keys = m.s3.keys_under(&place).into_iter();
            keys.map(|k| (m.s3.object(&k), k)).collect()
        };
        let before = held(&m);
        let out = m.run("a", &["session", "resolve", &name, "--keep", "local"]);
        names_the_key(&out, &name, bad);
        assert_eq!(held(&m), before, "{bad}");
        for key in m.s3.keys() {
            assert_ne!(m.s3.object(&key).unwrap(), private, "{key}");
        }
    }
    // What the refusal says to do works.
    m.standing("fresh", "work.md");
    m.pipe("a", &["context", "add", "fresh", "note"], b"kept");
}

/// The same list, met by a flush that has to look at every key.
#[test]
fn a_flush_reads_no_file_from_elsewhere() {
    let m = Machines::new();
    let private = b"a file of this machine's";
    std::fs::write(m.root.join("outside.txt"), private).unwrap();
    let bad = "../../../../../outside.txt";
    m.standing("s", "work.md");
    m.pipe("a", &["context", "add", "s", "note"], b"kept");
    let dir = m.sessions("a").join("s");
    let list = dir.join("ctx/manifest.json");
    let bytes = listing(&std::fs::read(&list).unwrap(), bad, private);
    std::fs::write(&list, bytes).unwrap();
    // A record that can't be read makes every listed key owed.
    std::fs::write(dir.join("cloud-ctx-owed.json"), "not a record").unwrap();
    let out = m.run("a", &["session", "flush", "s"]);
    names_the_key(&out, "s", bad);
    let hash = koto::cache::sha256_hex(private);
    for (path, bytes) in m.files() {
        let held = String::from_utf8_lossy(&bytes);
        assert!(path == list || !held.contains(&hash), "{}", path.display());
    }
}

#[test]
fn a_display_key_in_another_letter_case_is_not_stored() {
    let m = Machines::new();
    m.standing("s", "work.md");
    let mut cmd = m.cmd_in("a", &m.ws);
    let out = cmd
        .args(["context", "add", "s", "Workflows/Publish-Location"])
        .write_stdin("/some/folder")
        .output()
        .unwrap();
    let said = text(&out);
    assert_ne!(out.status.code(), Some(0), "{said}");
    assert!(said.contains("'workflows/publish-location'"), "{said}");
    assert_eq!(m.holds(b"/some/folder"), Vec::<PathBuf>::new());
}

#[test]
fn import_refuses_a_record_name_it_cant_use_and_writes_nothing() {
    for object in [
        "ctx/koto/links/pin/../../../../../written",
        "ctx/koto/decisions/../../../../../written",
        "ctx/koto/packets//written",
    ] {
        let m = Machines::new();
        m.standing("s", "work.md");
        let from = m.root.join("from");
        m.move_place("s", &from);
        let from = from.to_str().unwrap();
        let bytes = b"from the bucket";
        m.s3.put(&format!("{}{object}", m.place("s")), bytes);
        let args = ["session", "import", "s", "--from", from, "--as", "copy"];
        let args = [&args[..], &["--trust-template"]].concat();
        let out = m.run("b", &args);
        let said = text(&out);
        assert_ne!(out.status.code(), Some(0), "{object}: {said}");
        assert!(said.contains("'s'"), "{said}");
        assert!(said.contains(object), "{said}");
        assert_eq!(m.holds(bytes), Vec::<PathBuf>::new(), "{object}");
        assert!(!m.sessions("b").join("copy").exists(), "{object}: {said}");
    }
}

// ---- what relies on the recorded path ----

#[test]
fn a_session_runs_on_both_machines_from_a_file_and_inline() {
    let m = Machines::new();
    m.standing("filed", "work.md");
    m.ok("b", &["next", "filed"]);
    assert_eq!(m.ran().trim(), OWN);

    let inline = std::fs::read(m.ws.join("work.md")).unwrap();
    m.pipe("a", &["init", "inline", "--from-stdin"], &inline);
    m.go("a", "inline");
    assert_eq!(m.ran().trim(), OWN);
    m.ok("a", &["next", "inline"]);
    assert_eq!(m.ran().trim(), OWN);
}

#[test]
fn an_imported_session_runs_from_its_own_copy_of_the_template() {
    for trusted in [true, false] {
        let m = Machines::new();
        // Machine b keeps its own cache here, since machine a goes away.
        let cache = m.root.join("b/koto-home/cache");
        std::fs::remove_file(&cache).unwrap();
        std::fs::create_dir(&cache).unwrap();
        m.standing("s", "work.md");
        m.move_place("s", &m.root.join("from"));
        let from = m.root.join("from");
        let from = from.to_str().unwrap();
        if !trusted {
            let out = m.run("b", &["template", "compile", "work.md"]);
            assert!(out.status.success(), "{}", text(&out));
        }
        std::fs::remove_dir_all(m.root.join("a")).unwrap();
        let mut args = vec!["session", "import", "s", "--from", from, "--as", "copy"];
        if trusted {
            args.push("--trust-template");
        }
        let out = m.run("b", &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        m.ran();
        m.ok("b", &["next", "copy"]);
        assert_eq!(m.ran().trim(), OWN, "trusted: {trusted}");
    }
}

#[test]
fn a_child_at_a_relative_path_is_compiled_beside_its_parents_template() {
    let m = Machines::new();
    m.ok("a", &["init", "par", "--template", "parent.md"]);
    let tasks = r#"{"tasks":[{"name":"one"},{"name":"two","template":"work.md"}]}"#;
    m.ok("a", &["next", "par", "--with-data", tasks]);
    for child in ["par.one", "par.two"] {
        m.go("a", child);
        assert_eq!(m.ran().trim(), OWN, "{child}");
    }
}
