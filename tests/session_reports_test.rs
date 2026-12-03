//! `koto session reports NAME [--json]` through the real binary on the local
//! backend: the sessions `init --dispatched-by` and `session link` record
//! under their dispatcher, a pointer with no dispatched-by link behind it,
//! the unverified pointers a read counts and leaves alone, a dispatcher that
//! predates the record, a failed pointer write, and the refusals.
//!
//! Every koto process runs in its own temporary directory, under a scratch
//! `HOME` and `KOTO_HOME`, with every `KOTO_*` variable inherited from the
//! test's environment removed and `CLAUDE_CODE_SESSION_ID` removed. Each
//! test checks that koto resolves its store under that directory before it
//! runs anything else.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::collections::BTreeMap;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: reports-test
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
        let template = root.join("reports-test.md");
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
    /// temporary directory, so no command here reaches a real store.
    fn assert_scratch_store(&self) {
        let out = self.cmd().args(["session", "dir"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let resolved = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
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

    fn log(&self, name: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    /// `<sessions>/<holder>/ctx/koto/dispatched`.
    fn area(&self, holder: &str) -> PathBuf {
        self.sessions()
            .join(holder)
            .join("ctx")
            .join("koto")
            .join("dispatched")
    }

    /// The link file `child` holds for the dispatcher `holder`.
    fn link_file(&self, child: &str, holder: &str) -> PathBuf {
        self.sessions()
            .join(child)
            .join("ctx")
            .join("koto")
            .join("links")
            .join("dispatched-by")
            .join(holder)
    }

    fn init(&self, name: &str) {
        self.ok(&["init", name, "--template", self.template.to_str().unwrap()]);
    }

    fn init_by(&self, name: &str, dispatcher: &str) -> std::process::Output {
        self.ok(&[
            "init",
            name,
            "--template",
            self.template.to_str().unwrap(),
            "--dispatched-by",
            dispatcher,
        ])
    }

    fn session_id(&self, name: &str) -> String {
        let content = std::fs::read_to_string(self.log(name)).unwrap();
        let header: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
        header["session_id"].as_str().unwrap().to_string()
    }

    /// `koto session reports NAME --json`, expecting exit 0.
    fn reports(&self, name: &str) -> Value {
        let out = self.ok(&["session", "reports", name, "--json"]);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout is not JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn pointer_body(&self, id: &str) -> String {
        format!("{{\"v\":1,\"holder_session_id\":\"{id}\"}}\n")
    }
}

fn report_names(reports: &Value) -> Vec<String> {
    reports["reports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect()
}

/// Every path under `dir` (relative) with its bytes; a directory maps to
/// nothing and a symlink to its target.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                let target = target.display().to_string().into_bytes();
                out.insert(format!("{rel} -> symlink"), target);
            } else if meta.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                visit(root, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(dir, dir, &mut out);
    out
}

#[test]
fn lists_children_recorded_by_init_and_link() {
    let env = Env::new();
    env.init("d");
    env.init_by("b", "d");
    env.init_by("a", "d");
    env.init("c");
    env.ok(&["session", "link", "c", "--dispatched-by", "d"]);

    let reports = env.reports("d");
    assert_eq!(reports["v"], 1);
    assert_eq!(reports["store"], "local");
    assert_eq!(reports["session"], "d");
    assert_eq!(reports["session_id"], env.session_id("d"));
    assert_eq!(reports["state"], "recorded");
    assert_eq!(reports["complete"], true);
    assert_eq!(reports["unverified"], 0);
    assert_eq!(report_names(&reports), ["a", "b", "c"]);
    let list = reports["reports"].as_array().unwrap();
    for (report, via) in list.iter().zip(["init", "init", "link"]) {
        let name = report["name"].as_str().unwrap();
        assert_eq!(report["session_id"], env.session_id(name), "{report}");
        assert_eq!(report["via"], via, "{report}");
        assert!(report["at"].as_str().is_some_and(|at| !at.is_empty()));
        let pointer = env.area("d").join(name);
        assert_eq!(
            std::fs::read_to_string(&pointer).unwrap(),
            env.pointer_body(&env.session_id(name))
        );
    }

    let out = env.ok(&["session", "reports", "d"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    for (line, (name, via)) in lines
        .iter()
        .zip([("a", "init"), ("b", "init"), ("c", "link")])
    {
        let fields: Vec<&str> = line.split("  ").collect();
        assert_eq!(fields.len(), 3, "{line:?}");
        assert_eq!(fields[0], name);
        assert_eq!(fields[1], via);
        assert_ne!(fields[2], "-");
    }
}

#[test]
fn a_session_dispatched_without_a_pointer_is_not_found_by_a_scan() {
    let env = Env::new();
    env.init("d");
    env.init_by("b", "d");
    env.init("decoy");
    // The decoy's link to d is copied from a real one, but nothing ever
    // wrote a pointer for it.
    let body = std::fs::read(env.link_file("b", "d")).unwrap();
    let decoy_link = env.link_file("decoy", "d");
    std::fs::create_dir_all(decoy_link.parent().unwrap()).unwrap();
    std::fs::write(&decoy_link, body).unwrap();

    let reports = env.reports("d");
    assert_eq!(report_names(&reports), ["b"]);
    assert_eq!(reports["unverified"], 0);
    assert_eq!(reports["complete"], true);
}

/// Pins that the verb builds no backend. Building one runs the layout
/// migration, which moves the entries of a 16-hex-character directory into
/// the sessions directory (`migrate_if_needed` in `src/session/local.rs`).
#[test]
fn the_read_leaves_an_old_layout_directory_alone() {
    let env = Env::new();
    env.init("d");
    env.init_by("b", "d");
    let old_layout = env.sessions().join("0123456789abcdef");
    let legacy = old_layout.join("legacy-session");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("note.txt"), b"old layout").unwrap();
    let before = snapshot(&env.koto_home);

    let reports = env.reports("d");
    assert_eq!(report_names(&reports), ["b"]);
    let out = env.ok(&["session", "reports", "d"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let firsts: Vec<&str> = text
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(firsts, ["b"]);
    for line in text.lines() {
        assert_eq!(line, line.trim_end(), "trailing space in {line:?}");
    }

    assert_eq!(snapshot(&env.koto_home), before);
    assert!(legacy.join("note.txt").is_file());
    assert!(!env.sessions().join("legacy-session").exists());
}

#[test]
fn unverified_pointers_are_counted_not_reported_and_left_alone() {
    let env = Env::new();
    env.init("d");
    env.init_by("good", "d");
    let area = env.area("d");

    // (a) a real dispatched session whose pointer records another id.
    env.init_by("wrongid", "d");
    std::fs::write(
        area.join("wrongid"),
        env.pointer_body("00000000-0000-4000-8000-000000000000"),
    )
    .unwrap();
    // (b) a real session with the right id but no link to d.
    env.init("nolink");
    std::fs::write(
        area.join("nolink"),
        env.pointer_body(&env.session_id("nolink")),
    )
    .unwrap();
    // (c) a pointer naming a session that doesn't exist.
    std::fs::write(
        area.join("ghost"),
        env.pointer_body("11111111-1111-4111-8111-111111111111"),
    )
    .unwrap();
    // (d) a symlink to a real child's pointer.
    symlink("good", area.join("sym")).unwrap();
    // (e) a body that isn't a pointer.
    std::fs::write(area.join("malformed"), b"not json").unwrap();

    let before = snapshot(&env.koto_home);
    let reports = env.reports("d");
    assert_eq!(report_names(&reports), ["good"]);
    assert_eq!(reports["unverified"], 5, "{reports}");
    assert_eq!(reports["complete"], false);
    assert_eq!(reports["state"], "recorded");

    let out = env.ok(&["session", "reports", "d"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.lines().any(|l| l == "unverified: 5"), "{text}");
    assert_eq!(text.lines().filter(|l| l.starts_with("good  ")).count(), 1);

    assert_eq!(snapshot(&env.koto_home), before);
    assert!(std::fs::symlink_metadata(area.join("sym"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read(area.join("malformed")).unwrap(), b"not json");
}

#[test]
fn a_holder_from_before_the_record_reads_predates_record() {
    let env = Env::new();
    env.init("d");
    // An older holder has no dispatched directory.
    std::fs::remove_dir(env.area("d")).unwrap();

    let out = env.init_by("child", "d");
    assert!(out.status.success());
    assert!(env.link_file("child", "d").is_file());
    assert!(
        !env.area("d").exists(),
        "the child created the holder's directory"
    );

    let reports = env.reports("d");
    assert_eq!(reports["state"], "predates_record");
    assert_eq!(reports["complete"], false);
    assert_eq!(reports["reports"], serde_json::json!([]));

    let out = env.ok(&["session", "reports", "d"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.lines().any(|l| l == "state: predates_record"),
        "{text}"
    );
}

#[test]
fn a_failed_pointer_write_leaves_init_untouched() {
    // Root ignores directory modes, so the write can't be made to fail.
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let env = Env::new();
    env.init("d");
    let area = env.area("d");
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o500)).unwrap();
    let out = env.run(&[
        "init",
        "child",
        "--template",
        env.template.to_str().unwrap(),
        "--dispatched-by",
        "d",
    ]);
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        out.status.success(),
        "init failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could not record 'child' under 'd' for session reports"),
        "{stderr}"
    );
    assert!(env.link_file("child", "d").is_file());
    assert_eq!(std::fs::read_dir(&area).unwrap().count(), 0);
    let reports = env.reports("d");
    assert_eq!(reports["reports"], serde_json::json!([]));
}

#[test]
fn an_empty_recorded_holder_and_bad_names() {
    let env = Env::new();
    env.init("d");
    let reports = env.reports("d");
    assert_eq!(reports["state"], "recorded");
    assert_eq!(reports["complete"], true);
    assert_eq!(reports["unverified"], 0);
    assert_eq!(reports["reports"], serde_json::json!([]));
    let out = env.ok(&["session", "reports", "d"]);
    assert!(out.stdout.is_empty(), "{out:?}");

    for bad in ["../x", "Bad Name"] {
        let out = env.run(&["session", "reports", bad]);
        assert_eq!(out.status.code(), Some(2), "{bad}: {out:?}");
    }

    let out = env.run(&["session", "reports", "nope", "--json"]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    let last = stderr.lines().rfind(|l| !l.trim().is_empty()).unwrap();
    let body: Value = serde_json::from_str(last).unwrap();
    assert_eq!(body["unknown"], serde_json::json!(["nope"]));
    assert_eq!(body["command"], "session reports");
}

#[test]
fn a_fresh_sessions_no_op_remove_leaves_no_manifest_lock() {
    let env = Env::new();
    env.init("d");
    env.ok(&["context", "remove", "d", "some/key"]);
    let ctx = env.sessions().join("d").join("ctx");
    assert!(!ctx.join("manifest.lock").exists());
    assert!(!ctx.join("manifest.json").exists());
}
