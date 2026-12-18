//! `koto session needed` over the path index (`<sessions>/.path-index.jsonl`)
//! through the real binary on the local backend: the index answers as the
//! exact scan does, a missing index falls back with one stderr notice, and
//! the verb writes nothing.
//!
//! Every test builds its sessions in its own temporary directory under a
//! scratch `HOME` and `KOTO_HOME`. The filesystem type is faked as a trusted
//! one (a debug-build switch), so the tests don't depend on what the
//! temporary directory sits on.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: needed-index-test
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
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## done

Done.
"#;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    koto_home: PathBuf,
    cache: PathBuf,
    template: PathBuf,
}

/// One run of the verb.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The answer line: stdout for 0 and 1, the last stderr line for 2.
    fn line(&self) -> String {
        let text = if self.code == 2 {
            &self.stderr
        } else {
            &self.stdout
        };
        text.trim_end_matches('\n')
            .lines()
            .last()
            .unwrap_or("")
            .to_string()
    }

    /// The notice lines on stderr: every one that isn't the answer.
    fn notices(&self) -> Vec<&str> {
        let lines: Vec<&str> = self.stderr.lines().collect();
        let keep = if self.code == 2 {
            lines.len().saturating_sub(1)
        } else {
            lines.len()
        };
        lines[..keep].to_vec()
    }
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let cache = root.join("cache");
        for d in [&home, &koto_home, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("needed-index-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            cache,
            template,
        };
        let out = env
            .cmd(&env.root)
            .args(["session", "dir"])
            .output()
            .unwrap();
        assert_eq!(
            PathBuf::from(String::from_utf8(out.stdout).unwrap().trim()),
            env.koto_home,
            "koto must resolve its root to the scratch KOTO_HOME"
        );
        env
    }

    fn cmd(&self, cwd: &Path) -> Command {
        let mut cmd = koto_command::koto();
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("KOTO_HOME", &self.koto_home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("KOTO_TEST_PATH_INDEX_FSTYPE", "ext4")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_WORKFLOWS_DIR")
            .env_remove("KOTO_ANCHOR")
            .env_remove("KOTO_AUTHORITY")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        cmd
    }

    fn sessions(&self) -> PathBuf {
        self.koto_home.join("sessions")
    }

    fn index(&self) -> PathBuf {
        self.sessions().join(".path-index.jsonl")
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.root.join(rel);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.cmd(cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn init(&self, name: &str, at: &Path) {
        self.init_with(name, at, &[]);
    }

    fn init_with(&self, name: &str, at: &Path, extra: &[&str]) {
        let mut args = vec!["init", name, "--template", self.template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(at, &args);
    }

    fn finish(&self, name: &str, at: &Path) {
        self.ok(
            at,
            &[
                "next",
                name,
                "--with-data",
                r#"{"go": "yes"}"#,
                "--no-cleanup",
            ],
        );
    }

    fn rebuild(&self) -> String {
        self.ok(&self.root, &["session", "path-index", "rebuild"])
    }

    fn needed(&self, path: &Path) -> Run {
        let out = self
            .cmd(&self.root)
            .args(["session", "needed", path.to_str().unwrap()])
            .output()
            .unwrap();
        Run {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }

    /// Every file and directory under the sessions directory, with its
    /// bytes, so an added, removed or changed entry shows.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![self.sessions()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                let meta = std::fs::symlink_metadata(&p).unwrap();
                if meta.is_dir() {
                    out.insert(p.clone(), b"dir".to_vec());
                    stack.push(p);
                } else {
                    out.insert(p.clone(), std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }
}

/// Three sessions: a running one anchored under `instance`, a terminal one
/// under it, and a running one anchored elsewhere.
fn three_sessions(env: &Env) -> (PathBuf, PathBuf) {
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("under-running", &instance);
    env.init("under-done", &instance);
    env.finish("under-done", &instance);
    env.init("elsewhere-running", &elsewhere);
    (instance, elsewhere)
}

#[test]
fn needed_from_the_index_matches_the_scan_and_prints_no_notice() {
    let env = Env::new();
    let (instance, elsewhere) = three_sessions(&env);
    // A witness is written only for a log whose ctime is 2 seconds old.
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let report = env.rebuild();
    assert!(report.contains("3 sessions, 3 with a witness"), "{report}");

    for path in [&instance, &elsewhere, &env.root, &env.dir("ws/empty")] {
        let with_index = env.needed(path);
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);

        std::fs::rename(env.index(), env.root.join("index.aside")).unwrap();
        let without = env.needed(path);
        std::fs::rename(env.root.join("index.aside"), env.index()).unwrap();

        assert_eq!(with_index.code, without.code, "{path:?}");
        assert_eq!(with_index.line(), without.line(), "{path:?}");
        assert_eq!(without.notices().len(), 1, "{:?}", without.stderr);
    }

    let on_instance = env.needed(&instance);
    assert_eq!(on_instance.code, 1);
    assert!(
        on_instance.line().contains("session under-running"),
        "{}",
        on_instance.line()
    );
}

#[test]
fn a_missing_index_prints_one_notice_and_the_answer_is_last() {
    let env = Env::new();
    let (instance, _) = three_sessions(&env);
    assert!(!env.index().exists());
    let run = env.needed(&instance);
    assert_eq!(run.code, 1);
    assert_eq!(run.notices().len(), 1, "{:?}", run.stderr);
    assert!(
        run.notices()[0].contains("koto session path-index rebuild"),
        "{:?}",
        run.notices()
    );
    assert_eq!(run.stdout.lines().count(), 1, "{:?}", run.stdout);
}

#[test]
fn a_directory_with_no_session_under_it_is_not_needed_with_or_without_the_index() {
    let env = Env::new();
    three_sessions(&env);
    let empty = env.dir("ws/nothing-here");
    let without = env.needed(&empty);
    env.rebuild();
    let with_index = env.needed(&empty);
    assert_eq!(without.code, 0);
    assert_eq!(with_index.code, 0);
    assert_eq!(with_index.line(), "not needed");
    assert_eq!(without.line(), with_index.line());
    assert!(with_index.notices().is_empty());
}

#[test]
fn needed_leaves_the_index_and_the_sessions_directory_byte_identical() {
    let env = Env::new();
    let (instance, elsewhere) = three_sessions(&env);
    env.rebuild();
    let before = env.snapshot();
    for path in [&instance, &elsewhere, &env.root] {
        env.needed(path);
    }
    assert_eq!(before, env.snapshot());
    std::fs::remove_file(env.index()).unwrap();
    let before = env.snapshot();
    env.needed(&instance);
    assert_eq!(before, env.snapshot());
}

/// A successor anchored outside the path releases it. The successor isn't a
/// candidate (it is anchored elsewhere), so only the lineage closure over the
/// index's continues rows brings it into the judged set.
#[test]
fn a_successor_outside_the_path_releases_it_through_the_index_too() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("v1", &instance);
    env.init_with("v2", &elsewhere, &["--continues", "v1"]);
    std::thread::sleep(std::time::Duration::from_millis(2300));
    env.rebuild();
    let with_index = env.needed(&instance);
    assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
    std::fs::remove_file(env.index()).unwrap();
    let without = env.needed(&instance);
    assert_eq!(without.code, 0, "{}", without.line());
    assert_eq!(with_index.code, without.code);
    assert_eq!(with_index.line(), without.line());
}
