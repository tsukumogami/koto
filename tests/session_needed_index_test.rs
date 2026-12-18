//! `koto session needed` over the path index (`<sessions>/.path-index.jsonl`)
//! through the real binary on the local backend: the index answers as the
//! exact scan does, a missing index falls back with one stderr notice, and
//! the verb writes nothing. Then the cases where the index disagrees with
//! the store (a write after the witness, a new session, a damaged or
//! unknown-format index, an unlisted filesystem type): none of them may turn
//! a needed path into a not-needed one.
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
        self.needed_with(path, &[])
    }

    fn needed_with(&self, path: &Path, env: &[(&str, &str)]) -> Run {
        let mut cmd = self.cmd(&self.root);
        cmd.args(["session", "needed", path.to_str().unwrap()]);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        Run {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }

    fn log(&self, name: &str) -> PathBuf {
        self.sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"))
    }

    /// Replace session `name`'s state log with one whose header `edit` has
    /// changed, through a temporary file and a rename, as the real header
    /// rewrites do: a new inode and a fresh ctime.
    fn rewrite_header(&self, name: &str, edit: impl FnOnce(&mut serde_json::Value)) {
        let log = self.log(name);
        let text = std::fs::read_to_string(&log).unwrap();
        let (first, rest) = text.split_once('\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_str(first).unwrap();
        edit(&mut header);
        let tmp = log.with_extension("tmp");
        std::fs::write(&tmp, format!("{header}\n{rest}")).unwrap();
        std::fs::rename(&tmp, &log).unwrap();
    }

    /// Replace the index's lines with `edit`'s result.
    fn edit_index(&self, edit: impl FnOnce(Vec<serde_json::Value>) -> Vec<serde_json::Value>) {
        let text = std::fs::read_to_string(self.index()).unwrap();
        let rows: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let mut out = String::new();
        for row in edit(rows) {
            out.push_str(&format!("{row}\n"));
        }
        std::fs::write(self.index(), out).unwrap();
    }

    /// Run `needed` on `path` with the index and again with it set aside,
    /// require the same exit code and line, and return the run that used
    /// the index.
    fn same_as_scan(&self, path: &Path) -> (Run, Run) {
        let with_index = self.needed(path);
        let aside = self.root.join("index.aside");
        std::fs::rename(self.index(), &aside).ok();
        let without = self.needed(path);
        if aside.exists() {
            std::fs::rename(&aside, self.index()).unwrap();
        }
        assert_eq!(with_index.code, without.code, "{path:?}");
        assert_eq!(with_index.line(), without.line(), "{path:?}");
        (with_index, without)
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

/// Wait out the 2 second racy margin, so a rebuild writes witnesses.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(2300));
}

fn dir_str(p: &Path) -> serde_json::Value {
    serde_json::Value::String(p.to_str().unwrap().to_string())
}

/// After each write that can change an anchor, the answer on every path is
/// the scan's, and a session that moved under the path makes it needed.
#[test]
fn each_write_kind_that_can_move_an_anchor_answers_as_the_scan_does() {
    // init: a session added after the rebuild.
    {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init("stayer", &elsewhere);
        settle();
        env.rebuild();
        assert_eq!(env.needed(&instance).code, 0);
        env.init("newcomer", &instance);
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        assert!(with_index.line().contains("session newcomer"));
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
        env.same_as_scan(&elsewhere);
    }
    // adopt: a header with no anchor takes one.
    {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init("adopter", &elsewhere);
        env.rewrite_header("adopter", |h| {
            h["execution_dir"] = serde_json::Value::Null;
        });
        settle();
        env.rebuild();
        env.rewrite_header("adopter", |h| h["execution_dir"] = dir_str(&instance));
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        env.same_as_scan(&elsewhere);
    }
    // rebind: the real verb moves a session under the path.
    {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init("mover", &elsewhere);
        settle();
        env.rebuild();
        assert_eq!(env.needed(&instance).code, 0);
        env.ok(
            &instance,
            &[
                "session",
                "rebind",
                "mover",
                "--to",
                instance.to_str().unwrap(),
            ],
        );
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        env.same_as_scan(&elsewhere);
    }
    // rename and relocate: the session directory, its log and its header
    // name change, and its anchor stays under the path.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("before", &instance);
        settle();
        env.rebuild();
        std::fs::rename(env.sessions().join("before"), env.sessions().join("after")).unwrap();
        std::fs::rename(
            env.log("after").with_file_name("koto-before.state.jsonl"),
            env.log("after"),
        )
        .unwrap();
        env.rewrite_header("after", |h| h["workflow"] = "after".into());
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        assert!(with_index.line().contains("session after"));
    }
    // rewrite_header_identity and a pull that sets an anchor replace the
    // log: a new inode, a fresh ctime, a different anchor.
    for (name, new_id) in [("renamed", true), ("pulled", false)] {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init(name, &elsewhere);
        settle();
        env.rebuild();
        env.rewrite_header(name, |h| {
            if new_id {
                h["session_id"] = "replacement-identity".into();
            }
            h["execution_dir"] = dir_str(&instance);
        });
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{name}: {}", with_index.line());
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
        env.same_as_scan(&elsewhere);
    }
    // A write that appends to the log, same inode, moves ctime and size.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("ticking", &instance);
        settle();
        env.rebuild();
        env.finish("ticking", &instance);
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 0, "{}", with_index.line());
    }
}

