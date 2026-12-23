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
    // `koto next` builds the index; take it away again.
    std::fs::remove_file(env.index()).unwrap();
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
    env.init_with("v2", &elsewhere, &["--continues", "v1", "--supersede"]);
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
    // session update: the real verb moves a session under the path.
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
                "update",
                "mover",
                "--execution-dir",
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
    type Damage = fn(&Env);
    let damages: [(&str, Damage); 4] = [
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

/// A session whose directory or state file permissions hide after the index
/// was built, and one hidden when it was built, are undecided through the
/// index, not dropped from it.
#[test]
fn a_session_that_permissions_hide_leaves_the_answer_undecided_through_the_index() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid takes no arguments and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        // Root reads everything, so there is nothing to check.
        return;
    }
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let other = env.dir("ws/other");
    env.init("held", &instance);
    settle();
    env.rebuild();
    // The index answers for both paths while the session can be read.
    for (path, want) in [(&instance, 1), (&other, 0)] {
        let run = env.needed(path);
        assert_eq!(run.code, want, "{}", run.line());
        assert!(run.notices().is_empty(), "{:?}", run.notices());
    }

    let log = env.log("held");
    let dir = log.parent().unwrap().to_path_buf();
    for rebuild_while_hidden in [false, true] {
        for (hidden, unread) in [(&dir, "directory"), (&log, "header")] {
            let before = std::fs::metadata(hidden).unwrap().permissions();
            std::fs::set_permissions(hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
            if rebuild_while_hidden {
                env.rebuild();
            }
            let runs: Vec<(Run, Run)> = [&instance, &other]
                .into_iter()
                .map(|path| {
                    let (with_index, _) = env.same_as_scan(path);
                    let out = env
                        .cmd(&env.root)
                        .args(["session", "needed", "--owner-ended", path.to_str().unwrap()])
                        .output()
                        .unwrap();
                    let flagged = Run {
                        code: out.status.code().unwrap(),
                        stdout: String::from_utf8(out.stdout).unwrap(),
                        stderr: String::from_utf8(out.stderr).unwrap(),
                    };
                    (with_index, flagged)
                })
                .collect();
            std::fs::set_permissions(hidden, before).unwrap();
            for (run, flagged) in runs {
                assert_eq!(run.code, 2, "{}: {}", hidden.display(), run.line());
                let line = format!("can't decide: session held's {unread} can't be read");
                assert!(run.line().starts_with(&line), "{}", run.line());
                // The index was read and named the session it couldn't place.
                let cause = format!("the {unread} of session held can't be read");
                assert!(run.notices()[0].contains(&cause), "{:?}", run.notices());
                assert_eq!((flagged.code, flagged.line()), (run.code, run.line()));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Step 3: `koto next` keeps the index current, writers record lineage rows.
// ---------------------------------------------------------------------------

use std::time::{Duration, SystemTime};

impl Env {
    fn lock(&self) -> PathBuf {
        self.sessions().join(".path-index.lock")
    }

    /// The index's rows, parsed.
    fn rows(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.index())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn rows_of(&self, t: &str) -> Vec<serde_json::Value> {
        self.rows().into_iter().filter(|r| r["t"] == t).collect()
    }

    /// Set the refresh clock (the lock file's mtime) `ago` into the past, or
    /// into the future with `future`.
    fn set_clock(&self, ago: Duration, future: bool) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(self.lock())
            .unwrap();
        let when = if future {
            SystemTime::now() + ago
        } else {
            SystemTime::now() - ago
        };
        file.set_modified(when).unwrap();
    }

    fn clock(&self) -> SystemTime {
        std::fs::metadata(self.lock()).unwrap().modified().unwrap()
    }

    /// One `koto next` on the running session `name`: its answer, with the
    /// exit code and stderr.
    fn tick(&self, name: &str, at: &Path) -> Run {
        let out = self
            .cmd(at)
            .args(["next", name, "--no-cleanup"])
            .output()
            .unwrap();
        Run {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }
}

#[test]
fn a_first_next_builds_an_index_and_needed_then_prints_no_notice() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    env.init("running", &instance);
    assert!(!env.index().exists());
    let tick = env.tick("running", &instance);
    assert_eq!(tick.code, 0, "{}", tick.stderr);
    assert!(tick.stderr.is_empty(), "{:?}", tick.stderr);
    assert!(env.index().exists());
    assert_eq!(env.rows_of("built").len(), 1);
    assert_eq!(env.rows_of("session").len(), 1);
    let run = env.needed(&instance);
    assert_eq!(run.code, 1, "{}", run.line());
    assert!(run.notices().is_empty(), "{:?}", run.stderr);
}

#[test]
fn a_second_next_inside_ten_minutes_leaves_the_index_alone_and_an_expired_clock_refreshes() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    env.init("old", &instance);
    env.tick("old", &instance);
    let bytes = std::fs::read(env.index()).unwrap();
    let mtime = std::fs::metadata(env.index()).unwrap().modified().unwrap();
    let clock = env.clock();

    // A session created now, with the clock young: the index stays as it is.
    env.init("fresh", &instance);
    env.tick("old", &instance);
    assert_eq!(std::fs::read(env.index()).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(env.index()).unwrap().modified().unwrap(),
        mtime
    );
    assert_eq!(env.clock(), clock);

    // The clock expires and the session's log is old enough to vouch for.
    settle();
    env.set_clock(Duration::from_secs(660), false);
    env.tick("old", &instance);
    assert!(env.clock() > SystemTime::now() - Duration::from_secs(60));
    let facts: Vec<_> = env
        .rows_of("session")
        .into_iter()
        .filter(|r| r["name"] == "fresh")
        .collect();
    assert_eq!(facts.len(), 1, "{:?}", env.rows());
    let witnesses = env.rows_of("witness");
    assert!(
        witnesses.iter().any(|r| r["name"] == "fresh"),
        "{witnesses:?}"
    );
    // Facts come before the witness in the file.
    let names: Vec<(String, String)> = env
        .rows()
        .iter()
        .filter(|r| r["name"] == "fresh")
        .map(|r| (r["t"].as_str().unwrap().to_string(), String::new()))
        .collect();
    assert_eq!(names[0].0, "session");
    assert_eq!(names[1].0, "witness");
    // The session is no longer a candidate, so needed reads it from the index
    // and still answers as the scan does.
    let (run, _) = env.same_as_scan(&instance);
    assert!(run.notices().is_empty(), "{:?}", run.stderr);

    // A clock in the future counts as expired.
    std::fs::remove_file(env.index()).unwrap();
    env.tick("old", &instance);
    env.init("later", &instance);
    settle();
    env.set_clock(Duration::from_secs(3600), true);
    env.tick("old", &instance);
    assert!(env.rows_of("session").iter().any(|r| r["name"] == "later"));
}

#[test]
fn a_refresh_vouches_again_for_a_session_whose_facts_follow_its_witness() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    env.init("s", &instance);
    settle();
    // The first tick builds the index, with a witness for the old log.
    env.tick("s", &instance);
    assert!(env.rows_of("witness").iter().any(|r| r["name"] == "s"));
    // A session row lands after the witness: the session is unvouched.
    let mut text = std::fs::read_to_string(env.index()).unwrap();
    text.push_str(
        "{\"v\":1,\"t\":\"session\",\"name\":\"s\",\"id\":\"x\",\"kind\":\"ordinary\",\"anchor\":null}\n",
    );
    std::fs::write(env.index(), text).unwrap();
    let before = env.rows().len();
    // The tick above wrote the log; wait out the margin again.
    settle();
    env.set_clock(Duration::from_secs(660), false);
    env.tick("s", &instance);
    let rows = env.rows();
    assert_eq!(rows.len(), before + 2, "{rows:?}");
    assert_eq!(rows[before]["t"], "session");
    assert_eq!(rows[before + 1]["t"], "witness");
    assert_ne!(rows[before]["id"], "x");
}

#[test]
fn an_oversized_damaged_or_missing_index_is_rebuilt_by_next() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    env.init("s", &instance);
    env.tick("s", &instance);
    let rebuilt = |env: &Env| {
        let rows = env.rows();
        assert_eq!(rows[0]["t"], "built", "{rows:?}");
        assert_eq!(rows.iter().filter(|r| r["t"] == "built").count(), 1);
        assert_eq!(env.rows_of("session").len(), 1, "{rows:?}");
    };
    // More session rows than twice the sessions.
    let mut text = std::fs::read_to_string(env.index()).unwrap();
    for _ in 0..3 {
        text.push_str(
            "{\"v\":1,\"t\":\"session\",\"name\":\"s\",\"id\":\"x\",\"kind\":\"ordinary\",\"anchor\":null}\n",
        );
    }
    std::fs::write(env.index(), text).unwrap();
    env.set_clock(Duration::from_secs(660), false);
    env.tick("s", &instance);
    rebuilt(&env);
    // Damaged.
    std::fs::write(env.index(), "not json\n").unwrap();
    env.set_clock(Duration::from_secs(660), false);
    env.tick("s", &instance);
    rebuilt(&env);
    // Missing: a young clock holds the build back, as it does after a
    // failed one; once the clock is expired the build runs.
    std::fs::remove_file(env.index()).unwrap();
    env.tick("s", &instance);
    assert!(!env.index().exists());
    env.set_clock(Duration::from_secs(660), false);
    env.tick("s", &instance);
    rebuilt(&env);
}

