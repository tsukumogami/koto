//! The local successor pointer: `koto init S --continues P` and
//! `koto session link S --continues P` leave
//! `<sessions>/<P>/ctx/koto/continued-by/<Sp>/<S>` and the store's
//! `.continued-by-since` stamp, a failed write is owed and repaired by the
//! next tick, and removing or moving `S` takes its pointer along.
//!
//! Every koto process runs in its own temporary directory, under a scratch
//! `HOME` and `KOTO_HOME`, with every `KOTO_*` variable inherited from the
//! test's environment removed and `CLAUDE_CODE_SESSION_ID` removed. Each
//! test checks that koto resolves its store under that directory before it
//! runs anything else.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: continued-by-test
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
    work: PathBuf,
    template: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        let koto_home = root.join("koto-home");
        let cache = root.join("cache");
        let work = root.join("work");
        for d in [&home, &koto_home, &cache, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        let template = root.join("continued-by-test.md");
        std::fs::write(&template, TEMPLATE).unwrap();
        let env = Env {
            _tmp: tmp,
            root,
            home,
            koto_home,
            cache,
            work,
            template,
        };
        env.assert_scratch_store();
        env
    }

    /// koto resolves its root to this test's `KOTO_HOME`, inside its own
    /// temporary directory, and its backend is the local one, so no command
    /// here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self
            .cmd()
            .args(["session", "dir", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["backend"], "local", "{report}");
        let resolved = PathBuf::from(report["root"].as_str().unwrap());
        assert_eq!(resolved, self.koto_home);
        assert!(resolved.starts_with(&self.root));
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
            .env("XDG_CACHE_HOME", &self.cache)
            // A one-second retention, so a prune here can remove a session
            // that just finished.
            .env("KOTO_RETENTION_KEEP", "1s")
            .env("KOTO_RETENTION_IDLE_PERIOD", "1h")
            .env("KOTO_RETENTION_STALE_AFTER", "2h")
            .timeout(Duration::from_secs(60));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.cmd().args(args).output().unwrap()
    }

    /// Run `args` and expect exit 0.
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

    fn sessions(&self) -> PathBuf {
        self.koto_home.join("sessions")
    }

    fn init(&self, name: &str, extra: &[&str]) -> std::process::Output {
        let mut args = vec!["init", name, "--template", self.template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(&args)
    }

    fn header(&self, name: &str) -> Value {
        let log = self
            .sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"));
        let content = std::fs::read_to_string(log).unwrap();
        serde_json::from_str(content.lines().next().unwrap()).unwrap()
    }

    fn prefix(&self) -> String {
        koto_session_reader::session::local::prefix_for_workspace(&self.work).unwrap()
    }

    fn area(&self, pred: &str) -> PathBuf {
        self.sessions()
            .join(pred)
            .join("ctx")
            .join("koto")
            .join("continued-by")
    }

    fn pointer(&self, pred: &str, succ: &str) -> PathBuf {
        self.area(pred).join(self.prefix()).join(succ)
    }

    fn stamp(&self) -> PathBuf {
        self.sessions().join(".continued-by-since")
    }

    fn owed(&self, name: &str) -> bool {
        self.sessions()
            .join(name)
            .join(".continued-by-owed")
            .exists()
    }

    fn assert_pointer(&self, pred: &str, succ: &str) {
        let path = self.pointer(pred, succ);
        let body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(body["v"], 1, "{}", path.display());
        assert_eq!(body["holder_session_id"], self.header(succ)["session_id"]);
    }
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn init_continues_writes_the_pointer_and_the_stamp() {
    let env = Env::new();
    env.init("p", &[]);
    assert!(!env.stamp().exists(), "no successor recorded yet");
    env.init("q", &["--continues", "p"]);
    env.assert_pointer("p", "q");
    assert_eq!(
        json(&env.stamp()),
        serde_json::json!({"v": 1, "at": env.header("q")["created_at"]})
    );
    assert!(!env.owed("q"));

    // With --supersede too, and the stamp is kept as it was.
    let stamp = std::fs::read(env.stamp()).unwrap();
    env.init("r", &["--continues", "q", "--supersede"]);
    env.assert_pointer("q", "r");
    assert_eq!(std::fs::read(env.stamp()).unwrap(), stamp);
}

#[test]
fn session_link_writes_the_pointer_and_a_rerun_repairs_it() {
    let env = Env::new();
    env.init("p", &[]);
    env.init("s", &[]);
    env.ok(&["session", "link", "s", "--continues", "p"]);
    env.assert_pointer("p", "s");
    assert!(env.stamp().is_file());

    std::fs::remove_file(env.pointer("p", "s")).unwrap();
    let out = env.ok(&["session", "link", "s", "--continues", "p"]);
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed["written"], false, "the relation was already held");
    env.assert_pointer("p", "s");
}

