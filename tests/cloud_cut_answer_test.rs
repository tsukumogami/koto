//! An answer from the bucket that breaks off before its announced end is a
//! failed read (koto#1246).
//!
//! Every test drives the koto binary against the in-process endpoint in
//! `tests/support/fake_s3.rs`. Two machines, each with a koto home of its
//! own, share the bucket and the workspace directory.
#![cfg(unix)]

#[path = "support/declaration.rs"]
mod declaration;
#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use fake_s3::FakeS3;
use tempfile::TempDir;

const BUCKET: &str = "koto-cut-answer";
const WF: &str = "flow";

/// One state that loops on evidence, so a log can grow.
const TEMPLATE: &str = r#"---
name: cut-answer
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

const NEXT: &[&str] = &[
    "next",
    WF,
    "--no-cleanup",
    "--with-data",
    r#"{"again":"yes"}"#,
];

/// Two machines, `a` and `b`, with a koto home each and one bucket.
struct Machines {
    _tmp: TempDir,
    s3: FakeS3,
    root: PathBuf,
    ws: PathBuf,
}

impl Machines {
    /// Session [`WF`], created and ticked on machine a.
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("flow.md"), TEMPLATE).unwrap();
        for m in ["a", "b"] {
            for d in ["home", "koto-home", "cache", "workflows"] {
                std::fs::create_dir_all(root.join(m).join(d)).unwrap();
            }
            std::fs::write(
                root.join(m).join("koto-home/config.toml"),
                format!("[session]\nbackend = \"cloud\"\n\n[machine]\nid = \"machine-{m}\"\n"),
            )
            .unwrap();
        }
        let m = Machines {
            _tmp: tmp,
            s3: FakeS3::start(BUCKET),
            root,
            ws,
        };
        // Machine b runs the template too, so it has it in its cache.
        m.ok("b", &["template", "compile", "flow.md"]);
        m.ok("a", &["init", WF, "--template", "flow.md"]);
        m.ok("a", NEXT);
        m
    }

    /// Run koto on machine `m`. Its files stand at one path while it runs,
    /// the same for both machines, since a log names its template by path.
    fn run(&self, m: &str, args: &[&str]) -> Output {
        let own = self.root.join("machine");
        std::fs::rename(self.root.join(m), &own).unwrap();
        let out = self.run_in(&own, args);
        std::fs::rename(&own, self.root.join(m)).unwrap();
        out
    }

    fn run_in(&self, own: &Path, args: &[&str]) -> Output {
        let mut cmd = koto_command::koto();
        for (name, _) in std::env::vars_os() {
            let n = name.to_string_lossy();
            if n.starts_with("KOTO_") || n.starts_with("AWS_") {
                cmd.env_remove(&name);
            }
        }
        cmd.current_dir(&self.ws)
            .env("HOME", own.join("home"))
            .env("KOTO_HOME", own.join("koto-home"))
            .env("KOTO_WORKFLOWS_DIR", own.join("workflows"))
            .env("XDG_CACHE_HOME", own.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env("KOTO_SESSION_BACKEND", "cloud")
            .env("KOTO_SESSION_CLOUD_ENDPOINT", self.s3.endpoint())
            .env("KOTO_SESSION_CLOUD_BUCKET", BUCKET)
            .env("KOTO_SESSION_CLOUD_REGION", "us-east-1")
            .env("KOTO_SESSION_CLOUD_PATH_STYLE", "true")
            .env("KOTO_SESSION_CLOUD_ACCESS_KEY", "test-access-key")
            .env("KOTO_SESSION_CLOUD_SECRET_KEY", "test-secret-key")
            .timeout(Duration::from_secs(60))
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, m: &str, args: &[&str]) -> Output {
        let out = self.run(m, args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        out
    }

    /// The bucket key of the session's log.
    fn log_key(&self) -> String {
        let suffix = format!("/{WF}/koto-{WF}.state.jsonl");
        let keys = self.s3.keys();
        keys.iter()
            .find(|k| k.ends_with(&suffix))
            .unwrap_or_else(|| panic!("no log in {keys:?}"))
            .clone()
    }

    fn bucket_log(&self) -> Vec<u8> {
        self.s3.object(&self.log_key()).unwrap()
    }

    /// The file `name` of the session's directory on machine `m`.
    fn local(&self, m: &str, name: &str) -> Option<Vec<u8>> {
        find(&self.root.join(m).join("koto-home"), name)
    }

    fn local_log(&self, m: &str) -> Option<Vec<u8>> {
        self.local(m, &format!("koto-{WF}.state.jsonl"))
    }

    /// The session's log and stamp on machine b.
    fn copy_on_b(&self) -> [Option<Vec<u8>>; 2] {
        [self.local_log("b"), self.local("b", "cloud-sync.json")]
    }

    /// The writes the bucket was asked for under the session's log key.
    fn log_writes(&self) -> usize {
        let key = self.log_key();
        self.s3
            .requests()
            .iter()
            .filter(|r| r.key == key && r.method != "GET" && r.method != "HEAD")
            .count()
    }

    /// The exit code of `koto status` on machine b when the bucket answers
    /// the read of the log with an error status.
    fn code_of_a_refused_read(&self) -> Option<i32> {
        self.s3.fail("GET", &self.log_key(), 500);
        let out = self.run("b", &["status", WF]);
        assert!(text(&out).contains("fetching it failed"), "{}", text(&out));
        assert_ne!(out.status.code(), Some(0), "{}", text(&out));
        self.s3.clear_faults();
        out.status.code()
    }

    fn log_reads(&self) -> usize {
        let key = self.log_key();
        self.s3
            .requests()
            .iter()
            .filter(|r| r.key == key && r.method == "GET")
            .count()
    }
}

/// The first file called `name` under `dir`.
fn find(dir: &Path, name: &str) -> Option<Vec<u8>> {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if let Some(found) = find(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|f| f == name) {
            return Some(std::fs::read(&path).unwrap());
        }
    }
    None
}

