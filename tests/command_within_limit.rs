//! `run_shell_command_within`: a command that runs past its limit is ended
//! with what it started, and nothing else is.
//!
//! Most of the tests call the function in this process, which then is what
//! koto is in a `koto next`. Those about processes that left the command's
//! group, or that were below koto before it, are Linux only: macOS has no
//! `/proc` and no subreaper, so there koto reaches the process group alone.

#![cfg(unix)]

#[path = "support/decider_stub.rs"]
mod decider_stub;
#[path = "support/host_session.rs"]
mod host_session;

#[path = "support/decider_session.rs"]
mod decider_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use koto::action::{run_shell_command, run_shell_command_within};
use koto::action::{CommandEnv, CommandOutput, FailureKind};
use koto::redact::Redactor;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The function looks at every process below this one and changes a setting
/// of the whole process, so two of these tests must not run at once under
/// `cargo test`, which gives them one process.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Shell that waits for the file `$1`, for about ten seconds at most.
const AWAIT: &str = "await() { i=0; while [ ! -e $1 ] && [ $i -lt 500 ]; do \
                     sleep 0.02; i=$((i+1)); done; }; ";

/// A directory for one test's processes. Shell that runs in it has:
///
/// - `sh $STAY <name>`: a process that writes its pid to `<name>.pid` and
///   then sleeps for [`Processes::life`], which it takes from its own file
///   name, so the command line holds that number from the start;
/// - `$AWAY <command>`: the command in a session, and so a group, of its own.
///   perl does it because macOS has no `setsid` command.
///
/// Dropping it kills every process that wrote its pid, passed or failed.
struct Processes {
    dir: tempfile::TempDir,
    started: Vec<Child>,
    _one: MutexGuard<'static, ()>,
}

impl Processes {
    fn new() -> Self {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(exited_child(), None, "an earlier test left a child");
        let dir = tempfile::tempdir().unwrap();
        let stay = "echo $$ > $1.new; mv $1.new $1.pid; exec sleep ${0#stay-}\n";
        std::fs::write(dir.path().join(format!("stay-{}", Self::life())), stay).unwrap();
        let away = "use POSIX; POSIX::setsid() >= 0 or die; exec @ARGV;\n";
        std::fs::write(dir.path().join("away"), away).unwrap();
        Self {
            dir,
            started: Vec::new(),
            _one: one,
        }
    }

    /// Seconds a process sleeps when nothing ends it. The fraction holds this
    /// process's id, so a command line with it is one of this test's.
    fn life() -> String {
        format!("30.0{}", std::process::id())
    }

    fn vars() -> Vec<(String, String)> {
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        vec![
            ("PATH".to_string(), path),
            ("STAY".to_string(), format!("stay-{}", Self::life())),
            ("AWAY".to_string(), "perl away".to_string()),
        ]
    }

    /// Run `command` within `limit_ms`. The call never ends a command before
    /// the limit. The time after it isn't measured here, since any machine can
    /// be slow: the three seconds only tell the call from one that waits for
    /// the command, or for about five seconds as [`run_shell_command`] can.
    fn run(&self, command: &str, limit_ms: u64) -> CommandOutput {
        let env = CommandEnv::cleared(Self::vars(), Redactor::empty());
        let limit = Duration::from_millis(limit_ms);
        let started = Instant::now();
        let out = run_shell_command_within(command, self.dir.path(), limit, &env);
        let took = started.elapsed();
        assert!(took < limit + Duration::from_secs(3), "{took:?}: {out:?}");
        let ended = out.failure_kind == Some(FailureKind::TimedOut);
        assert!(!ended || took >= limit, "{took:?}: {out:?}");
        out
    }

    /// The pid `name` wrote, once it has.
    fn pid(&self, name: &str) -> i32 {
        let file = self.dir.path().join(format!("{name}.pid"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if let Ok(pid) = text.trim().parse() {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{name} never started");
    }

    /// Which of `names` are running. All of them have to have started.
    fn alive<'a>(&self, names: &[&'a str]) -> Vec<&'a str> {
        let running = |name: &&&str| is_ours(self.pid(name));
        names.iter().filter(running).copied().collect()
    }
}

