//! A decision write that waits on its session's manifest lock says which
//! lock and who holds it, and gives up inside the ten seconds its callers
//! allow (koto#938).
//!
//! Before, `koto decisions record` waited on the lock with no bound and no
//! word: a caller that stopped it after ten seconds could only guess that
//! "koto may be waiting on a store lock".

#![cfg(unix)]

#[path = "support/fake_s3.rs"]
mod fake_s3;
#[path = "support/koto_command.rs"]
mod koto_command;

#[path = "support/fleet_home.rs"]
mod fleet_home;

use fake_s3::FakeS3;
use fleet_home::*;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const AGENT: &str = "11111111-2222-3333-4444-555555555555";

/// A helper process holding an exclusive `flock` on `path` until dropped,
/// with the stamp a koto holder writes: its pid, the time and `command`.
struct Holder {
    child: std::process::Child,
    pid: u32,
}

impl Holder {
    fn hold(path: &Path, command: &str) -> Holder {
        let mut child = Command::new("perl")
            .arg("-e")
            .arg(
                r#"use Fcntl qw(:flock);
                   open(my $h, "+>", $ARGV[0]) or die "open: $!";
                   flock($h, LOCK_EX) or die "flock: $!";
                   print $h "$$ " . time() . " $ARGV[1]\n";
                   $h->flush();
                   $| = 1;
                   print "held\n";
                   sleep 300;"#,
            )
            .arg(path)
            .arg(command)
            .stdout(Stdio::piped())
            .spawn()
            .expect("perl runs");
        let pid = child.id();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "held");
        Holder { child, pid }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// Run koto on `home` with the local backend and `env`, killing it after
/// `limit`: a run that hasn't finished by then comes back with no code.
fn run_bounded(home: &Home, env: &[(&str, &str)], args: &[&str], limit: Duration) -> Run {
    let koto_dir = koto_command::koto_bin().parent().unwrap().to_path_buf();
    let mut cmd = koto_command::koto_std();
    cmd.env_clear()
        .current_dir(&home.ws)
        .env("PATH", format!("{}:{SYSTEM_PATH}", koto_dir.display()))
        .env("HOME", &home.home)
        .env("XDG_CACHE_HOME", &home.cache)
        .env("KOTO_SESSION_BACKEND", "local")
        .env("CLAUDE_CODE_SESSION_ID", AGENT)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code();
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let took = started.elapsed();
    let mut stdout = String::new();
    let mut stderr = String::new();
    use std::io::Read;
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut stdout);
    }
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut stderr);
    }
    Run {
        code,
        stdout,
        stderr,
        took,
    }
}

fn record(session: &str) -> Vec<&str> {
    vec![
        "decisions",
        "record",
        session,
        "--kind=judgment",
        "--outcome=settled",
        "--subject",
        "what=probe",
        "--by=session",
    ]
}

/// A local home with one workflow, `w`, and the path of its manifest lock.
fn home_with_workflow() -> (FakeS3, Home, PathBuf) {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let template = home.ws.join("work.md");
    std::fs::write(&template, TEMPLATE).unwrap();
    let init = run_bounded(
        &home,
        &[],
        &["init", "w", "--template", template.to_str().unwrap()],
        Duration::from_secs(60),
    );
    assert_eq!(init.code, Some(0), "{}\n{}", init.stdout, init.stderr);
    let dir = run_bounded(
        &home,
        &[],
        &["session", "dir", "w"],
        Duration::from_secs(60),
    );
    assert_eq!(dir.code, Some(0), "{}", dir.stderr);
    let ctx = PathBuf::from(dir.stdout.trim()).join("ctx");
    std::fs::create_dir_all(&ctx).unwrap();
    (s3, home, ctx.join("manifest.lock"))
}

