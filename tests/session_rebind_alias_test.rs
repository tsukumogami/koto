//! `koto session rebind`, the deprecated alias of `koto session update
//! --execution-dir`, on the local backend. The cloud backend's cases are in
//! `cloud_working_dir_test.rs`.
//!
//! The alias makes the update's change through the update's own code, and
//! keeps what callers of the old command read: its stdout object, its exit
//! codes, its place and its `--to` in the help, and the
//! `execution_anchor_rebound` event they find a session's directory by.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tempfile::TempDir;

const REBOUND: &str = "execution_anchor_rebound";
const CHANGED: &str = "execution_dir_changed";
const DRIVER: &str = "sess-one";

const TEMPLATE: &str = r#"---
name: demo
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [go]
    transitions:
      - target: done
        when:
          go: go
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The whole of stdout as one JSON value.
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout isn't one JSON value ({e}): {}", self.describe()))
    }

    fn describe(&self) -> String {
        format!(
            "exit {}; stdout: {}; stderr: {}",
            self.code, self.stdout, self.stderr
        )
    }

    /// Stderr's one deprecation line names the new command.
    fn assert_deprecated_once(&self) {
        let lines: Vec<&str> = self
            .stderr
            .lines()
            .filter(|l| l.contains("deprecated"))
            .collect();
        assert_eq!(lines.len(), 1, "{}", self.describe());
        assert!(
            lines[0].contains("koto session update wf --execution-dir"),
            "{}",
            self.describe()
        );
    }
}

/// A throwaway home with session `wf` created in `old`, driven by a Claude
/// Code session whose `/workflows` folder is under the home.
struct Env {
    _root: TempDir,
    home: PathBuf,
    old: PathBuf,
    new: PathBuf,
}