/// A session the index can't vouch for is read, whatever its rows claim.
#[test]
fn a_fact_after_the_witness_a_changed_witness_and_a_missing_row_are_read() {
    let build = || {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init("liar", &instance);
        env.init("honest", &elsewhere);
        settle();
        env.rebuild();
        (env, instance)
    };
    let other = serde_json::Value::String("/nowhere/at/all".to_string());
    let claim_elsewhere = |rows: &mut Vec<serde_json::Value>| {
        for r in rows.iter_mut() {
            if r["t"] == "session" && r["name"] == "liar" {
                r["anchor"] = other.clone();
            }
        }
    };
    // With the lie and its witness, the index would answer not needed.
    {
        let (env, instance) = build();
        env.edit_index(|mut rows| {
            claim_elsewhere(&mut rows);
            rows
        });
        assert_eq!(env.needed(&instance).code, 0, "the lie vouched is believed");
    }
    // A fact row after the newest witness: read, not trusted.
    {
        let (env, instance) = build();
        env.edit_index(|mut rows| {
            claim_elsewhere(&mut rows);
            let extra = serde_json::json!({
                "v": 1, "t": "session", "name": "liar", "id": "x", "kind": "ordinary",
                "anchor": "/nowhere/at/all"
            });
            rows.push(extra);
            rows
        });
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
    }
    // No witness row at all.
    {
        let (env, instance) = build();
        env.edit_index(|mut rows| {
            claim_elsewhere(&mut rows);
            rows.retain(|r| !(r["t"] == "witness" && r["name"] == "liar"));
            rows
        });
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
    }
    // A witness that no longer matches the log.
    {
        let (env, instance) = build();
        env.edit_index(|mut rows| {
            claim_elsewhere(&mut rows);
            for r in rows.iter_mut() {
                if r["t"] == "witness" && r["name"] == "liar" {
                    r["size"] = (r["size"].as_u64().unwrap() + 1).into();
                }
            }
            rows
        });
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
    }
    // A session with no row of any kind.
    {
        let (env, instance) = build();
        env.edit_index(|rows| {
            rows.into_iter()
                .filter(|r| r["name"] != "liar" && r["holder"] != "liar" && r["copy"] != "liar")
                .collect()
        });
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
    }
}

