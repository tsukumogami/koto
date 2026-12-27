//! Every event on a session's state log lands on its own line, whoever
//! writes it and however the writer ends (koto#419).
//!
//! The defect: an append wrote its line and the line's newline as two
//! writes. A writer killed between them (a timed-out default action's
//! process group gets SIGKILL) left an event with no newline, and the next
//! append landed on the same line. From then on every write to the session
//! failed with `failed to parse last event line: trailing characters`.
//!
//! These tests run real `koto` processes against one session: many writers
//! at once with events of very different sizes, writers killed partway
//! through, a log already holding a merged line, and the background
//! children of a timed-out command still trying to write.

#![cfg(unix)]

#[path = "support/busy_add.rs"]
mod busy_add;
#[path = "support/host_session.rs"]
mod host_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, Output, Stdio};
use std::time::Duration;

use assert_fs::TempDir;
use serde_json::Value;

/// A session that stays in `work` until it is told otherwise, so writes to
/// it never race a transition.
const TEMPLATE: &str = r#"---
name: appends
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: [done]
    transitions:
      - target: finished
        when:
          go: done
  finished:
    terminal: true
---

## work

Work.

## finished

Done.
"#;

const NOTE: &str = "shared note";

fn sessions_base(dir: &Path) -> PathBuf {
    dir.join("sessions")
}

fn log_path(dir: &Path) -> PathBuf {
    sessions_base(dir).join("s").join("koto-s.state.jsonl")
}