/// Whether `pid` runs, and is a process one of these tests started. A zombie
/// has no command line, so it doesn't count.
fn is_ours(pid: i32) -> bool {
    let out = Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&Processes::life())
}

/// `waitpid` on any child, without blocking: `None` when this process has
/// no child, `Some(0)` when it has some and none of them has exited.
fn exited_child() -> Option<i32> {
    // SAFETY: waitpid with WNOHANG on this process's children.
    let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
    (pid >= 0).then_some(pid)
}

impl Drop for Processes {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(self.dir.path()).unwrap().flatten() {
            if entry.path().extension().is_none_or(|e| e != "pid") {
                continue;
            }
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            let Some(pid) = text.trim().parse::<i32>().ok().filter(|pid| *pid > 1) else {
                continue;
            };
            // SAFETY: SIGKILL to a running child of this process, or to one
            // whose command line says that this test started it.
            unsafe {
                let child = libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) == 0;
                if child || is_ours(pid) {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        for child in &mut self.started {
            let _ = child.kill();
            let _ = child.wait();
        }
        // A killed process can take a while to exit, longer than koto waits for
        // it. Then it's still a child here, and the next command would run
        // beside a process that was there before.
        let deadline = Instant::now() + Duration::from_secs(20);
        while exited_child().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn a_command_past_its_limit_returns_in_time_with_its_output() {
    let p = Processes::new();
    let out = p.run("echo before; echo oops >&2; sh $STAY main", 2000);
    assert_eq!(out.failure_kind, Some(FailureKind::TimedOut), "{out:?}");
    assert_eq!(out.exit_code, -1);
    assert_eq!(out.stdout.as_str(), "before\n");
    assert_eq!(
        out.stderr.as_str(),
        "oops\ncommand timed out after 2000 ms",
        "the note names the limit"
    );
    assert!(out.stderr_ends_with_note && !out.truncated, "{out:?}");
}

#[test]
fn the_group_is_gone_and_the_note_says_nothing_is_left() {
    let p = Processes::new();
    let out = p.run(
        "sh $STAY background & (trap '' TERM; exec sh $STAY deaf) & sh $STAY main",
        2000,
    );
    assert_eq!(p.alive(&["background", "deaf", "main"]), [""; 0]);
    assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
}

#[test]
fn a_command_that_is_asked_to_end_can_remove_its_lock_file() {
    // It takes 35 ms: longer than a SIGKILL sent right after SIGTERM takes to
    // arrive, and shorter than the 50 ms koto gives. perl starts no program for
    // it, which could take a slow machine longer than that. A busy machine can
    // still miss the 50 ms, so there are five tries. A second SIGTERM would say
    // `asked` again. Now and then a run can miss a SIGKILL sent at once, likely,
    // though not proven, when koto's reading of `/proc` before it is slow.
    let removed = (0..5).any(|_| {
        let p = Processes::new();
        let out = p.run(
            "exec perl -e '$SIG{TERM} = sub { select undef, undef, undef, 0.035; \
             unlink \"lock\"; syswrite STDOUT, \"asked\\n\" }; open F, \">lock\"; \
             system \"sh\", $ENV{STAY}, \"main\"; sleep 1 for 1 .. 20'",
            2000,
        );
        assert_eq!(p.alive(&["main"]), [""; 0]);
        let asked = out.stdout.as_str();
        assert!(
            ["", "asked\n"].contains(&asked),
            "SIGTERM arrives once: {asked}"
        );
        asked == "asked\n" && !p.dir.path().join("lock").exists()
    });
    assert!(removed);
}

#[test]
fn a_process_that_keeps_the_output_open_uses_up_the_limit() {
    let p = Processes::new();
    let out = p.run("$AWAY sh $STAY holder & echo said", 2000);
    assert_eq!(out.failure_kind, Some(FailureKind::TimedOut), "{out:?}");
    assert_eq!(out.stdout.as_str(), "said\n");
    assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
    // It left the group, so on macOS it lives on and holds both streams.
    let lives_on = !cfg!(target_os = "linux");
    assert_eq!(p.alive(&["holder"]).len(), usize::from(lives_on));
    assert_eq!(out.stdout_truncated, lives_on);
    assert_eq!(out.stderr_truncated, lives_on);
}

#[test]
fn a_background_process_outlives_a_command_that_ends_in_time() {
    let p = Processes::new();
    let command = format!(
        "{AWAIT} sh $STAY background > /dev/null 2>&1 & (sleep 0.05 > /dev/null 2>&1 &); \
         await background.pid; sleep 0.2; echo done"
    );
    let out = p.run(&command, 15_000);
    assert_eq!((out.exit_code, out.failure_kind), (0, None), "{out:?}");
    assert_eq!(out.stdout.as_str(), "done\n");
    assert_eq!(p.alive(&["background"]), ["background"]);
    // It is a child of this process now, and the one that ended was reaped.
    #[cfg(target_os = "linux")]
    assert_eq!(exited_child(), Some(0));
}

#[test]
fn a_command_that_ends_in_time_gives_what_the_unlimited_one_gives() {
    let p = Processes::new();
    let env = CommandEnv::cleared(Processes::vars(), Redactor::empty());
    let too_much = "head -c 100000 /dev/zero | tr '\\0' a; echo end >&2";
    let missing = Path::new("/nonexistent-dir-for-this-test");
    for (command, dir, kind) in [
        ("echo out; echo err >&2", p.dir.path(), None),
        (
            "echo out; exit 3",
            p.dir.path(),
            Some(FailureKind::NonzeroExit),
        ),
        (too_much, p.dir.path(), None),
        ("echo out", missing, Some(FailureKind::SpawnFailed)),
    ] {
        let expected = run_shell_command(command, dir, 20, &env);
        let mut out = run_shell_command_within(command, dir, Duration::from_secs(20), &env);
        assert_eq!(out.failure_kind, kind, "{command}");
        out.duration_ms = expected.duration_ms;
        assert_eq!(out, expected, "{command}");
    }
}

/// A stable criterion's command keeps the gate's own limit, 30 seconds here.
#[test]
fn a_stable_check_whose_command_takes_three_seconds_is_graded() {
    use decider_session::*;
    let _p = Processes::new();
    let check = check_state("review", ("", ""), &criterion("reasons", Some("stable")))
        .replace("cat slice.txt", "sleep 3; cat slice.txt");
    let h = Harness::new(&template("review", &check, &["review"]));
    write_slice(&h);
    h.init();
    h.stub
        .push(answers(serde_json::json!({"reasons": graded("pass")})));

    let started = Instant::now();
    let mut koto = h.koto_setting("stable");
    let out = koto.args(["next", WF, "--no-cleanup"]).output().unwrap();

    assert!(out.status.success(), "{}", describe(&out));
    assert!(started.elapsed() >= Duration::from_secs(3));
    assert_eq!(h.stub.request_count(), 1);
    assert_eq!(state(&json_out(&out)), "finished");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::process::Stdio;

    /// A server with one child from the start, and another once the file
    /// `later` is there.
    const SERVER: &str = "echo $$ > server.pid; sh $STAY early & await later; sh $STAY late & wait";

    impl Processes {
        /// Start `script` below this process, before any limited command.
        /// `sh -c "$SERVER" $LIFE` in it runs [`SERVER`]. The last argument
        /// only marks the shell's command line as this test's.
        fn start(&mut self, script: &str) {
            let child = Command::new("sh")
                .args(["-c", &format!("{AWAIT}{script}"), &Self::life()])
                .envs(Self::vars())
                .env("SERVER", format!("{AWAIT}{SERVER}"))
                .env("LIFE", Self::life())
                .current_dir(self.dir.path())
                .stdout(Stdio::null())
                .spawn();
            self.started.push(child.unwrap());
        }
    }

    fn subreaper() -> i32 {
        let mut value = 0;
        // SAFETY: prctl writes this process's setting to `value`.
        unsafe { libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut value) };
        value
    }

    fn set_subreaper(value: i32) {
        // SAFETY: prctl with PR_SET_CHILD_SUBREAPER only changes this process.
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, value, 0, 0, 0) };
    }