fn text(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Where an answer that carries `log` is cut.
#[derive(Debug, Clone, Copy)]
enum Cut {
    LineEnd,
    InsideLine,
}

impl Cut {
    /// The bytes of `log` that arrive: its first `lines` lines, and half of
    /// the next one for a cut inside a line.
    fn keep(self, log: &[u8], lines: usize) -> usize {
        let ends: Vec<usize> = (0..log.len()).filter(|i| log[*i] == b'\n').collect();
        let end = ends[lines - 1] + 1;
        match self {
            Cut::LineEnd => end,
            Cut::InsideLine => end + (ends[lines] - end) / 2,
        }
    }
}

fn lines(log: &[u8]) -> usize {
    log.iter().filter(|b| **b == b'\n').count()
}

/// A read of a log that breaks off fails with koto's own message for a
/// failed read, leaves this machine's files as they were, and doesn't stand
/// in the way of the next whole answer.
fn a_cut_log_is_a_failed_read(cut: Cut, with_copy: bool) {
    let m = Machines::new();
    if with_copy {
        m.ok("b", &["status", WF]);
        assert!(m.local_log("b").is_some());
        m.ok("a", NEXT);
    }
    let whole = m.bucket_log();
    let before = m.copy_on_b();
    assert_eq!(before[0].is_some(), with_copy);
    let failed = m.code_of_a_refused_read();

    let keep = cut.keep(&whole, lines(&whole) - 2);
    m.s3.cut_body(&m.log_key(), 0, keep);
    m.s3.clear_requests();
    let out = m.run("b", &["status", WF]);
    assert!(m.log_reads() >= 1, "the log was never read");
    assert!(
        text(&out).contains("fetching it failed"),
        "no \"fetching it failed\" for a cut at {keep} of {} bytes: {}",
        whole.len(),
        text(&out)
    );
    assert_eq!(out.status.code(), failed, "{}", text(&out));
    assert!(m.copy_on_b() == before, "a file changed: {}", text(&out));

    m.s3.clear_faults();
    m.ok("b", &["status", WF]);
    assert_eq!(m.local_log("b").as_ref(), Some(&whole));
    assert_eq!(m.bucket_log(), whole);
}

#[test]
fn a_log_cut_at_the_end_of_a_line_is_a_failed_read_without_a_local_copy() {
    a_cut_log_is_a_failed_read(Cut::LineEnd, false);
}

#[test]
fn a_log_cut_inside_a_line_is_a_failed_read_without_a_local_copy() {
    a_cut_log_is_a_failed_read(Cut::InsideLine, false);
}

#[test]
fn a_log_cut_at_the_end_of_a_line_is_a_failed_read_with_a_local_copy() {
    a_cut_log_is_a_failed_read(Cut::LineEnd, true);
}

#[test]
fn a_log_cut_inside_a_line_is_a_failed_read_with_a_local_copy() {
    a_cut_log_is_a_failed_read(Cut::InsideLine, true);
}

/// A command that writes stops at the failed read: the bucket is asked to
/// store no log.
#[test]
fn a_command_whose_read_of_the_log_failed_sends_no_log() {
    let note = |m: &Machines| m.ws.join("note").to_string_lossy().into_owned();
    for with_copy in [false, true] {
        for cut in [Cut::LineEnd, Cut::InsideLine] {
            for command in ["next", "context add", "session flush"] {
                let what = format!("{command}, {cut:?}, local copy: {with_copy}");
                let m = Machines::new();
                std::fs::write(note(&m), "a value\n").unwrap();
                if with_copy {
                    m.ok("b", &["status", WF]);
                    m.ok("a", NEXT);
                }
                let whole = m.bucket_log();
                let before = m.copy_on_b();
                let keep = cut.keep(&whole, lines(&whole) - 2);
                m.s3.cut_body(&m.log_key(), 0, keep);
                m.s3.clear_requests();
                let file = note(&m);
                let out = match command {
                    "next" => m.run("b", NEXT),
                    "context add" => {
                        m.run("b", &["context", "add", WF, "note", "--from-file", &file])
                    }
                    _ => m.run("b", &["session", "flush", WF]),
                };
                assert_eq!(m.log_writes(), 0, "{what}: {}", text(&out));
                assert_eq!(m.bucket_log(), whole, "{what}");
                // A flush with nothing owed reads no log and has nothing to
                // fail at.
                if m.log_reads() > 0 {
                    assert_ne!(out.status.code(), Some(0), "{what}: {}", text(&out));
                    assert!(text(&out).contains("failed"), "{what}: {}", text(&out));
                } else {
                    assert_eq!(command, "session flush", "{what}: the log was never read");
                }
                assert!(
                    m.copy_on_b() == before,
                    "{what}: a file changed: {}",
                    text(&out)
                );
            }
        }
    }
}

/// A push the bucket refuses reads the log again before it decides. When
/// that read breaks off, nothing is sent and the flush says it failed.
fn a_refused_push_sends_nothing_after_a_failed_read(cut: Cut) {
    let m = Machines::new();
    m.ok("b", &["status", WF]);
    let key = m.log_key();
    // b appends to its log while the bucket refuses writes, then a goes on.
    m.s3.fail_writes(503);
    let out = m.run("b", NEXT);
    assert!(text(&out).contains("push_owed"), "{}", text(&out));
    m.s3.clear_faults();
    m.ok("a", NEXT);
    m.ok("a", NEXT);
    let theirs = m.bucket_log();
    let ours = m.local_log("b").unwrap();
    assert_ne!(ours, theirs);

    // Every line that arrives is one b's log starts with too.
    let common = theirs
        .split_inclusive(|b| *b == b'\n')
        .zip(ours.split_inclusive(|b| *b == b'\n'))
        .take_while(|(t, o)| t == o)
        .count();
    let keep = cut.keep(&theirs, common - 1);
    m.s3.cut_body(&key, 0, keep);
    m.s3.clear_requests();
    let out = m.run("b", &["session", "flush", WF]);
    assert!(m.log_reads() >= 1, "the log was never read");
    assert!(m.bucket_log() == theirs, "a log was sent: {}", text(&out));
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("failed"), "{}", text(&out));
    assert!(m.local_log("b").as_ref() == Some(&ours), "b's log changed");

    // The next whole answer shows that both sides moved on.
    m.s3.clear_faults();
    let out = m.run("b", &["session", "flush", WF]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("conflict"), "{}", text(&out));
    assert_eq!(m.bucket_log(), theirs);
    assert_eq!(m.local_log("b"), Some(ours));
}