fn koto(dir: &Path) -> StdCommand {
    let mut cmd = koto_command::koto_std();
    cmd.current_dir(dir);
    cmd.env("KOTO_SESSIONS_BASE", sessions_base(dir));
    // Keep the user's ~/.koto/config.toml (which may select the cloud
    // backend) out of the test.
    cmd.env("HOME", dir);
    cmd.env_remove("CLAUDE_CODE_SESSION_ID");
    cmd.env_remove("KOTO_WORKFLOWS_DIR");
    cmd.env_remove("KOTO_TICK_SESSION");
    // Every command runs as `s`'s own agent session, whose anchor holds it.
    cmd.env("KOTO_ANCHOR", OWN_ANCHOR);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// The anchor of the agent session that owns `s`.
const OWN_ANCHOR: &str = "anchor-own";

fn run_ok(dir: &Path, args: &[&str]) -> std::process::Output {
    let out = koto(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "koto {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// A session `s` with a `note` key, plus the files the writers read.
fn setup(dir: &Path) {
    std::fs::create_dir_all(sessions_base(dir)).unwrap();
    run_ok(
        dir,
        &[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "own",
            "--source",
            "startup",
        ],
    );
    let template = dir.join("appends.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    run_ok(
        dir,
        &["init", "s", "--template", template.to_str().unwrap()],
    );
    std::fs::write(dir.join("note.txt"), NOTE).unwrap();
    run_ok(
        dir,
        &["context", "add", "s", "note", "--from-file", "note.txt"],
    );
    // A decision whose event is far larger than a page and than PIPE_BUF.
    let decision = serde_json::json!({
        "choice": "the large one",
        "rationale": "r".repeat(20_000),
        "alternatives_considered": ["x".repeat(2_000)],
    });
    std::fs::write(dir.join("decision.json"), decision.to_string()).unwrap();
}

/// One writer of each kind, by index: a context write (small event), a
/// context read (a small line in the read spool, not in the log), and a
/// decision (an event of more than 20 KB).
fn writer(dir: &Path, i: usize) -> StdCommand {
    let key = format!("k{i}");
    let args: Vec<&str> = match i % 3 {
        0 => vec!["context", "add", "s", &key, "--from-file", "note.txt"],
        1 => vec!["context", "get", "s", "note"],
        _ => vec!["decisions", "record", "s", "--with-data", "@decision.json"],
    };
    let mut cmd = koto(dir);
    if i % 3 == 1 {
        // A reader carries the tick's marker naming `s`, as a command `s`'s
        // own tick runs does.
        cmd.env("KOTO_TICK_SESSION", "s");
    }
    cmd.args(&args);
    cmd
}

/// Runs the `writers` at once and returns how each ended, with its index.
///
/// The context writes are the only writers whose wait for the log's lock is
/// bounded, so on a busy machine they alone can be refused, having written
/// nothing (koto#1077). A refused one is run again once every writer has
/// ended (`support/busy_add.rs`), so every writer's event is due on the log.
///
/// An index must not come up twice in a test: a context write's key is named
/// after it, and that is how a refused one is known to have left nothing.
fn run_writers(dir: &Path, writers: std::ops::Range<usize>) -> Vec<(usize, Output)> {
    let first = writers.start;
    let children: Vec<Child> = writers
        .clone()
        .map(|i| writer(dir, i).spawn().unwrap())
        .collect();
    let mut outs: Vec<Output> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    let log = log_path(dir);
    let refused_but_wrote = busy_add::rerun_refused(
        &mut outs,
        |n| {
            let key = format!("k{}", first + n);
            log.with_file_name("ctx").join(&key).exists()
                || busy_add::times_added(&std::fs::read_to_string(&log).unwrap(), &key) > 0
        },
        |n| writer(dir, first + n).output().unwrap(),
    );
    assert!(
        refused_but_wrote.is_empty(),
        "context writes {refused_but_wrote:?} from writer {first} on said nothing was written, \
         and something was"
    );
    writers.zip(outs).collect()
}

/// Fails the test when writer `i` didn't succeed, saying what it ran, how it
/// ended (its exit code, or the signal that killed it) and everything it
/// printed. koto prints many command errors as JSON on stdout, so a failure
/// with nothing on stderr still says what went wrong.
fn assert_writer_ok(i: usize, out: &std::process::Output) {
    use std::os::unix::process::ExitStatusExt as _;
    if out.status.success() {
        return;
    }
    let ended = match (out.status.code(), out.status.signal()) {
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(signal)) => format!("killed by signal {signal}"),
        (None, None) => format!("{:?}", out.status),
    };
    let args: Vec<String> = writer(Path::new("."), i)
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    panic!(
        "writer {i} (koto {}) failed: {ended}\nstdout: {}\nstderr: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Under coverage, an instrumented koto writes its profile on exit, and one
/// SIGKILLed while writing it leaves a corrupt file that fails the whole
/// report's merge. A process this file may kill sends its profile nowhere.
const NO_PROFILE: (&str, &str) = ("LLVM_PROFILE_FILE", "/dev/null");

/// What each line after the header holds: the number of JSON values on it,
/// or `None` when it doesn't parse through to its end.
fn values_per_line(content: &str) -> Vec<(String, Option<usize>)> {
    content
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut n = 0;
            for v in serde_json::Deserializer::from_str(l).into_iter::<Value>() {
                if v.is_err() {
                    return (l.to_string(), None);
                }
                n += 1;
            }
            (l.to_string(), Some(n))
        })
        .collect()
}

/// Every line after the header holds exactly one event and seqs run 1..=n.
/// Returns the events.
fn assert_one_event_per_line(path: &Path) -> Vec<Value> {
    let content = std::fs::read_to_string(path).unwrap();
    assert!(content.ends_with('\n'), "the log must end in a newline");
    for (line, n) in values_per_line(&content) {
        assert_eq!(
            n,
            Some(1),
            "a line holding other than one event: {line:.300}"
        );
    }
    let events: Vec<Value> = content
        .lines()
        .skip(1)
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let seqs: Vec<u64> = events.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    events
}

fn count(events: &[Value], kind: &str) -> usize {
    events.iter().filter(|e| e["type"] == kind).count()
}

/// Sixty writers at once, a third of them writing 20 KB events, in three
/// rounds: no line ever holds more than one event.
#[test]
fn parallel_writers_of_different_sizes_never_share_a_line() {
    const WRITERS: usize = 60;
    const ROUNDS: usize = 3;
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);
    let before = assert_one_event_per_line(&log_path(dir));

    let outs: Vec<(usize, Output)> = (0..ROUNDS)
        .flat_map(|round| run_writers(dir, round * WRITERS..(round + 1) * WRITERS))
        .collect();

    // The log first: a failed writer must not hide a line holding two events.
    let events = assert_one_event_per_line(&log_path(dir));
    for (i, out) in &outs {
        assert_writer_ok(*i, out);
    }
    let per_kind = WRITERS / 3 * ROUNDS;
    assert_eq!(
        count(&events, "context_added") - count(&before, "context_added"),
        per_kind
    );
    // The reads are whole lines of the read spool, and none is in the log.
    assert_eq!(count(&events, "context_read"), 0);
    let spool = std::fs::read_to_string(log_path(dir).with_file_name("context-reads.jsonl"));
    let reads: Vec<Value> = spool
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(count(&reads, "context_read"), per_kind);
    assert_eq!(count(&events, "decision_recorded"), per_kind);
}

/// Writers killed at staggered moments, many of them partway through their
/// run, never leave a line holding two events. Unless a kill cut the last
/// line short, which ends the test (a truncated tail behaves as it always
/// has), the session then takes a write.
#[test]
fn writers_killed_mid_append_never_merge_two_events() {
    const WRITERS: usize = 45;
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);

    for round in 0..4u64 {
        let mut children: Vec<Child> = (0..WRITERS)
            .map(|i| {
                writer(dir, i)
                    .env(NO_PROFILE.0, NO_PROFILE.1)
                    .spawn()
                    .unwrap()
            })
            .collect();
        for (i, child) in children.iter_mut().enumerate() {
            // Staggered kills spread over the writers' run: some before
            // they open the log, some while they hold the lock, some after.
            std::thread::sleep(Duration::from_micros(
                ((i as u64 * 7 + round * 13) % 23) * 150,
            ));
            let _ = child.kill();
        }
        for child in children {
            let _ = child.wait_with_output();
        }
        let content = std::fs::read_to_string(log_path(dir)).unwrap();
        let lines = values_per_line(&content);
        for (n, (line, values)) in lines.iter().enumerate() {
            let last = n == lines.len() - 1;
            match values {
                Some(1) => {}
                // A write cut short by the kill can only ever be the last line.
                None if last => {}
                other => panic!("round {round}: line holds {other:?} values: {line:.300}"),
            }
        }
        if lines.last().is_some_and(|(_, v)| v.is_none()) {
            // A torn tail behaves as it always has; nothing more to check.
            return;
        }
    }

    run_ok(
        dir,
        &["context", "add", "s", "after", "--from-file", "note.txt"],
    );
    let events = assert_one_event_per_line(&log_path(dir));
    assert!(events.iter().any(|e| e["payload"]["key"] == "after"));
}