fn mk(p: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

impl Env {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let home = mk(root.path().join("home"));
        let project = mk(home.join(".claude/projects/proj"));
        std::fs::write(project.join(format!("{DRIVER}.jsonl")), b"").unwrap();
        let old = mk(root.path().join("old"));
        let new = mk(root.path().join("new"));
        let template = root.path().join("demo.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _root: root,
            home,
            old,
            new,
        };
        let run = env.koto(
            &env.old,
            &["init", "wf", "--template", template.to_str().unwrap()],
        );
        assert_eq!(run.code, 0, "init: {}", run.describe());
        env
    }

    fn koto(&self, dir: &Path, args: &[&str]) -> Run {
        let output = koto_command::koto()
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("KOTO_SESSIONS_BASE", self.home.join("sessions"))
            .env("CLAUDE_CODE_SESSION_ID", DRIVER)
            .env("KOTO_TEST_TICK_WAIT_MS", "200")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        Run {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// `koto session rebind wf --to TO`, run from `to`.
    fn rebind(&self, to: &Path) -> Run {
        self.koto(to, &["session", "rebind", "wf", "--to", s(to)])
    }

    /// `koto session update wf --execution-dir TO`, run from `to`.
    fn update(&self, to: &Path) -> Run {
        self.koto(to, &["session", "update", "wf", "--execution-dir", s(to)])
    }

    fn session_dir(&self) -> PathBuf {
        self.home.join("sessions").join("wf")
    }

    fn state_path(&self) -> PathBuf {
        self.session_dir().join("koto-wf.state.jsonl")
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.state_path())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn dir(&self) -> Value {
        self.lines()[0]["execution_dir"].clone()
    }

    /// The type and payload of each directory change in the log, in order.
    fn changes(&self) -> Vec<(String, Value)> {
        self.lines()
            .into_iter()
            .skip(1)
            .filter(|e| e["type"] == REBOUND || e["type"] == CHANGED)
            .map(|e| {
                (
                    e["type"].as_str().unwrap().to_string(),
                    e["payload"].clone(),
                )
            })
            .collect()
    }

    /// The directory the `/workflows` view shows for the session.
    fn shown_dir(&self) -> Value {
        let folder = self
            .home
            .join(".claude/projects/proj")
            .join(DRIVER)
            .join("workflows");
        let file = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with("koto-") && name.ends_with(".json")
            })
            .unwrap_or_else(|| panic!("no view in {}", folder.display()));
        let view: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        view["koto"]["holdings"]["anchor"].clone()
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn a_rebind_away_and_back_prints_the_old_object_and_logs_the_old_event() {
    let env = Env::new();

    let run = env.rebind(&env.new);
    assert_eq!(run.code, 0, "{}", run.describe());
    assert_eq!(
        run.json(),
        json!({"name": "wf", "rebound": true, "from": s(&env.old), "to": s(&env.new)})
    );
    run.assert_deprecated_once();
    assert_eq!(env.dir(), s(&env.new));
    let away = (
        REBOUND.to_string(),
        json!({"from": s(&env.old), "to": s(&env.new)}),
    );
    assert_eq!(
        env.changes(),
        std::slice::from_ref(&away),
        "one event, the old one"
    );

    let run = env.rebind(&env.old);
    assert_eq!(run.code, 0, "{}", run.describe());
    assert_eq!(
        run.json(),
        json!({"name": "wf", "rebound": true, "from": s(&env.new), "to": s(&env.old)})
    );
    assert_eq!(env.dir(), s(&env.old));
    let back = (
        REBOUND.to_string(),
        json!({"from": s(&env.new), "to": s(&env.old)}),
    );
    assert_eq!(env.changes(), [away, back]);

    let tick = env.koto(&env.old, &["next", "wf"]);
    assert_eq!(tick.code, 0, "{}", tick.describe());
}

#[test]
fn a_rebind_to_the_directory_already_set_writes_nothing() {
    let env = Env::new();
    let before = std::fs::read(env.state_path()).unwrap();
    let run = env.rebind(&env.old);
    assert_eq!(run.code, 0, "{}", run.describe());
    assert_eq!(
        run.json(),
        json!({"name": "wf", "rebound": false, "from": s(&env.old), "to": s(&env.old)})
    );
    run.assert_deprecated_once();
    assert_eq!(std::fs::read(env.state_path()).unwrap(), before);
}

#[test]
fn without_to_a_rebind_takes_the_current_directory() {
    let env = Env::new();
    let run = env.koto(&env.new, &["session", "rebind", "wf"]);
    assert_eq!(run.code, 0, "{}", run.describe());
    assert_eq!(run.json()["to"], s(&env.new));
    assert_eq!(env.dir(), s(&env.new));
}

/// A caller that reads a session's directory from the latest
/// `execution_anchor_rebound` finds the new one in a log an older koto had
/// already written one to.
#[test]
fn a_rebind_after_an_older_kotos_rebind_is_the_latest_such_event() {
    let env = Env::new();
    let middle = mk(env.home.join("middle"));
    let mut lines = env.lines();
    let seq = lines.last().unwrap()["seq"].as_u64().unwrap() + 1;
    lines[0]["execution_dir"] = json!(s(&middle));
    lines.push(json!({
        "seq": seq,
        "timestamp": "2026-01-01T00:00:00Z",
        "type": REBOUND,
        "payload": {"from": s(&env.old), "to": s(&middle)},
    }));
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(env.state_path(), text).unwrap();

    let run = env.rebind(&env.new);
    assert_eq!(run.code, 0, "{}", run.describe());
    assert_eq!(run.json()["from"], s(&middle));
    let changes = env.changes();
    assert_eq!(changes.len(), 2, "{changes:?}");
    let (kind, payload) = changes.last().unwrap();
    assert_eq!(kind, REBOUND);
    assert_eq!(*payload, json!({"from": s(&middle), "to": s(&env.new)}));
}

#[test]
fn the_workflows_view_follows_updates_and_rebinds_alike() {
    let env = Env::new();
    let third = mk(env.home.join("third"));
    assert_eq!(env.update(&env.new).code, 0);
    assert_eq!(env.shown_dir(), s(&env.new));
    assert_eq!(env.rebind(&third).code, 0);
    assert_eq!(env.shown_dir(), s(&third));
    assert_eq!(env.update(&env.old).code, 0);
    assert_eq!(env.shown_dir(), s(&env.old));
    let kinds: Vec<String> = env.changes().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [CHANGED, REBOUND, CHANGED], "one event per change");
}

#[test]
fn a_refused_rebind_keeps_the_old_exit_codes_and_writes_nothing() {
    let env = Env::new();
    let before = std::fs::read(env.state_path()).unwrap();
    let file = env.home.join("file");
    std::fs::write(&file, "x").unwrap();

    let gone = env.koto(
        &env.old,
        &["session", "rebind", "nope", "--to", s(&env.new)],
    );
    let missing = env.koto(
        &env.old,
        &["session", "rebind", "wf", "--to", "/no/such/dir"],
    );
    let not_a_dir = env.koto(&env.old, &["session", "rebind", "wf", "--to", s(&file)]);
    for run in [gone, missing, not_a_dir] {
        assert_eq!(run.code, 1, "{}", run.describe());
        assert!(run.stdout.is_empty(), "{}", run.describe());
    }

    let lock = lock_file(
        &mk(env.session_dir().join("runs/run-1")).join("run.lock"),
        libc::LOCK_EX,
    );
    let run = env.rebind(&env.new);
    assert_eq!(run.code, 2, "{}", run.describe());
    let refusal = run.json();
    assert_eq!(refusal["error"]["code"], "background_run_in_flight");
    assert_eq!(refusal["error"]["run_id"], "run-1");
    assert_eq!(refusal["command"], "session rebind");
    run.assert_deprecated_once();
    drop(lock);

    // As an update does, a rebind waits for a tick in progress and then
    // refuses.
    let tick = lock_file(&env.session_dir().join("tick.lock"), libc::LOCK_SH);
    let run = env.rebind(&env.new);
    assert_eq!(run.code, 1, "{}", run.describe());
    let refusal = run.json();
    assert_eq!(refusal["error"]["code"], "concurrent_access");
    assert_eq!(refusal["command"], "session rebind");
    drop(tick);

    assert_eq!(std::fs::read(env.state_path()).unwrap(), before);
    assert_eq!(env.rebind(&env.new).code, 0);
}

/// Callers check for the command and its flag in the help before they run
/// it, so both stay visible.
#[test]
fn the_help_lists_the_command_as_deprecated_with_its_flag() {
    let env = Env::new();
    let help = env.koto(&env.old, &["session", "--help"]).stdout;
    let commands = help.split("Commands:").nth(1).unwrap();
    let line = commands
        .lines()
        .find(|l| l.split_whitespace().next() == Some("rebind"))
        .unwrap_or_else(|| panic!("no rebind under Commands: {help}"));
    assert!(line.contains("Deprecated"), "{line}");
    assert!(
        line.contains("koto session update --execution-dir"),
        "{line}"
    );

    let help = env.koto(&env.old, &["session", "rebind", "--help"]).stdout;
    let options = help.split("Options:").nth(1).unwrap();
    assert!(options.contains("--to <TO>"), "{help}");
    assert!(help.contains("Deprecated"), "{help}");
}

/// Open (creating) `path` and hold `flock` mode `mode` on it until the
/// returned file is dropped.
fn lock_file(path: &Path, mode: i32) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    // SAFETY: flock on a file descriptor this function owns.
    let rc = unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) };
    assert_eq!(rc, 0, "lock {}", path.display());
    file
}