    #[test]
    fn nothing_the_command_started_is_left() {
        let p = Processes::new();
        let out = p.run(
            "sh $STAY background & sh -c 'sh $STAY grandchild & wait' & \
             ($AWAY sh $STAY left &); (trap '' TERM; exec sh $STAY deaf) & \
             (trap '' TERM; $AWAY sh $STAY deaf_and_left &); sh $STAY main",
            2000,
        );
        let names = [
            "background",
            "grandchild",
            "left",
            "deaf",
            "deaf_and_left",
            "main",
        ];
        assert_eq!(p.alive(&names), [""; 0], "still running");
        assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
        assert_eq!(exited_child(), None, "every child was reaped");
    }

    #[test]
    fn a_server_that_was_there_before_is_left_alone() {
        let mut p = Processes::new();
        p.start(SERVER);
        p.pid("early");
        // `orphan` has lost its parent at once, and `left` its own after koto
        // has seen it below the command.
        let out = p.run(
            "touch later; (sh $STAY orphan &); ($AWAY sh $STAY left & sleep 1); sh $STAY main",
            2000,
        );
        assert_eq!(
            p.alive(&["server", "early", "late"]),
            ["server", "early", "late"]
        );
        assert_eq!(p.alive(&["orphan", "left", "main"]), [""; 0]);
        assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
        assert_eq!(exited_child(), Some(0), "nothing waits to be reaped");
    }