/// While another process holds the session's manifest lock, a record
/// waits a bounded time, says on stderr which lock it waits on and who
/// holds it, then refuses with `store_lock_held`, naming the lock and the
/// holder's pid and command, and writes nothing. Once the lock is free the
/// same record goes through.
#[test]
fn a_record_behind_a_held_manifest_lock_names_it_and_gives_up_in_time() {
    let (_s3, home, lock) = home_with_workflow();
    let holder = Holder::hold(&lock, "koto context add");
    let wait = [("KOTO_TEST_DECISION_LOCK_WAIT_MS", "2500")];

    let run = run_bounded(&home, &wait, &record("w"), Duration::from_secs(20));
    assert!(
        run.code.is_some(),
        "decisions record was still waiting on a held lock after {:?} and never said which lock and who holds it; its stderr: {}",
        run.took,
        run.stderr
    );
    assert_eq!(run.code, Some(3), "{}\n{}", run.stdout, run.stderr);
    assert!(
        run.took < Duration::from_secs(8),
        "the refusal took {:?}",
        run.took
    );
    // The refusal is JSON on stdout, where `shirabe question attempt` reads
    // a koto refusal's code and message.
    let err: serde_json::Value = serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|e| panic!("no JSON refusal ({e}): {}\n{}", run.stdout, run.stderr));
    assert_eq!(err["code"], "store_lock_held", "{err}");
    let message = err["error"].as_str().unwrap();
    for part in [
        lock.display().to_string(),
        format!("pid {}", holder.pid),
        "`koto context add`".to_string(),
        "holding it for".to_string(),
    ] {
        assert!(message.contains(&part), "no {part:?} in: {message}");
    }
    let waiting = run
        .stderr
        .lines()
        .find(|l| l.starts_with("koto: waiting for "))
        .unwrap_or_else(|| panic!("no waiting line on stderr: {}", run.stderr));
    assert!(waiting.contains(&lock.display().to_string()), "{waiting}");
    assert!(
        waiting.contains(&format!("pid {}", holder.pid)),
        "{waiting}"
    );

    let decisions = lock.parent().unwrap().join("koto").join("decisions");
    let written = std::fs::read_dir(&decisions)
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(written, 0, "the refused record wrote a decision");

    drop(holder);
    let run = run_bounded(&home, &wait, &record("w"), Duration::from_secs(20));
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(
        !run.stderr.contains("koto: waiting for"),
        "a free lock still printed a wait: {}",
        run.stderr
    );
}

/// A koto command that takes the manifest lock stamps it with its pid and
/// its subcommand words, never its arguments, so the next waiter can name
/// it; once it lets the lock go, the stamp is cleared, so a waiter never
/// names a holder that has gone. The debug build's fault hook stops the
/// record while it holds the lock, which leaves the stamp to read.
#[test]
fn a_manifest_lock_taken_by_koto_carries_its_holder() {
    let (_s3, home, lock) = home_with_workflow();
    let fault = [("KOTO_TEST_DECISION_FAULT", "locked")];
    let run = run_bounded(&home, &fault, &record("w"), Duration::from_secs(20));
    assert_eq!(run.code, Some(86), "{}\n{}", run.stdout, run.stderr);
    let stamp = std::fs::read_to_string(&lock).unwrap();
    let parts: Vec<&str> = stamp.trim().splitn(3, ' ').collect();
    assert_eq!(parts.len(), 3, "{stamp:?}");
    assert!(parts[0].parse::<u32>().is_ok(), "{stamp:?}");
    assert!(parts[1].parse::<u64>().is_ok(), "{stamp:?}");
    assert_eq!(parts[2], "koto decisions record", "{stamp:?}");

    let run = run_bounded(&home, &[], &record("w"), Duration::from_secs(20));
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(
        std::fs::read_to_string(&lock).unwrap(),
        "",
        "a released lock kept its stamp"
    );
}

/// A record reads only its own session: with 1,600 other sessions in the
/// store whose state files are FIFOs, which block any process that opens
/// one to read, the record still finishes at once. A write that walked the
/// store, and so took longer the more sessions it held, would hang here.
#[test]
fn a_record_opens_no_other_session() {
    let (_s3, home, lock) = home_with_workflow();
    let sessions = lock.parent().unwrap().parent().unwrap().parent().unwrap();
    for i in 0..1600 {
        let id = format!("other{i}");
        let dir = sessions.join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join(format!("koto-{id}.state.jsonl"));
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::mkfifo(c.as_ptr(), 0o600) },
            0,
            "{}",
            fifo.display()
        );
    }
    let run = run_bounded(&home, &[], &record("w"), Duration::from_secs(30));
    assert_eq!(
        run.code,
        Some(0),
        "decisions record with 1,600 other sessions did not finish ({:?}): {}\n{}",
        run.took,
        run.stdout,
        run.stderr
    );
}

/// One state with a failing, overridable command gate in front of `done`.
const GATED: &str = r#"---
name: gated
version: "1.0"
initial_state: work
states:
  work:
    gates:
      ci:
        type: command
        command: "exit 1"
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

/// A local home with workflow `g` blocked on its gate, the path of its
/// manifest lock and the path of its event log.
fn home_with_blocked_gate() -> (FakeS3, Home, PathBuf, PathBuf) {
    let s3 = FakeS3::start(BUCKET);
    let home = Home::new(&s3, "machine-a");
    let template = home.ws.join("gated.md");
    std::fs::write(&template, GATED).unwrap();
    let limit = Duration::from_secs(60);
    let init = run_bounded(
        &home,
        &[],
        &["init", "g", "--template", template.to_str().unwrap()],
        limit,
    );
    assert_eq!(init.code, Some(0), "{}\n{}", init.stdout, init.stderr);
    let tick = run_bounded(&home, &[], &["next", "g"], limit);
    assert!(tick.code.is_some(), "{}", tick.stderr);
    let dir = run_bounded(&home, &[], &["session", "dir", "g"], limit);
    assert_eq!(dir.code, Some(0), "{}", dir.stderr);
    let dir = PathBuf::from(dir.stdout.trim());
    std::fs::create_dir_all(dir.join("ctx")).unwrap();
    (
        s3,
        home,
        dir.join("ctx/manifest.lock"),
        dir.join("koto-g.state.jsonl"),
    )
}

