//! What a background action delivers when a process its command left behind
//! keeps the output pipe open (koto#1201).
//!
//! The runner waits a bounded time for each stream to end. When the wait runs
//! out, the result holds what was read by then, redacted as text that may
//! stop mid-value, and marks the stream as truncated.
//!
//! Most of the tests call the runner's function in this process. This process
//! isn't a child subreaper, so on Linux too a process that left the command's
//! group with `setsid` is out of the run's reach, as it is on macOS. The
//! others go through the koto binary.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use koto::action::{run_background_command, CommandEnv, CommandOutput};
use koto::redact::Redactor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long an escaped process lives if nothing stops it. Longer than the
/// reader wait by enough that it can't end first on a busy machine.
const ESCAPED_LIFETIME_SECS: u32 = 40;

/// `run_background_command` signals and reaps every child of its process, so
/// two of these tests must not run at once under `cargo test`, which gives
/// them one process.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills the escaped process whose pid is in the file, whether the test
/// passed or not.
struct StopEscaped(PathBuf);

impl Drop for StopEscaped {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        if let Some(pid) = pid.filter(|pid| *pid > 1) {
            // SAFETY: SIGKILL to the one process this test's command started
            // and recorded.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

/// Shell that starts a process in a session of its own, which records its pid
/// in `pid_file` and sleeps, and then waits for that pid. `redirect` says
/// which streams the process gives up. perl does it because macOS has no
/// `setsid` command.
fn leave_escaped(pid_file: &Path, redirect: &str) -> String {
    format!(
        "( perl -e 'use POSIX; POSIX::setsid() >= 0 or die; \
         open(F, \">\", \"{pid}.new\") or die; print F $$; close(F); \
         rename(\"{pid}.new\", \"{pid}\") or die; \
         exec \"sleep\", \"{ESCAPED_LIFETIME_SECS}\"' {redirect} & ); \
         i=0; while [ ! -s {pid} ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done; \
         [ -s {pid} ] || exit 9; ",
        pid = pid_file.display(),
    )
}

fn run(command: &str, dir: &Path, secrets: &[(&str, &str)]) -> (CommandOutput, Duration) {
    let redactor = Redactor::new(
        secrets
            .iter()
            .map(|(source, value)| (source.to_string(), value.to_string())),
    );
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    let env = CommandEnv::cleared(vec![("PATH".to_string(), path)], redactor);
    let started = Instant::now();
    let out = run_background_command(command, dir, 30, &env, &AtomicBool::new(false));
    (out, started.elapsed())
}

#[test]
fn output_read_before_the_wait_ran_out_is_delivered_and_marked() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("escaped");
    let _stop = StopEscaped(pid_file.clone());
    let command = format!(
        "{}echo printed; echo complained >&2; exit 0",
        leave_escaped(&pid_file, "")
    );

    let (out, took) = run(&command, tmp.path(), &[]);

    assert_eq!(out.exit_code, 0, "got {out:?}");
    assert_eq!(out.failure_kind, None);
    assert_eq!(
        out.stdout.as_str(),
        "printed\n",
        "delivered as exit 0 with empty stdout"
    );
    assert_eq!(out.stderr.as_str(), "complained\n");
    assert!(out.stdout_truncated, "stdout isn't marked: {out:?}");
    assert!(out.stderr_truncated, "stderr isn't marked: {out:?}");
    assert!(out.truncated);
    assert!(!out.stderr_ends_with_note);
    // The two streams share one five-second wait.
    assert!(
        took >= Duration::from_secs(5) && took < Duration::from_secs(25),
        "the run took {took:?}"
    );
}

#[test]
fn half_a_secret_is_masked_only_where_the_stream_was_cut_off() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("escaped");
    let _stop = StopEscaped(pid_file.clone());
    // stderr isn't held, so it ends by itself: its text is whole, and the
    // same characters at its end are what the command meant to print.
    let command = format!(
        "{}printf 'all s3cr3t-value-0123 half s3cr3t-value'; \
         printf 'half s3cr3t-value' >&2; exit 0",
        leave_escaped(&pid_file, "2>/dev/null")
    );

    let (out, _) = run(&command, tmp.path(), &[("API_KEY", "s3cr3t-value-0123")]);