    /// The parent leaves the group and loses its own parent before koto sees
    /// it, so it's left alone and can outlive the limit. Its child is still in
    /// the group. There are three, since a look that comes early enough to see
    /// such a parent ends it, and then its child doesn't show anything.
    #[test]
    fn a_group_member_below_a_process_left_alone_is_gone() {
        let mut p = Processes::new();
        p.start(SERVER);
        p.pid("early");
        let out = p.run(
            "for i in 1 2 3; do ( ( (trap '' TERM; exec sh $STAY deaf$i) & \
             exec $AWAY sh $STAY away$i ) & ); done; sh $STAY main",
            2000,
        );
        assert_eq!(p.alive(&["deaf1", "deaf2", "deaf3", "main"]), [""; 0]);
        assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
    }

    /// Ignores SIGTERM and goes on from process to process, each in a session
    /// of its own, while the file `chain` is there, for ten seconds at most.
    const CHAIN: &str = "exec perl -MPOSIX -e '$SIG{TERM} = \"IGNORE\"; $end = time + 10; \
         while (-e \"chain\" && time < $end) { exit if fork; setsid; \
         select(undef, undef, undef, 0.001) }'";

    /// Each process has exited before a reading of `/proc` that lists it gets to
    /// it, so koto can't end this command. It has to say so.
    #[test]
    fn a_command_that_outruns_koto_returns_in_time_and_the_note_says_so() {
        let p = Processes::new();
        let chain = p.dir.path().join("chain");
        std::fs::write(&chain, "").unwrap();
        let out = p.run(CHAIN, 2000);
        std::fs::remove_file(&chain).unwrap();
        let note = "command timed out after 2000 ms; \
                    some of its processes were still present after the kill";
        assert_eq!(out.stderr.as_str(), note);
    }