#[test]
fn a_failed_write_warns_exits_0_and_the_next_tick_repairs_it() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: a plain syscall with no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let env = Env::new();
    env.init("p", &[]);
    let koto = env.sessions().join("p").join("ctx").join("koto");
    std::fs::set_permissions(&koto, std::fs::Permissions::from_mode(0o500)).unwrap();
    let out = env.init("s", &["--continues", "p"]);
    std::fs::set_permissions(&koto, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        stderr(&out).contains("could not record that 's' continues 'p' for session chain"),
        "{}",
        stderr(&out)
    );
    assert!(!env.pointer("p", "s").exists());
    assert!(env.owed("s"));

    let _ = env.run(&["next", "s"]);
    env.assert_pointer("p", "s");
    assert!(!env.owed("s"));
}

#[test]
fn a_removed_ctx_stays_removed() {
    let env = Env::new();
    env.init("p", &[]);
    std::fs::remove_dir_all(env.sessions().join("p").join("ctx")).unwrap();
    let out = env.init("s", &["--continues", "p"]);
    assert!(
        stderr(&out).contains("could not record"),
        "{}",
        stderr(&out)
    );
    assert!(!env.sessions().join("p").join("ctx").exists());
    assert!(env.owed("s"));
}

#[test]
fn prune_removes_the_successor_and_its_pointer_goes_with_it() {
    let env = Env::new();
    // The predecessor is still running, so the prune keeps it.
    env.init("p", &[]);
    env.init("s", &["--continues", "p"]);
    env.assert_pointer("p", "s");
    env.ok(&[
        "next",
        "s",
        "--with-data",
        r#"{"go":"yes"}"#,
        "--no-cleanup",
    ]);
    std::thread::sleep(Duration::from_millis(1300));
    env.ok(&["session", "prune", "--apply", "--all"]);
    assert!(!env.sessions().join("s").exists(), "s was not pruned");
    assert!(env.sessions().join("p").is_dir());
    assert!(!env.pointer("p", "s").exists());
    assert!(env.pointer("p", "s").parent().unwrap().is_dir());
}

#[test]
fn session_cleanup_takes_the_pointer_with_it() {
    let env = Env::new();
    env.init("p", &[]);
    env.init("s", &["--continues", "p"]);
    env.assert_pointer("p", "s");
    env.ok(&["session", "cleanup", "s"]);
    assert!(!env.sessions().join("s").exists(), "s was not cleaned up");
    assert!(!env.pointer("p", "s").exists());
}

fn chain(env: &Env, name: &str) -> Value {
    let out = env.ok(&["session", "chain", name, "--json"]);
    serde_json::from_slice(&out.stdout).unwrap()
}

fn names(chain: &Value) -> Vec<String> {
    chain["stretches"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_chain_read_from_the_predecessor_lists_its_successor_complete() {
    let env = Env::new();
    env.init("p", &[]);
    env.init("s", &["--continues", "p"]);
    let from_p = chain(&env, "p");
    assert_eq!(names(&from_p), ["p", "s"]);
    assert_eq!(from_p["stretches"][0]["complete"], true, "{from_p}");
    assert_eq!(from_p["stretches"][0]["stop"], Value::Null, "{from_p}");
    assert_eq!(
        from_p["stretches"][0]["members"][1]["joined_by"],
        "continues"
    );
    assert_eq!(chain(&env, "s"), from_p);

    // The text names both and prints no stop line.
    let out = env.ok(&["session", "chain", "p"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("stop:"), "{text}");
}

#[test]
fn a_forged_pointer_id_is_a_broken_hop_and_is_left_as_it_is() {
    let env = Env::new();
    env.init("p", &[]);
    env.init("s", &["--continues", "p"]);
    let pointer = env.pointer("p", "s");
    let forged = br#"{"v":1,"holder_session_id":"forged"}"#;
    std::fs::write(&pointer, forged).unwrap();
    let from_p = chain(&env, "p");
    assert_eq!(names(&from_p), ["p"]);
    assert_eq!(from_p["stretches"][0]["complete"], false, "{from_p}");
    assert_eq!(from_p["stretches"][0]["stop"], "broken_hop", "{from_p}");
    assert_eq!(std::fs::read(&pointer).unwrap(), forged);
}

#[test]
fn a_holder_created_before_the_stamp_predates_the_record() {
    let env = Env::new();
    env.init("old", &[]);
    // Apart by more than the millisecond koto writes times to, so `old`'s
    // creation is before the stamp's `at`.
    std::thread::sleep(Duration::from_millis(20));
    env.init("p", &[]);
    env.init("q", &["--continues", "p"]);
    assert!(env.stamp().is_file());

    let from_old = chain(&env, "old");
    assert_eq!(names(&from_old), ["old"]);
    assert_eq!(from_old["stretches"][0]["complete"], false, "{from_old}");
    assert_eq!(
        from_old["stretches"][0]["stop"], "pointers_predate_record",
        "{from_old}"
    );
    let from_q = chain(&env, "q");
    assert_eq!(names(&from_q), ["p", "q"]);
    assert_eq!(from_q["stretches"][0]["complete"], true, "{from_q}");
}