    assert_eq!(out.exit_code, 0, "got {out:?}");
    assert_eq!(
        out.stdout.as_str(),
        "all [REDACTED:API_KEY] half [REDACTED:API_KEY]"
    );
    assert!(out.stdout_truncated);
    assert_eq!(out.stderr.as_str(), "half s3cr3t-value");
    assert!(!out.stderr_truncated, "stderr ended by itself: {out:?}");
    assert!(out.truncated);
}

/// `/proc` shows a process whose first thread has exited as one that has exited.
/// This one left the group and lost its parent, so the run has to find it, and
/// through it its child, below this process, a child subreaper as the runner is.
#[test]
#[cfg(target_os = "linux")]
fn a_process_whose_first_thread_has_exited_is_ended() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("escaped");
    let _stop = StopEscaped(pid_file);
    let _stop_child = StopEscaped(tmp.path().join("child"));
    // Once the state is Z it prints that, the number of threads and both start
    // times.
    let command = r#"(perl -Mthreads -MConfig -MPOSIX -e 'setsid;
        defined($c = fork) or die; exec qw(sleep 40) unless $c; async { sleep 40 };
        for ([child => $c], [escaped => $$]) { open F, ">$_->[0].new"; print F $_->[1];
        close F; rename "$_->[0].new", $_->[0] }
        syscall($Config{archname} =~ /x86_64/ ? 60 : 93, 0)' > /dev/null 2>&1 &)
        for i in $(seq 200); do sleep 0.1; [ -s escaped ] || continue
        set -- $(cut -d' ' -f3,20,22 /proc/$(cat escaped)/stat)
        [ $1 != Z ] || { echo $* $(cut -d' ' -f22 /proc/$(cat child)/stat); exit; }
        done; exit 9"#;
    let subreaper = |value: libc::c_ulong| {
        // SAFETY: prctl with PR_SET_CHILD_SUBREAPER only changes this process.
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, value, 0, 0, 0) }
    };

    subreaper(1);
    let (out, _) = run(command, tmp.path(), &[]);
    subreaper(0);

    assert_eq!(out.exit_code, 0, "got {out:?}");
    let printed = out.stdout.as_str().trim();
    let starts = printed.strip_prefix("Z 2 ").expect(printed).split(' ');
    let runs = |(name, start): &(&str, &str)| {
        let pid = std::fs::read_to_string(tmp.path().join(name)).unwrap();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let now: Vec<&str> = stat.split(' ').collect();
        // One that only waits to be reaped has one thread left in the count.
        now.get(21) == Some(start) && (now[2], now[19]) != ("Z", "1")
    };
    let left = ["escaped", "child"].into_iter().zip(starts).filter(runs);
    assert_eq!(left.collect::<Vec<_>>(), [], "still running");
}

/// 64 KiB is the most a stream can hold without being cut. It fills a Linux
/// pipe and is four times the macOS default, so the command can only finish
/// because the reader drains it.
#[test]
fn a_stream_that_ended_is_delivered_whole_and_unmarked() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let full = "0123456789abcde\n".repeat(4096);
    std::fs::write(tmp.path().join("full"), &full).unwrap();

    let (out, _) = run(
        "cat full; cat full >&2",
        tmp.path(),
        &[("API_KEY", "s3cr3t-value-0123")],
    );

    assert_eq!(out.exit_code, 0, "got {:?}", out.failure_kind);
    assert!(out.stdout.as_str() == full, "stdout differs");
    assert!(out.stderr.as_str() == full, "stderr differs");
    assert!(!out.stdout_truncated && !out.stderr_truncated && !out.truncated);
}

const TEMPLATE: &str = r#"---
name: background-output
version: "1.0"
initial_state: test
states:
  test:
    default_action:
      command: COMMAND
      background: true
      timeout_secs: 60
EXTRA    transitions:
      - target: done
  done:
    terminal: true
---

## test

Run the command.

## done

Done.
"#;

fn koto(home: &Path) -> std::process::Command {
    let mut cmd = koto_command::koto_std();
    cmd.env_remove("KOTO_TICK_SESSION")
        .env_remove("KOTO_BACKGROUND_OF")
        .current_dir(home)
        .env("HOME", home)
        .env("KOTO_HOME", home.join("koto-root"))
        .env("KOTO_SESSIONS_BASE", home.join("sessions"));
    cmd
}