/// The types of the events in the log at `log`, in order.
fn event_types(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .skip(1)
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["type"].as_str().unwrap_or_default().to_string()
        })
        .collect()
}

/// A `koto next --to` past an unmet gate records the gate pass with its
/// transition. Behind a held manifest lock it refuses with exit 3, a wait
/// to sit out, not exit 2, which tells an agent to change its input, and
/// appends nothing.
#[test]
fn a_to_past_a_gate_behind_a_held_lock_exits_3_and_appends_nothing() {
    let (_s3, home, lock, log) = home_with_blocked_gate();
    let before = event_types(&log);
    let holder = Holder::hold(&lock, "koto context add");
    let wait = [("KOTO_TEST_DECISION_LOCK_WAIT_MS", "1500")];
    let to = ["next", "g", "--to", "done", "--no-cleanup"];

    let run = run_bounded(&home, &wait, &to, Duration::from_secs(20));
    assert_eq!(run.code, Some(3), "{}\n{}", run.stdout, run.stderr);
    let out: serde_json::Value = serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|e| panic!("no JSON refusal ({e}): {}\n{}", run.stdout, run.stderr));
    assert_eq!(out["error"]["code"], "persistence_error", "{out}");
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.contains("nothing was written"), "{message}");
    assert!(
        message.contains(&format!("pid {}", holder.pid)),
        "{message}"
    );
    assert_eq!(
        event_types(&log),
        before,
        "the refused --to appended an event"
    );

    drop(holder);
    let run = run_bounded(&home, &[], &to, Duration::from_secs(60));
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert!(event_types(&log).contains(&"directed_transition".to_string()));
}

/// `koto decisions record --with-data` appends its choice event before it
/// writes the choice's decision. When the lock is held at the decision, the
/// command keeps its output and says the choice was recorded and the
/// decision wasn't, and that running it again would record the choice
/// twice: it never tells the agent to run it again.
#[test]
fn a_choice_recorded_before_a_held_lock_says_not_to_run_it_again() {
    let (_s3, home, lock, log) = home_with_blocked_gate();
    let holder = Holder::hold(&lock, "koto context add");
    let wait = [("KOTO_TEST_DECISION_LOCK_WAIT_MS", "1500")];
    let data = r#"{"choice":"keep the gate","rationale":"it is right"}"#;

    let run = run_bounded(
        &home,
        &wait,
        &["decisions", "record", "g", "--with-data", data],
        Duration::from_secs(20),
    );
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let out: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap();
    assert_eq!(out["decisions_recorded"], 1, "{out}");
    for part in [
        "the choice was recorded in 'g', but not as a decision",
        &format!("pid {}", holder.pid),
        "Don't run the command again",
    ] {
        assert!(
            run.stderr.contains(part),
            "missing {part:?}: {}",
            run.stderr
        );
    }
    assert!(
        !run.stderr.contains("nothing was written"),
        "{}",
        run.stderr
    );
    let choices = event_types(&log)
        .into_iter()
        .filter(|t| t == "decision_recorded")
        .count();
    assert_eq!(choices, 1, "the choice is in the log once");
}

/// `koto disputes record` appends its dispute before its decision, and
/// says the same as a choice does when the lock is held at the decision.
#[test]
fn a_dispute_recorded_before_a_held_lock_says_not_to_run_it_again() {
    let (_s3, home, lock, log) = home_with_blocked_gate();
    let holder = Holder::hold(&lock, "koto context add");
    let wait = [("KOTO_TEST_DECISION_LOCK_WAIT_MS", "1500")];

    let run = run_bounded(
        &home,
        &wait,
        &[
            "disputes", "record", "g", "--gate", "ci", "--rule", "r1", "--reason", "wrong", "--by",
            "agent",
        ],
        Duration::from_secs(20),
    );
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    for part in [
        "the dispute was recorded in 'g', but not as a decision",
        &format!("pid {}", holder.pid),
        "Don't run the command again",
    ] {
        assert!(
            run.stderr.contains(part),
            "missing {part:?}: {}",
            run.stderr
        );
    }
    let disputes = event_types(&log)
        .into_iter()
        .filter(|t| t == "finding_disputed")
        .count();
    assert_eq!(disputes, 1, "the dispute is in the log once");
}