/// The state a writer killed between its line and its newline leaves, which
/// is how the merge in koto#419 began: the log ends in a complete event with
/// no newline. Twenty writers then append at once, beside ten readers, whose
/// lines go to the read spool. The first writer must
/// start a new line rather than continue that one.
#[test]
fn an_event_left_without_its_newline_still_gets_a_line_of_its_own() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);
    let log = log_path(dir);
    let content = std::fs::read_to_string(&log).unwrap();
    std::fs::write(&log, content.strip_suffix('\n').unwrap()).unwrap();

    let outs = run_writers(dir, 0..30);
    let events = assert_one_event_per_line(&log);
    for (i, out) in &outs {
        assert_writer_ok(*i, out);
    }
    assert_eq!(events.len(), content.lines().count() - 1 + 20);
}

/// The log as koto#419 found it: the last line holds a complete event
/// followed by another, with no newline between them. A write to the
/// session used to fail with `persistence_error`; now it splits the line,
/// keeps the log as it was, says so on stderr, and lands its own event.
#[test]
fn a_merged_last_line_is_split_by_the_next_write() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);
    run_ok(dir, &["context", "get", "s", "note"]);
    let log = log_path(dir);
    let content = std::fs::read_to_string(&log).unwrap();
    let body = content.strip_suffix('\n').unwrap();
    let cut = body.rfind('\n').unwrap();
    let merged = format!("{}{}\n", &body[..cut], &body[cut + 1..]);
    std::fs::write(&log, &merged).unwrap();
    let lines_before = merged.lines().count();

    // A read sees both merged events, and warns.
    let out = run_ok(dir, &["status", "s"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("holds 2 events written with no newline between them"),
        "{stderr}"
    );

    let out = run_ok(
        dir,
        &["context", "add", "s", "after", "--from-file", "note.txt"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("held 2 events written with no newline between them")
            && stderr.contains("split it into one line per event"),
        "{stderr}"
    );

    let events = assert_one_event_per_line(&log);
    assert_eq!(
        events.len(),
        lines_before - 1 + 1 + 1,
        "both merged events kept, one added"
    );
    let backups: Vec<PathBuf> = std::fs::read_dir(log.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with("-merged.bak"))
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), merged);

    // The session is fully usable again.
    run_ok(dir, &["context", "get", "s", "after"]);
    assert_one_event_per_line(&log);
}