#[test]
fn next_refreshes_the_store_under_sessions_base_not_the_koto_home() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let base = env.dir("elsewhere/sessions");
    let with_base = |cmd: &mut Command| {
        cmd.env("KOTO_SESSIONS_BASE", &base);
    };
    let mut init = env.cmd(&instance);
    with_base(&mut init);
    init.args([
        "init",
        "based",
        "--template",
        env.template.to_str().unwrap(),
    ])
    .assert()
    .success();
    let mut next = env.cmd(&instance);
    with_base(&mut next);
    next.args(["next", "based", "--no-cleanup"])
        .assert()
        .success();
    assert!(base.join(".path-index.jsonl").exists());
    assert!(!env.index().exists());
}

#[test]
fn a_failed_refresh_or_a_held_lock_leaves_the_tick_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    let env = Env::new();
    let instance = env.dir("ws/instance");
    env.init("s", &instance);
    let baseline = env.tick("s", &instance);
    assert_eq!(baseline.code, 0);
    env.init("other", &instance);

    // The index can't be appended to.
    settle();
    std::fs::set_permissions(env.index(), std::fs::Permissions::from_mode(0o444)).unwrap();
    env.set_clock(Duration::from_secs(660), false);
    let tick = env.tick("s", &instance);
    assert_eq!(tick.code, baseline.code);
    assert_eq!(tick.stdout, baseline.stdout);
    assert!(tick.stderr.is_empty(), "{:?}", tick.stderr);
    assert!(!env.rows_of("session").iter().any(|r| r["name"] == "other"));
    std::fs::set_permissions(env.index(), std::fs::Permissions::from_mode(0o644)).unwrap();

    // Another process holds the lock: the tick doesn't wait and doesn't refresh.
    let held = std::fs::OpenOptions::new()
        .write(true)
        .open(env.lock())
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let started = std::time::Instant::now();
    env.set_clock(Duration::from_secs(660), false);
    let tick = env.tick("s", &instance);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(tick.code, baseline.code);
    assert_eq!(tick.stdout, baseline.stdout);
    assert!(!env.rows_of("session").iter().any(|r| r["name"] == "other"));
    drop(held);
}