#[test]
fn a_refused_push_sends_nothing_after_a_read_cut_at_the_end_of_a_line() {
    a_refused_push_sends_nothing_after_a_failed_read(Cut::LineEnd);
}

#[test]
fn a_refused_push_sends_nothing_after_a_read_cut_inside_a_line() {
    a_refused_push_sends_nothing_after_a_failed_read(Cut::InsideLine);
}

/// A context value that breaks off isn't kept, and the next whole answer is.
#[test]
fn a_cut_context_value_is_a_failed_read() {
    let m = Machines::new();
    let value = "one line of the value\n".repeat(8);
    std::fs::write(m.ws.join("note"), &value).unwrap();
    m.ok("a", &["context", "add", WF, "note", "--from-file", "note"]);
    let key =
        m.s3.keys()
            .into_iter()
            .find(|k| k.ends_with("/ctx/note"))
            .unwrap();
    m.s3.cut_body(&key, 0, value.len() / 2);
    let out = m.run("b", &["context", "get", WF, "note"]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
    assert!(text(&out).contains("fetching it failed"), "{}", text(&out));

    m.s3.clear_faults();
    let out = m.ok("b", &["context", "get", WF, "note"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), value);
}

/// An answer that announces no length is read when its bytes hash to the
/// object's ETag, whether it was sent in chunks or not. One that broke off
/// doesn't, and is a failed read.
#[test]
fn an_answer_without_a_length_is_read_only_when_whole() {
    for in_chunks in [false, true] {
        let m = Machines::new();
        let whole = m.bucket_log();
        let key = m.log_key();
        let failed = m.code_of_a_refused_read();
        if in_chunks {
            m.s3.send_chunked(&key);
        } else {
            m.s3.drop_length(&key);
        }
        m.s3.cut_body(&key, 0, whole.len() / 2);
        let out = m.run("b", &["status", WF]);
        assert_eq!(out.status.code(), failed, "{}", text(&out));
        assert!(text(&out).contains("fetching it failed"), "{}", text(&out));
        assert!(m.local_log("b").is_none());

        m.s3.clear_faults();
        if in_chunks {
            m.s3.send_chunked(&key);
        } else {
            m.s3.drop_length(&key);
        }
        m.ok("b", &["status", WF]);
        assert_eq!(m.local_log("b"), Some(whole));
    }
}

/// The name-index entry of a session no state object backs.
const STALE: &str = "koto-names/gone/bbbbbbbbbbbbbbbb";

const PRUNE: &[&str] = &["session", "index", "audit", "--prune", "--yes"];

/// Half the name index's declaration doesn't read as no declaration: the
/// prune fails and deletes nothing.
#[test]
fn a_cut_declaration_is_a_failed_read_for_a_prune() {
    let m = Machines::new();
    let declared = declaration::valid();
    m.s3.put(declaration::KEY, &declared);
    m.s3.put(STALE, b"");
    m.s3.cut_body(declaration::KEY, 0, declared.len() / 2);
    let out = m.run("a", PRUNE);
    assert!(
        m.s3.object(STALE).is_some(),
        "the prune went on: {}",
        text(&out)
    );
    assert!(m.s3.object(declaration::KEY).is_some());
    assert_ne!(out.status.code(), Some(0), "{}", text(&out));
}

/// A push whose entry the bucket refuses asks whether the bucket declares
/// its index complete, and fails when the answer breaks off.
#[test]
fn a_cut_declaration_is_a_failed_read_for_a_push() {
    let m = Machines::new();
    let declared = declaration::valid();
    m.s3.put(declaration::KEY, &declared);
    m.s3.cut_body(declaration::KEY, 0, declared.len() / 2);
    let log = m.log_key();
    let prefix = log.split('/').next().unwrap();
    m.s3.fail("PUT", &format!("koto-names/second/{prefix}"), 403);
    let out = m.run("a", &["init", "second", "--template", "flow.md"]);
    let state = format!("{prefix}/second/koto-second.state.jsonl");
    assert!(
        m.s3.object(&state).is_none(),
        "the push went on: {}",
        text(&out)
    );
    assert!(text(&out).contains("couldn't be read"), "{}", text(&out));
}

/// A bucket that sends the whole object for a range has sent what it
/// announced: a declaration within koto's cap is read, and one past the cap
/// counts as none.
#[test]
fn a_whole_object_in_place_of_a_range_is_read_up_to_the_cap() {
    let m = Machines::new();
    m.s3.put(STALE, b"");
    m.s3.ignore_range(declaration::KEY);
    m.s3.put(declaration::KEY, &declaration::valid());
    let out = m.run("a", PRUNE);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(m.s3.object(STALE).is_some());

    let mut past = declaration::valid();
    past.resize(declaration::MAX_BYTES * 2, b' ');
    m.s3.put(declaration::KEY, &past);
    m.ok("a", PRUNE);
    assert!(m.s3.object(STALE).is_none());
}