fn next(home: &Path) -> serde_json::Value {
    let out = koto(home)
        .args(["next", "held-pipe", "--no-cleanup"])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "next printed no JSON ({e}): {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

/// Run a background action through koto in `home`. Its command prints
/// `printed` and exits 0 while something outside the run holds its stdout.
/// `extra` is more lines of the action. Returns the first tick's answer that
/// isn't "running", which is the one that delivers the run.
///
/// On macOS the command leaves an escaped process behind. On Linux the runner
/// is a child subreaper and would stop that process, so this process opens the
/// command's stdout itself and holds it, which no signal to the run undoes.
fn deliver_from_a_held_pipe(home: &Path, extra: &str) -> serde_json::Value {
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("koto-root")).unwrap();
    let pid_file = home.join("escaped");
    let _stop = (!cfg!(target_os = "linux")).then(|| StopEscaped(pid_file.clone()));
    let held = home.join("held");
    let command = if cfg!(target_os = "linux") {
        // The shell's own pid, so the test can find its stdout.
        format!(
            "echo $$ > {pid}.new; mv {pid}.new {pid}; \
             i=0; while [ ! -e {held} ] && [ $i -lt 200 ]; do sleep 0.1; i=$((i+1)); done; \
             echo printed; exit 0",
            pid = pid_file.display(),
            held = held.display(),
        )
    } else {
        format!("{}echo printed; exit 0", leave_escaped(&pid_file, ""))
    };
    let source = home.join("held-pipe.md");
    let quoted = serde_json::to_string(&command).unwrap();
    std::fs::write(
        &source,
        TEMPLATE.replace("COMMAND", &quoted).replace("EXTRA", extra),
    )
    .unwrap();
    let init = koto(home)
        .args(["init", "held-pipe", "--template", source.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let first = next(home);
    assert_eq!(
        first["blocking_conditions"][0]["status"], "running",
        "got {first}"
    );
    #[cfg(target_os = "linux")]
    let _stdout = {
        let limit = Instant::now() + Duration::from_secs(15);
        while !pid_file.exists() {
            assert!(Instant::now() < limit, "the command never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let stdout = std::fs::OpenOptions::new()
            .write(true)
            .open(format!("/proc/{}/fd/1", pid.trim()))
            .unwrap();
        std::fs::write(&held, "").unwrap();
        stdout
    };

    // Ticks answer "running" until the runner has written its result and gone.
    let limit = Instant::now() + Duration::from_secs(30);
    loop {
        let tick = next(home);
        if tick["blocking_conditions"][0]["status"] != "running" {
            return tick;
        }
        assert!(Instant::now() < limit, "the run never ended: {tick}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The whole way: the tick after the run delivers the kept output, with
/// koto's note that it was cut.
#[test]
fn the_tick_after_the_run_delivers_output_from_a_held_pipe() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();

    let done = deliver_from_a_held_pipe(home, "");

    assert_eq!(done["state"], "done", "got {done}");
    let log = find(&home.join("sessions"), "koto-held-pipe.state.jsonl").expect("a session log");
    let events: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let delivered: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "default_action_executed")
        .collect();
    assert_eq!(delivered.len(), 1, "got {delivered:?}");
    let payload = &delivered[0]["payload"];
    assert_eq!(payload["exit_code"], 0, "got {payload}");
    assert_eq!(
        payload["stdout"], "printed\n\n... [output truncated]",
        "got {payload}"
    );
    assert_eq!(payload["truncated"], true, "got {payload}");
}

/// The text may be only part of the value, so it isn't captured. An action
/// that allows an empty capture used to go on with an empty one here.
#[test]
fn a_capture_from_a_held_pipe_is_refused() {
    let _one = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();

    let answer = deliver_from_a_held_pipe(
        tmp.path(),
        "      capture_stdout_as: BRANCH\n      capture_allow_empty: true\n",
    );

    assert_eq!(answer["state"], "test", "got {answer}");
    let output = &answer["blocking_conditions"][0]["output"];
    assert_eq!(output["failure_kind"], "capture_failed", "got {answer}");
    assert_eq!(
        output["capture_error"]["case"], "disallowed_character",
        "got {answer}"
    );
}