    /// `/proc` shows such a process as one that has exited. It left the group,
    /// so nothing but its own pid reaches it. Its command line is empty.
    #[test]
    fn a_process_whose_first_thread_has_exited_is_gone() {
        let p = Processes::new();
        let command = r#"$AWAY perl -Mthreads -MConfig -e 'defined($c = fork) or die;
            exec "sh", $ENV{STAY}, "child" unless $c; async { sleep 30 };
            open F, ">thread.new"; print F $$; close F; rename "thread.new", "thread.pid";
            syscall($Config{archname} =~ /x86_64/ ? 60 : 93, 0)' > /dev/null 2>&1 &
            while :; do sleep 0.1; [ -s thread.pid ] || continue
            set -- $(cut -d' ' -f3,20,22 /proc/$(cat thread.pid)/stat)
            [ $1 != Z ] || { echo $*; exec sh $STAY main; }; done"#;
        let out = p.run(command, 2000);
        let start = out.stdout.as_str().trim().strip_prefix("Z 2 ").unwrap();
        let stat = format!("/proc/{}/stat", p.pid("thread"));
        let stat = std::fs::read_to_string(stat).unwrap_or_default();
        assert_ne!(stat.split(' ').nth(21), Some(start), "still running");
        assert_eq!(p.alive(&["child"]), [""; 0]);
    }

    /// The starting script exits while the command runs, so koto adopts the
    /// server. In the second case it starts the server only then.
    #[test]
    fn a_server_koto_adopts_while_the_command_runs_is_left_alone() {
        for script in [
            "sh -c \"$SERVER\" $LIFE & await go; exit 7",
            "await go; sh -c \"$SERVER\" $LIFE & sleep 0.2; exit 7",
        ] {
            let mut p = Processes::new();
            p.start(script);
            if script.starts_with("sh") {
                p.pid("early");
            }
            let out = p.run("touch go; sleep 0.5; touch later; sh $STAY main", 2500);
            let servers = ["server", "early", "late"];
            assert_eq!(p.alive(&servers), servers, "{script}");
            assert_eq!(p.alive(&["main"]), [""; 0], "{script}");
            assert_eq!(out.stderr.as_str(), "command timed out after 2500 ms");
            let status = p.started[0].wait().unwrap();
            assert_eq!(status.code(), Some(7), "its status is still its owner's");
        }
    }

    #[test]
    fn a_child_that_exited_before_the_command_keeps_its_status() {
        let mut p = Processes::new();
        p.start("exit 5");
        std::thread::sleep(Duration::from_millis(200));
        p.run("sh $STAY main", 300);
        assert_eq!(p.started[0].wait().unwrap().code(), Some(5));
    }

    /// koto doesn't end the server, so the stream it took from the command
    /// never closes.
    #[test]
    fn a_stream_held_by_a_process_left_alone_is_marked() {
        let mut p = Processes::new();
        p.start(
            "await main.pid; exec 3> /proc/$(cat main.pid)/fd/1; touch held; \
             exec sh $STAY holder",
        );
        let out = p.run("echo said; sh $STAY main", 2000);
        assert_eq!(p.alive(&["holder"]), ["holder"]);
        assert!(p.dir.path().join("held").exists());
        assert_eq!(out.stdout.as_str(), "said\n");
        assert!(out.stdout_truncated && !out.stderr_truncated, "{out:?}");
        assert_eq!(out.stderr.as_str(), "command timed out after 2000 ms");
    }

    #[test]
    fn the_subreaper_setting_is_what_it_was() {
        let p = Processes::new();
        let env = CommandEnv::cleared(Processes::vars(), Redactor::empty());
        let missing = Path::new("/nonexistent-dir-for-this-test");
        for before in [0, 1] {
            for (command, dir) in [
                ("true", p.dir.path()),
                ("sh $STAY main", p.dir.path()),
                ("true", missing),
            ] {
                set_subreaper(before);
                run_shell_command_within(command, dir, Duration::from_millis(300), &env);
                let after = subreaper();
                set_subreaper(0);
                assert_eq!(after, before, "after {command} in {}", dir.display());
            }
        }
    }
}