/// Reads recover from a truncated last line with a warning and leave it
/// where it is, and a write cuts it off and says so in the log.
#[test]
fn a_write_cuts_a_truncated_last_line_that_a_read_leaves() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);
    let log = log_path(dir);
    let content = std::fs::read_to_string(&log).unwrap();
    let truncated = &content[..content.len() - 20];
    std::fs::write(&log, truncated).unwrap();

    let out = run_ok(dir, &["status", "s"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: truncated final line"));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), truncated);

    run_ok(
        dir,
        &["context", "add", "s", "after", "--from-file", "note.txt"],
    );
    let whole = &truncated[..truncated.rfind('\n').unwrap() + 1];
    let written = std::fs::read_to_string(&log).unwrap();
    let added: Vec<serde_json::Value> = written
        .strip_prefix(whole)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let types: Vec<_> = added.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["log_tail_cut", "context_added"]);
    assert_one_event_per_line(&log);
}

/// The background children and grandchildren of a command that timed out
/// keep calling `koto` against the session until the timeout kills their
/// process group. Once the runner returns, nothing they started writes to
/// the log again, and every line holds one event.
#[test]
fn a_timed_out_commands_children_never_write_after_it_returns() {
    use koto::action::{run_shell_command, CommandEnv, FailureKind};
    use koto::redact::Redactor;

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    setup(dir);
    // A cleared environment, so the writers' koto inherits no
    // `KOTO_SESSION_*` from the shell running the tests.
    let env = CommandEnv::cleared(
        vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            (
                "KOTO".to_string(),
                koto_command::koto_bin().to_string_lossy().into_owned(),
            ),
            (
                "KOTO_SESSIONS_BASE".to_string(),
                sessions_base(dir).to_string_lossy().into_owned(),
            ),
            ("HOME".to_string(), dir.to_string_lossy().into_owned()),
            // The timeout kills these writers wherever they are.
            (NO_PROFILE.0.to_string(), NO_PROFILE.1.to_string()),
            // The command runs in a process group of its own, so a test
            // killed from outside can't stop it. Every loop in it checks
            // this id and ends once the test is gone. The background loops
            // hold no output pipe, so if the timeout ever leaves one running,
            // the runner still returns and the checks below fail.
            ("TEST_PID".to_string(), std::process::id().to_string()),
        ],
        Redactor::empty(),
    );
    let out = run_shell_command(
        "( i=0; while kill -0 \"$TEST_PID\"; do i=$((i+1)); \
           \"$KOTO\" context add s c$i --from-file note.txt; done ) >/dev/null 2>&1 & \
         sh -c '( while kill -0 \"$TEST_PID\"; do \
           \"$KOTO\" decisions record s --with-data @decision.json; done ) & wait' \
           >/dev/null 2>&1 & \
         ( while kill -0 \"$TEST_PID\"; do \
           \"$KOTO\" context get s note; done ) >/dev/null 2>&1 & \
         n=0; while [ $n -lt 60 ] && kill -0 \"$TEST_PID\" 2>/dev/null; do \
           sleep 1; n=$((n+1)); done",
        dir,
        2,
        &env,
    );
    assert_eq!(
        out.failure_kind,
        Some(FailureKind::TimedOut),
        "{}",
        out.stderr
    );

    let log = log_path(dir);
    let at_return = std::fs::read(&log).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        std::fs::read(&log).unwrap(),
        at_return,
        "something the timed-out command started wrote after it returned"
    );
    let events = assert_one_event_per_line(&log);
    assert!(
        count(&events, "context_added") > 1,
        "the writers ran before the timeout"
    );

    run_ok(
        dir,
        &["context", "add", "s", "after", "--from-file", "note.txt"],
    );
    assert_one_event_per_line(&log);
}