/// Every damaged index falls back to the exact scan with one stderr notice
/// and the scan's answer, even where the index, believed, would say not
/// needed.
#[test]
fn a_damaged_or_unknown_index_falls_back_with_one_notice() {
    let damages: [(&str, fn(&Env)); 4] = [
        ("a line that doesn't parse", |env| {
            let text = std::fs::read_to_string(env.index()).unwrap();
            let (first, rest) = text.split_once('\n').unwrap();
            std::fs::write(env.index(), format!("{first}\nnot json at all\n{rest}")).unwrap();
        }),
        ("an unknown row type", |env| {
            let text = std::fs::read_to_string(env.index()).unwrap();
            std::fs::write(
                env.index(),
                format!("{text}{{\"v\":1,\"t\":\"mystery\"}}\n"),
            )
            .unwrap();
        }),
        ("an unknown version", |env| {
            env.edit_index(|mut rows| {
                rows[0]["v"] = 2.into();
                rows
            });
        }),
        ("a torn final line with its newline", |env| {
            let text = std::fs::read_to_string(env.index()).unwrap();
            std::fs::write(env.index(), format!("{text}{{\"v\":1,\"t\":\"sess\n")).unwrap();
        }),
    ];
    for (what, damage) in damages {
        let env = Env::new();
        let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
        env.init("liar", &instance);
        env.init("honest", &elsewhere);
        settle();
        env.rebuild();
        // The index, believed, would say the instance isn't needed.
        env.edit_index(|mut rows| {
            for r in rows.iter_mut() {
                if r["t"] == "session" && r["name"] == "liar" {
                    r["anchor"] = "/nowhere/at/all".into();
                }
            }
            rows
        });
        damage(&env);
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{what}: {}", with_index.line());
        assert_eq!(
            with_index.notices().len(),
            1,
            "{what}: {:?}",
            with_index.stderr
        );
        assert!(
            with_index.notices()[0].contains("path-index rebuild"),
            "{what}"
        );
    }
}

/// A last line cut by a crashed append has no newline: it is skipped, as the
/// terminal index skips one, and the answer is still the scan's.
#[test]
fn a_torn_final_line_from_a_crashed_append_is_skipped() {
    let env = Env::new();
    let (instance, elsewhere) = (env.dir("ws/instance"), env.dir("ws/other"));
    env.init("liar", &instance);
    env.init("honest", &elsewhere);
    settle();
    env.rebuild();
    // The cut takes the last witness row's tail, so its session is unvouched.
    let text = std::fs::read(env.index()).unwrap();
    let cut = text.len() - 30;
    assert!(!text[cut..].contains(&b'\n') || text[cut..text.len() - 1].iter().all(|b| *b != b'\n'));
    std::fs::write(env.index(), &text[..cut]).unwrap();
    for path in [&instance, &elsewhere, &env.root] {
        let (with_index, _) = env.same_as_scan(path);
        assert!(with_index.notices().is_empty(), "{:?}", with_index.stderr);
    }
    assert_eq!(env.needed(&instance).code, 1);
}

#[test]
fn an_unlisted_filesystem_type_falls_back() {
    let env = Env::new();
    let (instance, _) = three_sessions(&env);
    settle();
    env.rebuild();
    let trusted = env.needed(&instance);
    assert!(trusted.notices().is_empty());
    for fstype in ["tmpfs", "nfs", "zfs", "overlay"] {
        let run = env.needed_with(&instance, &[("KOTO_TEST_PATH_INDEX_FSTYPE", fstype)]);
        assert_eq!(run.code, trusted.code, "{fstype}");
        assert_eq!(run.line(), trusted.line(), "{fstype}");
        assert_eq!(run.notices().len(), 1, "{fstype}: {:?}", run.stderr);
        assert!(
            run.notices()[0].contains("filesystem"),
            "{:?}",
            run.notices()
        );
    }
}

/// A header that can't be read keeps the path needed (or undecided) exactly
/// as the scan says, with and without the index.
#[test]
fn an_unreadable_header_and_an_unfinished_session_keep_the_path_with_equal_lines() {
    // An unfinished session beside an unreadable header: needed.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("running", &instance);
        env.init("broken", &instance);
        std::fs::write(env.log("broken"), "garbage\n").unwrap();
        settle();
        env.rebuild();
        let (with_index, without) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1, "{}", with_index.line());
        assert_eq!(without.code, 1);
    }
    // An unreadable header alone: undecided.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("broken", &instance);
        std::fs::write(env.log("broken"), "garbage\n").unwrap();
        settle();
        env.rebuild();
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 2, "{}", with_index.line());
    }
    // A header broken after the rebuild.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("late", &instance);
        settle();
        env.rebuild();
        std::fs::write(env.log("late"), "garbage\n").unwrap();
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 2, "{}", with_index.line());
    }
    // An unfinished session whose template can't be read is still needed.
    {
        let env = Env::new();
        let instance = env.dir("ws/instance");
        env.init("running", &instance);
        settle();
        env.rebuild();
        let (with_index, _) = env.same_as_scan(&instance);
        assert_eq!(with_index.code, 1);
        assert!(with_index.line().contains("unfinished run"));
    }
}