#[test]
fn a_continues_link_appends_its_row_and_releases_the_path_without_a_rebuild() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("pred", &instance);
    settle();
    env.rebuild();
    assert!(env.rows_of("continues").is_empty());
    let held = env.needed(&instance);
    assert_eq!(held.code, 1);

    env.init_with("succ", &elsewhere, &["--continues", "pred", "--supersede"]);
    let rows = env.rows_of("continues");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["holder"], "succ");
    assert_eq!(rows[0]["peer"], "pred");

    let run = env.needed(&instance);
    assert!(run.notices().is_empty(), "{:?}", run.stderr);
    assert_eq!(run.code, 0, "{}", run.line());
    std::fs::remove_file(env.index()).unwrap();
    assert_eq!(env.needed(&instance).code, 0);
}

#[test]
fn a_store_with_no_index_gets_none_from_a_writer() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("pred", &instance);
    env.init_with("succ", &elsewhere, &["--continues", "pred", "--supersede"]);
    assert!(!env.index().exists());
    assert!(!env.lock().exists());
}

// ---------------------------------------------------------------------------
// Step 4: `koto session path-index status` says whether the index is trusted.
// ---------------------------------------------------------------------------

impl Env {
    /// `koto session path-index status --json`, with extra environment.
    fn status_with(&self, env: &[(&str, &str)]) -> (Run, serde_json::Value) {
        let mut cmd = self.cmd(&self.root);
        cmd.args(["session", "path-index", "status", "--json"]);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        let run = Run {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        };
        let json = serde_json::from_str(&run.stdout).unwrap_or(serde_json::Value::Null);
        (run, json)
    }

