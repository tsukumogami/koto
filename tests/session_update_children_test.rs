//! `koto session update --execution-dir` of a parent and its children, on
//! the local backend (koto#698).
//!
//! A parent's directory change used to leave its running children in the
//! old directory without a word. Now the output names the live children it
//! leaves behind (`execution_dir.left`), and `--children` changes theirs
//! too, each with its own `execution_dir_changed` event. Terminal children,
//! children already in the new directory and grandchildren are neither
//! named nor changed.

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// A session that stays in its first state until told otherwise.
const LIVE: &str = r#"---
name: live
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

/// A session that is terminal from the start.
const FINISHED: &str = r#"---
name: finished
version: "1.0"
initial_state: done
states:
  done:
    terminal: true
---

## done

Done.
"#;

fn koto_cmd(home: &Path, dir: &Path) -> Command {
    let mut cmd = koto_command::koto();
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.current_dir(dir);
    cmd.env("HOME", home);
    cmd.env("KOTO_SESSIONS_BASE", home.join("sessions"));
    cmd
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        let last = self
            .stdout
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("");
        serde_json::from_str(last).unwrap_or(Value::Null)
    }

    fn describe(&self) -> String {
        format!(
            "exit {}; stdout: {}; stderr: {}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// A parent `p` in `old` with three children: `live` (live, in `old`),
/// `there` (live, already in `new`) and `finished` (terminal), and a live
/// grandchild `grand` under `live`, also in `old`.
struct Tree {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    old: PathBuf,
    new: PathBuf,
}

impl Tree {
    fn new() -> Tree {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let old = root.join("old");
        let new = root.join("new");
        for d in [&home, &old, &new] {
            std::fs::create_dir_all(d).unwrap();
        }
        let tree = Tree {
            _tmp: tmp,
            home,
            old,
            new,
        };
        let live = tree.template("live.md", LIVE);
        let finished = tree.template("finished.md", FINISHED);
        tree.ok(&["init", "p", "--template", &live]);
        for (name, template, parent) in [
            ("live", &live, "p"),
            ("there", &live, "p"),
            ("finished", &finished, "p"),
            ("grand", &live, "live"),
        ] {
            tree.ok(&["init", name, "--template", template, "--parent", parent]);
        }
        let new = tree.new.to_str().unwrap().to_string();
        tree.ok(&["session", "update", "there", "--execution-dir", &new]);
        tree
    }

    fn template(&self, file: &str, body: &str) -> String {
        let path = self.home.join(file);
        std::fs::write(&path, body).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn run(&self, args: &[&str]) -> Run {
        let output = koto_cmd(&self.home, &self.old).args(args).output().unwrap();
        Run {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        }
    }

    fn ok(&self, args: &[&str]) -> Value {
        let run = self.run(args);
        assert_eq!(run.code, 0, "{args:?}: {}", run.describe());
        run.json()
    }

    fn update(&self, extra: &[&str]) -> Run {
        let new = self.new.to_str().unwrap().to_string();
        let mut args = vec!["session", "update", "p", "--execution-dir", new.as_str()];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    fn state_lines(&self, name: &str) -> Vec<String> {
        let path = self
            .home
            .join("sessions")
            .join(name)
            .join(format!("koto-{name}.state.jsonl"));
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn header(&self, name: &str) -> Value {
        serde_json::from_str(&self.state_lines(name)[0]).unwrap()
    }

    fn dir_changes(&self, name: &str) -> Vec<Value> {
        self.state_lines(name)
            .iter()
            .skip(1)
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["type"] == "execution_dir_changed")
            .collect()
    }

    fn dir_of(&self, name: &str) -> Value {
        self.header(name)["execution_dir"].clone()
    }
}

/// Without `--children`, only the parent changes, and the live child still
/// in the old directory is named under `left`; the child already in the new
/// directory, the terminal child and the grandchild aren't.
#[test]
fn a_parent_s_directory_change_names_the_live_children_it_leaves() {
    let tree = Tree::new();
    let before: Vec<Vec<String>> = ["live", "there", "finished", "grand"]
        .iter()
        .map(|n| tree.state_lines(n))
        .collect();

    let run = tree.update(&[]);
    assert_eq!(run.code, 0, "{}", run.describe());
    let out = run.json();
    assert_eq!(out["execution_dir"]["changed"], true, "{}", run.describe());
    assert_eq!(
        out["execution_dir"]["left"],
        serde_json::json!(["live"]),
        "{}",
        run.describe()
    );
    assert!(out["execution_dir"]["children"].is_null());
    assert_eq!(tree.dir_of("p"), tree.new.to_str().unwrap());

    let after: Vec<Vec<String>> = ["live", "there", "finished", "grand"]
        .iter()
        .map(|n| tree.state_lines(n))
        .collect();
    assert_eq!(before, after, "no child was written");
}

/// With `--children`, the live child in the old directory gets its own
/// event and the new directory; the others are left as they were, and
/// `left` is empty.
#[test]
fn children_carries_the_live_children_each_with_its_own_event() {
    let tree = Tree::new();
    let untouched: Vec<Vec<String>> = ["there", "finished", "grand"]
        .iter()
        .map(|n| tree.state_lines(n))
        .collect();
    let finished_dir = tree.dir_of("finished");

    let run = tree.update(&["--children"]);
    assert_eq!(run.code, 0, "{}", run.describe());
    let out = run.json();
    assert_eq!(out["execution_dir"]["left"], serde_json::json!([]));
    let carried = out["execution_dir"]["children"].as_array().unwrap();
    assert_eq!(carried.len(), 1, "{}", run.describe());
    assert_eq!(carried[0]["name"], "live");
    assert_eq!(carried[0]["changed"], true);
    assert_eq!(carried[0]["from"], tree.old.to_str().unwrap());
    assert_eq!(carried[0]["to"], tree.new.to_str().unwrap());

    assert_eq!(tree.dir_of("live"), tree.new.to_str().unwrap());
    let changes = tree.dir_changes("live");
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["payload"]["to"], tree.new.to_str().unwrap());
    assert_eq!(tree.dir_changes("p").len(), 1);

    let after: Vec<Vec<String>> = ["there", "finished", "grand"]
        .iter()
        .map(|n| tree.state_lines(n))
        .collect();
    assert_eq!(untouched, after, "the other sessions were not written");
    assert_eq!(tree.dir_of("finished"), finished_dir);
    assert_eq!(tree.dir_of("grand"), tree.old.to_str().unwrap());
}

/// `--children` needs `--execution-dir`: on its own it is a usage error and
/// nothing is written.
#[test]
fn children_without_a_directory_is_a_usage_error() {
    let tree = Tree::new();
    let before = tree.state_lines("p");
    let run = tree.run(&["session", "update", "p", "--children"]);
    assert_eq!(run.code, 2, "{}", run.describe());
    let run = tree.run(&["session", "update", "p", "--intent", "x", "--children"]);
    assert_eq!(run.code, 2, "{}", run.describe());
    assert_eq!(tree.state_lines("p"), before);
}

/// A carried child with a `background: true` run in flight refuses the
/// whole update before anything is written, the parent's change included.
#[cfg(unix)]
#[test]
fn a_carried_child_s_background_run_refuses_the_whole_update() {
    let tree = Tree::new();
    let child_dir = tree.home.join("sessions").join("live");
    let lock = plant_background_run(&child_dir);
    let before = tree.state_lines("p");

    let run = tree.update(&["--children"]);
    assert_eq!(run.code, 2, "{}", run.describe());
    assert!(
        run.stdout.contains("background_run_in_flight"),
        "{}",
        run.describe()
    );
    assert_eq!(tree.state_lines("p"), before, "the parent wasn't changed");
    assert_eq!(tree.dir_of("live"), tree.old.to_str().unwrap());

    // Without `--children` the child's run doesn't hold the parent's change.
    let run = tree.update(&[]);
    assert_eq!(run.code, 0, "{}", run.describe());
    drop(lock);
}

/// Make `dir` read as holding a `background: true` run in flight, the way
/// a running one does, and return the handle that keeps it so.
#[cfg(unix)]
fn plant_background_run(dir: &Path) -> std::fs::File {
    use std::os::fd::AsRawFd;

    let run = dir.join("runs").join("run-1");
    std::fs::create_dir_all(&run).unwrap();
    let path = run.join("run.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    // SAFETY: flock on a file descriptor this function owns.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "lock {}", path.display());
    file
}
