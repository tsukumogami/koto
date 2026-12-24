//! `koto session needed` over the path index, for the directory of a session
//! an open question is addressed to (issue 1213). A rebuild works out who
//! each question waits on from the raiser's own records, so the index answers
//! as the full scan does whether it was built before or after the question
//! was raised, and an index that can't have those rows is never the reason
//! for "not needed".
//!
//! Every test builds its sessions in its own temporary directory under a
//! scratch `HOME` and `KOTO_HOME`. The filesystem type is faked as a trusted
//! one (a debug-build switch), so the tests don't depend on what the
//! temporary directory sits on.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const TEMPLATE: &str = r#"---
name: needed-questions-test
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

/// The two ways an index gets rebuilt.
#[derive(Debug, Clone, Copy)]
enum By {
    /// `koto session path-index rebuild`.
    Verb,
    /// The housekeeping of `koto next`.
    Next,
}

struct Env {
    _tmp: TempDir,
    root: PathBuf,
}

/// One answer of the verb: its exit code and answer line, and whether the
/// call said it fell back to the full scan.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answer {
    code: i32,
    line: String,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["home", "koto-home", "cache"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("work.md"), TEMPLATE).unwrap();
        let env = Env { _tmp: tmp, root };
        let resolved = env.ok("home", &["session", "dir"]);
        assert_eq!(
            Path::new(resolved.trim()),
            env.root.join("koto-home"),
            "koto must resolve its root to the scratch KOTO_HOME"
        );
        env
    }

    fn cmd(&self, dir: &str) -> Command {
        let mut cmd = koto_command::koto();
        cmd.current_dir(self.dir(dir))
            .env("HOME", self.root.join("home"))
            .env("KOTO_HOME", self.root.join("koto-home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("KOTO_TEST_PATH_INDEX_FSTYPE", "ext4");
        for name in [
            "XDG_CONFIG_HOME",
            "KOTO_SESSIONS_BASE",
            "KOTO_WORKFLOWS_DIR",
            "KOTO_ANCHOR",
            "KOTO_AUTHORITY",
            "KOTO_DISPATCHER_ANCHOR",
            "KOTO_RUN_MODE",
            "CLAUDE_CODE_SESSION_ID",
        ] {
            cmd.env_remove(name);
        }
        cmd
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        let out = self.cmd(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "koto {args:?} failed ({:?}): {}\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let d = self.root.join(rel);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("koto-home/sessions")
    }

    fn index(&self) -> PathBuf {
        self.sessions().join(".path-index.jsonl")
    }

    fn lock(&self) -> PathBuf {
        self.sessions().join(".path-index.lock")
    }

    /// A session anchored in a directory of its own name.
    fn init(&self, name: &str, extra: &[&str]) {
        let template = self.root.join("work.md");
        let mut args = vec!["init", name, "--template", template.to_str().unwrap()];
        args.extend_from_slice(extra);
        self.ok(name, &args);
    }

    fn finish(&self, name: &str) {
        self.ok(
            name,
            &[
                "next",
                name,
                "--with-data",
                r#"{"go": "yes"}"#,
                "--no-cleanup",
            ],
        );
    }

    /// `director`, `manager` it dispatched, and `worker`, which nobody did: a
    /// dispatched raiser's questions are copied into its dispatcher's own
    /// store, which keeps the dispatcher's directory without the index.
    fn three_sessions(&self) {
        for name in ["director", "manager", "worker"] {
            self.init(name, &[]);
        }
        self.ok(
            "manager",
            &["session", "link", "manager", "--dispatched-by", "director"],
        );
    }

    /// Raise a question in `worker` to `recipient`; its decision id.
    fn raise(&self, recipient: &str) -> String {
        self.raise_with(recipient, false)
    }

    /// [`Env::raise`]; `unrecorded` leaves its row out of the index, as a
    /// lock timeout or a failed append does.
    fn raise_with(&self, recipient: &str, unrecorded: bool) -> String {
        let to = format!("recipient={recipient}");
        let mut cmd = self.cmd("worker");
        if unrecorded {
            cmd.env("KOTO_TEST_PATH_INDEX_SKIP_WAITS_ROW", "1");
        }
        let out = cmd
            .args([
                "decisions",
                "record",
                "worker",
                "--kind",
                "escalate",
                "--outcome",
                "escalated",
                "--subject",
                "question=q1",
                "--subject",
                "text=which one?",
                "--subject",
                &to,
                "--by",
                "session",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let written: Value = serde_json::from_slice(&out.stdout).unwrap();
        written["id"].as_str().unwrap().to_string()
    }

    /// Remove the index and its lock file, as if neither had ever been
    /// there.
    fn drop_index(&self) {
        for path in [self.index(), self.lock()] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => panic!("{}: {e}", path.display()),
            }
        }
    }

    /// Let every state log grow old enough to be witnessed, then build the
    /// index, which must not be there.
    fn build(&self, by: By) {
        std::thread::sleep(Duration::from_millis(2300));
        assert!(!self.index().exists(), "the index must be missing");
        match by {
            By::Verb => {
                self.ok("home", &["session", "path-index", "rebuild"]);
            }
            By::Next => self.tick(),
        }
        assert!(self.index().exists(), "{by:?} built no index");
    }

    /// The index vouches for each of the three sessions, so an answer that
    /// finds the question found it through the index's rows.
    fn assert_vouched(&self) {
        for name in ["director", "manager", "worker"] {
            assert_eq!(self.rows_named("witness", name), 1, "{name}");
        }
    }

    /// Move the ctime of `name`'s state log, changing nothing else.
    fn touch_log(&self, name: &str) {
        let log = self
            .sessions()
            .join(name)
            .join(format!("koto-{name}.state.jsonl"));
        std::fs::OpenOptions::new()
            .write(true)
            .open(&log)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
    }

    /// One housekeeping pass of `koto next`, by a session of its own.
    fn tick(&self) {
        if !self.sessions().join("ticker").exists() {
            self.init("ticker", &[]);
        }
        self.expire_clock();
        self.ok("ticker", &["next", "ticker", "--no-cleanup"]);
    }

    /// Set the refresh clock past its interval, when there is one.
    fn expire_clock(&self) {
        if let Ok(lock) = std::fs::OpenOptions::new().write(true).open(self.lock()) {
            lock.set_modified(SystemTime::now() - Duration::from_secs(3600))
                .unwrap();
        }
    }

    fn rows(&self) -> Vec<Value> {
        std::fs::read_to_string(self.index())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn rows_named(&self, t: &str, name: &str) -> usize {
        self.rows()
            .iter()
            .filter(|r| r["t"] == t && r["name"] == name)
            .count()
    }

    /// `koto session needed <dir>`, and whether it fell back to the scan.
    fn needed(&self, dir: &str, flags: &[&str]) -> (Answer, bool) {
        let path = self.dir(dir);
        let mut args = vec!["session", "needed", path.to_str().unwrap()];
        args.extend_from_slice(flags);
        let out = self.cmd("home").args(&args).output().unwrap();
        let code = out.status.code().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        let text = if code == 2 { &stderr } else { &stdout };
        let line = text.lines().last().unwrap_or("").to_string();
        let scanned = stderr.contains("the path index can't be used");
        (Answer { code, line }, scanned)
    }

    /// The full scan's answer: the index is set aside for the call.
    fn scan(&self, dir: &str, flags: &[&str]) -> Answer {
        let aside = self.root.join("index.aside");
        std::fs::rename(self.index(), &aside).unwrap();
        let (answer, scanned) = self.needed(dir, flags);
        std::fs::rename(&aside, self.index()).unwrap();
        assert!(scanned, "with no index the call scans");
        answer
    }

    /// Both routes give one answer for `dir`, which is returned.
    fn same_as_scan(&self, dir: &str) -> Answer {
        let scan = self.scan(dir, &[]);
        assert_eq!(self.indexed(dir, &[]), scan, "{dir}: index, then scan");
        scan
    }

    /// The index's answer, which the call gave without scanning.
    fn indexed(&self, dir: &str, flags: &[&str]) -> Answer {
        let (answer, scanned) = self.needed(dir, flags);
        assert!(!scanned, "{dir}: the call must answer from the index");
        answer
    }
}

/// A question raised before any index existed: the index built afterwards
/// keeps the addressee's directory as the scan does, with the addressee
/// finished and still running, and with `--owner-ended`.
fn built_after_the_question(by: By) {
    for finished in [true, false] {
        let env = Env::new();
        env.three_sessions();
        let id = env.raise("session:manager");
        env.finish("worker");
        if finished {
            env.finish("manager");
        }
        env.drop_index();
        env.build(by);
        env.assert_vouched();
        for flags in [&[][..], &["--owner-ended"][..]] {
            let scan = env.scan("manager", flags);
            assert_eq!(scan.code, 1, "{by:?} {finished} {flags:?}: {scan:?}");
            assert!(scan.line.contains(&id), "{scan:?}");
            assert_eq!(
                env.indexed("manager", flags),
                scan,
                "{by:?} {finished} {flags:?}: index, then scan"
            );
        }
    }
}

#[test]
fn an_index_the_verb_builds_after_a_question_keeps_the_addressees_directory() {
    built_after_the_question(By::Verb);
}

#[test]
fn an_index_a_tick_builds_after_a_question_keeps_the_addressees_directory() {
    built_after_the_question(By::Next);
}

/// An index that held the question's row, was deleted and is rebuilt
/// answers as the scan does.
fn deleted_and_rebuilt(by: By) {
    let env = Env::new();
    env.three_sessions();
    env.ok("home", &["session", "path-index", "rebuild"]);
    let id = env.raise("session:manager");
    env.finish("worker");
    env.finish("manager");
    assert_eq!(env.indexed("manager", &[]).code, 1);
    std::fs::remove_file(env.index()).unwrap();
    env.build(by);
    env.assert_vouched();
    let answer = env.same_as_scan("manager");
    assert_eq!(answer.code, 1, "{by:?}: {answer:?}");
    assert!(answer.line.contains(&id), "{answer:?}");
}

#[test]
fn a_deleted_index_the_verb_rebuilds_keeps_the_addressees_directory() {
    deleted_and_rebuilt(By::Verb);
}

#[test]
fn a_deleted_index_a_tick_rebuilds_keeps_the_addressees_directory() {
    deleted_and_rebuilt(By::Next);
}

/// A raiser whose records can't be read when the index is built is read
/// again on every call, so the answer is the scan's own while they can't be
/// read and once they can, with no rebuild in between.
#[test]
fn a_raiser_whose_records_could_not_be_read_is_read_on_every_call() {
    // The whole area, then the one record in it.
    for whole in [true, false] {
        let env = Env::new();
        env.three_sessions();
        let id = env.raise("session:manager");
        env.finish("worker");
        env.finish("manager");
        let area = env.sessions().join("worker/ctx/koto/decisions");
        let spoiled = if whole { area.clone() } else { area.join(&id) };
        let aside = env.root.join("records.aside");
        std::fs::rename(&spoiled, &aside).unwrap();
        std::fs::write(&spoiled, "not a record").unwrap();

        env.drop_index();
        env.build(By::Verb);
        assert_eq!(env.rows_named("witness", "worker"), 0, "whole: {whole}");
        assert_eq!(env.rows_named("witness", "manager"), 1, "whole: {whole}");
        env.same_as_scan("manager");

        std::fs::remove_file(&spoiled).unwrap();
        std::fs::rename(&aside, &spoiled).unwrap();
        let answer = env.same_as_scan("manager");
        assert_eq!(answer.code, 1, "whole: {whole}: {answer:?}");
    }
}

/// An index written by a koto that couldn't restore the rows doesn't say it
/// did, so it is never trusted: the call scans, `status` says why, and the
/// next refresh rebuilds it.
#[test]
fn an_index_an_older_koto_built_is_not_trusted() {
    let env = Env::new();
    env.three_sessions();
    let id = env.raise("session:manager");
    env.finish("worker");
    env.finish("manager");
    env.drop_index();
    env.build(By::Verb);
    // What the older rebuild left: no row of the question, and nothing that
    // says the questions were read.
    let older: String = env
        .rows()
        .iter()
        .filter(|r| r["t"] != "waits" && r["t"] != "waits-read")
        .map(|r| format!("{r}\n"))
        .collect();
    std::fs::write(env.index(), older).unwrap();

    let (answer, scanned) = env.needed("manager", &[]);
    assert!(scanned, "an older index must not answer");
    assert_eq!(answer.code, 1, "{answer:?}");
    assert!(answer.line.contains(&id), "{answer:?}");
    let status = env.ok("home", &["session", "path-index", "status", "--json"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["verdict"], "untrusted", "{status}");
    assert!(
        status["cause"].as_str().unwrap().contains("older koto"),
        "{status}"
    );

    env.tick();
    env.assert_vouched();
    assert_eq!(env.same_as_scan("manager"), answer);
}

/// A raise whose row didn't land leaves the raiser unvouched. The refresh
/// that vouches for it again writes the row first, and writes it once.
#[test]
fn a_refresh_restores_a_question_whose_row_was_not_written() {
    let env = Env::new();
    env.three_sessions();
    env.finish("manager");
    env.ok("home", &["session", "path-index", "rebuild"]);
    env.raise_with("session:manager", true);
    env.finish("worker");
    let raised = |env: &Env| {
        env.rows()
            .iter()
            .filter(|r| r["t"] == "waits" && r["raiser"] == "worker")
            .count()
    };
    assert_eq!(raised(&env), 0);
    assert_eq!(env.same_as_scan("manager").code, 1);
    for _ in 0..2 {
        // Moves the raiser's log, so the refresh vouches for it again.
        env.touch_log("worker");
        std::thread::sleep(Duration::from_millis(2300));
        env.tick();
        assert_eq!(raised(&env), 1);
        assert_eq!(env.same_as_scan("manager").code, 1);
    }
}

/// A question raised while a rebuild runs, after the rebuild read its raiser,
/// isn't lost: the raise waits for the rebuild and appends its row to the new
/// index, or, when the rebuild takes longer than the raise waits, moves the
/// raiser's log so the new index doesn't vouch for it.
#[test]
fn a_question_raised_while_a_rebuild_runs_is_not_lost() {
    for (pause_ms, vouched) in [("1200", true), ("5000", false)] {
        let env = Env::new();
        env.three_sessions();
        for name in ["worker", "manager"] {
            env.finish(name);
        }
        env.drop_index();
        std::thread::sleep(Duration::from_millis(2300));
        let id = std::thread::scope(|s| {
            let rebuild = s.spawn(|| {
                let out = env
                    .cmd("home")
                    .env("KOTO_TEST_PATH_INDEX_REBUILD_PAUSE_MS", pause_ms)
                    .args(["session", "path-index", "rebuild"])
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{out:?}");
            });
            // The rebuild has its lock and has read every session once its
            // unfinished file is there.
            let started = SystemTime::now();
            while !std::fs::read_dir(env.sessions())
                .unwrap()
                .flatten()
                .any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.starts_with(".path-index.jsonl.tmp-")
                })
            {
                assert!(started.elapsed().unwrap() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!env.index().exists());
            let id = env.raise("session:manager");
            rebuild.join().unwrap();
            id
        });
        let rows = env
            .rows()
            .iter()
            .filter(|r| r["t"] == "waits" && r["raiser"] == "worker")
            .count();
        assert_eq!(rows, usize::from(vouched), "pause {pause_ms}");
        let answer = env.same_as_scan("manager");
        assert_eq!(answer.code, 1, "pause {pause_ms}: {answer:?}");
        assert!(answer.line.contains(&id), "{answer:?}");
    }
}

/// A question passed on, or carried up, after it was raised: a rebuilt index
/// keeps the directory of the session it was raised to and of the one it
/// waits on now, as the scan does.
#[test]
fn a_question_passed_on_keeps_the_directory_of_the_session_it_waits_on_now() {
    for verb in ["readdress", "carry"] {
        let env = Env::new();
        env.three_sessions();
        env.ok(
            "worker",
            &["session", "link", "worker", "--dispatched-by", "manager"],
        );
        let id = env.raise("session:manager");
        let mut args = vec!["decisions", verb];
        let rest = [
            "--in",
            "manager",
            "--to",
            "session:director",
            "--reason",
            "theirs to settle",
            "--by",
            "session",
        ];
        if verb == "readdress" {
            args.extend(["worker", &id]);
            args.extend(rest);
        } else {
            args.extend(rest);
            args.extend(["--", "worker", &id]);
        }
        env.ok("manager", &args);
        for name in ["worker", "manager", "director"] {
            env.finish(name);
        }
        for by in [By::Verb, By::Next] {
            env.drop_index();
            env.build(by);
            for dir in ["worker", "manager", "director"] {
                let answer = env.same_as_scan(dir);
                assert_eq!(answer.code, 1, "{verb} {by:?} {dir}: {answer:?}");
                assert!(answer.line.contains(&id), "{answer:?}");
            }
        }
    }
}

/// A question passed up twice and answered by the last session it reached:
/// neither the raiser nor the session first asked leads to the answer, and
/// the index still finds it.
#[test]
fn an_answer_kept_by_a_session_further_up_closes_the_question() {
    let env = Env::new();
    env.init("top", &[]);
    env.three_sessions();
    env.ok(
        "director",
        &["session", "link", "director", "--dispatched-by", "top"],
    );
    let id = env.raise("session:manager");
    for (from, to) in [("manager", "session:director"), ("director", "session:top")] {
        env.ok(
            from,
            &[
                "decisions",
                "readdress",
                "worker",
                &id,
                "--in",
                from,
                "--to",
                to,
                "--by",
                "session",
            ],
        );
    }
    for name in ["worker", "manager", "director"] {
        env.finish(name);
    }
    env.drop_index();
    env.build(By::Verb);
    assert_eq!(env.same_as_scan("manager").code, 1);
    env.ok(
        "top",
        &[
            "decisions",
            "answer",
            "worker",
            &id,
            "--in",
            "top",
            "--text",
            "that one",
            "--by",
            "session",
        ],
    );
    env.finish("top");
    env.drop_index();
    env.build(By::Verb);
    for dir in ["worker", "manager", "director", "top"] {
        assert_eq!(env.same_as_scan(dir).code, 0, "{dir}");
    }
}