    fn status(&self) -> serde_json::Value {
        let (run, json) = self.status_with(&[]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        json
    }

    /// Bytes and mtime of the index and the lock file, `None` when absent.
    fn index_state(&self) -> Vec<Option<(Vec<u8>, SystemTime)>> {
        [self.index(), self.lock()]
            .iter()
            .map(|p| {
                std::fs::read(p)
                    .ok()
                    .map(|b| (b, std::fs::metadata(p).unwrap().modified().unwrap()))
            })
            .collect()
    }
}

/// One session under the instance and one elsewhere, built and settled.
fn trusted_store(env: &Env) -> PathBuf {
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("under", &instance);
    env.init("away", &elsewhere);
    settle();
    env.rebuild();
    instance
}

#[test]
fn status_is_trusted_exactly_when_needed_takes_the_index_route() {
    let env = Env::new();
    let instance = trusted_store(&env);
    let status = env.status();
    assert_eq!(status["verdict"], "trusted", "{status}");
    assert!(status["cause"].is_null());
    assert!(env.needed(&instance).notices().is_empty());
}

/// A regular file in the sessions directory is no session, to the exact
/// scan as to the index, so it doesn't cost the index: a host with a stray
/// `cloud-check.json` there has its index back with the file still in place
/// (koto#1092). A symlinked session directory beside it still sends the
/// call to the exact scan.
#[test]
fn a_regular_file_in_the_sessions_directory_leaves_the_index_in_use() {
    let env = Env::new();
    let instance = trusted_store(&env);
    let answer = env.needed(&instance);
    assert!(answer.notices().is_empty(), "{:?}", answer.stderr);
    let stray = env.sessions().join("cloud-check.json");
    std::fs::write(&stray, r#"{"v":1}"#).unwrap();

    let status = env.status();
    assert_eq!(
        status["verdict"], "trusted",
        "cloud-check.json in the sessions directory: {status}"
    );
    let with_file = env.needed(&instance);
    assert!(with_file.notices().is_empty(), "{:?}", with_file.stderr);
    assert_eq!(
        (with_file.code, &with_file.stdout),
        (answer.code, &answer.stdout)
    );
    assert_eq!(std::fs::read(&stray).unwrap(), br#"{"v":1}"#);

    let real = env.dir("elsewhere/real-dir");
    std::os::unix::fs::symlink(&real, env.sessions().join("linked")).unwrap();
    assert_eq!(env.status()["verdict"], "untrusted");
    assert_eq!(env.needed(&instance).notices().len(), 1);
}

#[test]
fn status_names_the_cause_needed_names_for_each_way_the_index_is_untrusted() {
    type Damage = fn(&Env) -> Vec<(&'static str, &'static str)>;
    let cases: [(&str, &str, Damage); 7] = [
        ("a missing index", "no path index", |env| {
            std::fs::remove_file(env.index()).unwrap();
            vec![]
        }),
        ("an unknown version", "format version", |env| {
            env.edit_index(|mut rows| {
                rows[0]["v"] = 2.into();
                rows
            });
            vec![]
        }),
        ("an unknown row type", "row type", |env| {
            let text = std::fs::read_to_string(env.index()).unwrap();
            std::fs::write(
                env.index(),
                format!("{text}{{\"v\":1,\"t\":\"mystery\"}}\n"),
            )
            .unwrap();
            vec![]
        }),
        ("a line that doesn't parse", "doesn't parse", |env| {
            let text = std::fs::read_to_string(env.index()).unwrap();
            let (first, rest) = text.split_once('\n').unwrap();
            std::fs::write(env.index(), format!("{first}\nnot json at all\n{rest}")).unwrap();
            vec![]
        }),
        ("an untrusted filesystem", "filesystem", |_| {
            vec![("KOTO_TEST_PATH_INDEX_FSTYPE", "tmpfs")]
        }),
        (
            "a symlinked session entry",
            "neither a directory nor a regular file",
            |env| {
                let real = env.dir("elsewhere/real-dir");
                std::os::unix::fs::symlink(&real, env.sessions().join("linked")).unwrap();
                vec![]
            },
        ),
        (
            "a candidate whose header can't be read",
            "header of session",
            |env| {
                std::fs::write(env.log("under"), "garbage\n").unwrap();
                vec![]
            },
        ),
    ];
    for (what, cause, damage) in cases {
        let env = Env::new();
        let instance = trusted_store(&env);
        let extra = damage(&env);
        let (run, status) = env.status_with(&extra);
        assert_eq!(run.code, 0, "{what}: {}", run.stderr);
        assert_eq!(status["verdict"], "untrusted", "{what}: {status}");
        let named = status["cause"].as_str().unwrap();
        assert!(named.contains(cause), "{what}: {named}");
        // `needed` falls back with a notice that carries the same cause.
        let needed = env.needed_with(&instance, &extra);
        assert_eq!(needed.notices().len(), 1, "{what}: {:?}", needed.stderr);
        assert!(
            needed.notices()[0].contains(named),
            "{what}: status says {named:?}, needed says {:?}",
            needed.notices()
        );
    }
}

#[test]
fn status_counts_rows_sessions_and_why_the_index_can_not_vouch_for_some() {
    let env = Env::new();
    let instance = trusted_store(&env);
    let status = env.status();
    let rows = env.rows();
    for t in [
        "built",
        "session",
        "witness",
        "unreadable",
        "long",
        "continues",
        "import",
    ] {
        assert_eq!(
            status["rows"][t].as_u64().unwrap() as usize,
            rows.iter().filter(|r| r["t"] == t).count(),
            "{t}: {status}"
        );
    }
    assert_eq!(status["sessions"]["listed"], 2);
    assert_eq!(status["sessions"]["no_witness"], 0);
    assert_eq!(status["sessions"]["witness_differs"], 0);
    assert_eq!(status["sessions"]["fact_after_witness"], 0);
    assert!(status["built"]["koto"].is_string(), "{status}");
    assert!(status["built"]["at"].is_string(), "{status}");

    // A session made after the rebuild has no witness.
    env.init("fresh", &instance);
    // A log that changed after its witness differs from it.
    env.finish("away", &env.dir("ws/other"));
    // A fact row after the newest witness.
    let mut text = std::fs::read_to_string(env.index()).unwrap();
    text.push_str("{\"v\":1,\"t\":\"session\",\"name\":\"under\",\"id\":\"x\",\"kind\":\"ordinary\",\"anchor\":null}\n");
    std::fs::write(env.index(), text).unwrap();
    let status = env.status();
    assert_eq!(status["verdict"], "trusted", "{status}");
    assert_eq!(status["sessions"]["listed"], 3, "{status}");
    assert_eq!(status["sessions"]["no_witness"], 1, "{status}");
    assert_eq!(status["sessions"]["witness_differs"], 1, "{status}");
    assert_eq!(status["sessions"]["fact_after_witness"], 1, "{status}");
    assert_eq!(status["rows"]["session"], 3, "{status}");
}

#[test]
fn an_oversized_index_and_an_expired_clock_are_facts_not_causes() {
    let env = Env::new();
    trusted_store(&env);
    let status = env.status();
    assert_eq!(status["oversized"], false, "{status}");
    assert_eq!(status["clock"]["expired"], false, "{status}");
    assert!(status["clock"]["age_seconds"].as_u64().unwrap() < 60);

    let mut text = std::fs::read_to_string(env.index()).unwrap();
    for _ in 0..5 {
        text.push_str("{\"v\":1,\"t\":\"session\",\"name\":\"under\",\"id\":\"x\",\"kind\":\"ordinary\",\"anchor\":null}\n");
    }
    std::fs::write(env.index(), text).unwrap();
    env.set_clock(Duration::from_secs(660), false);
    let status = env.status();
    assert_eq!(status["oversized"], true, "{status}");
    assert_eq!(status["clock"]["expired"], true, "{status}");
    assert!(status["clock"]["age_seconds"].as_u64().unwrap() >= 660);
    assert_eq!(status["verdict"], "trusted", "{status}");

    // A clock in the future counts as expired, with no age to report.
    env.set_clock(Duration::from_secs(3600), true);
    let status = env.status();
    assert_eq!(status["clock"]["expired"], true, "{status}");
    assert!(status["clock"]["age_seconds"].is_null(), "{status}");
    assert_eq!(status["verdict"], "trusted", "{status}");
}

#[test]
fn status_leaves_the_index_and_the_lock_file_byte_identical_with_the_same_mtimes() {
    // A trusted index, then an untrusted one, then none at all.
    let env = Env::new();
    trusted_store(&env);
    env.set_clock(Duration::from_secs(660), false);
    let before = env.index_state();
    assert!(before[0].is_some() && before[1].is_some());
    for (extra, text) in [
        (&[][..], false),
        (&[("KOTO_TEST_PATH_INDEX_FSTYPE", "tmpfs")][..], true),
    ] {
        let (run, status) = env.status_with(extra);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert_eq!(status["verdict"] == "untrusted", text);
        assert_eq!(env.index_state(), before);
    }
    std::fs::write(env.index(), "not json\n").unwrap();
    let damaged = env.index_state();
    assert_eq!(env.status()["verdict"], "untrusted");
    assert_eq!(env.index_state(), damaged);

    let bare = Env::new();
    bare.init("only", &bare.dir("ws/instance"));
    let snapshot = bare.snapshot();
    assert_eq!(bare.status()["verdict"], "untrusted");
    assert_eq!(bare.snapshot(), snapshot);
    assert!(!bare.index().exists() && !bare.lock().exists());
}

#[test]
fn status_exits_2_when_the_sessions_directory_can_not_be_found() {
    let env = Env::new();
    let missing = env.root.join("no/such/sessions");
    let (run, _) = env.status_with(&[("KOTO_SESSIONS_BASE", missing.to_str().unwrap())]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("sessions directory"),
        "{:?}",
        run.stderr
    );
    assert!(!missing.exists());
}

#[test]
fn status_text_leads_with_the_verdict_and_names_the_numbers() {
    let env = Env::new();
    trusted_store(&env);
    let text = env.ok(&env.root, &["session", "path-index", "status"]);
    assert!(text.starts_with("verdict: trusted\n"), "{text}");
    for needle in [
        "rows:",
        "sessions: 2 listed",
        "last rebuild:",
        "refresh clock:",
        "oversized: no",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    std::fs::remove_file(env.index()).unwrap();
    let text = env.ok(&env.root, &["session", "path-index", "status"]);
    assert!(text.starts_with("verdict: untrusted ("), "{text}");
    assert!(text.contains("2 with no witness"), "{text}");
}

#[test]
fn a_link_whose_row_was_not_written_leaves_the_holder_read_not_vouched() {
    let env = Env::new();
    let instance = env.dir("ws/instance");
    let elsewhere = env.dir("ws/other");
    env.init("pred", &instance);
    env.init("bystander", &env.dir("ws/third"));
    settle();
    env.rebuild();
    let status = env.status();
    assert_eq!(status["sessions"]["witness_differs"], 0, "{status}");
    assert_eq!(env.needed(&instance).code, 1);

    // The writer can't record its row (a lock timeout or a failed append).
    let out = env
        .cmd(&elsewhere)
        .env("KOTO_TEST_PATH_INDEX_SKIP_LINEAGE_ROWS", "1")
        .args([
            "init",
            "succ",
            "--template",
            env.template.to_str().unwrap(),
            "--continues",
            "pred",
            "--supersede",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    assert!(env.rows_of("continues").is_empty());

    // The holder is no longer vouched for, so `needed` reads it and finds
    // the relation, as the exact scan does.
    // The holder was created after the rebuild, so it has no witness.
    let status = env.status();
    assert_eq!(status["sessions"]["no_witness"], 1, "{status}");
    let (with_index, _) = env.same_as_scan(&instance);
    assert_eq!(with_index.code, 0, "{}", with_index.line());

    // A refresh that witnesses the holder again writes its row from the
    // holder's own files first, so trusting it again loses nothing.
    settle();
    env.set_clock(Duration::from_secs(660), false);
    env.tick("bystander", &env.dir("ws/third"));
    // The holder is witnessed now (the tick moved only the bystander).
    let witnesses = env.rows_of("witness");
    assert_eq!(
        witnesses.iter().filter(|r| r["name"] == "succ").count(),
        1,
        "{witnesses:?}"
    );
    let rows = env.rows_of("continues");
    assert!(
        rows.iter()
            .any(|r| r["holder"] == "succ" && r["peer"] == "pred"),
        "{rows:?}"
    );
    let (with_index, _) = env.same_as_scan(&instance);
    assert_eq!(with_index.code, 0, "{}", with_index.line());
}
