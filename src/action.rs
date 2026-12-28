//! Shared shell command execution with process-group isolation, timeout,
//! and output capture. Used by both gate evaluation and default action
//! execution.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use wait_timeout::ChildExt;

use crate::redact::{redact_capture, RedactedText, Redactor};

pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Maximum number of bytes retained from each of stdout and stderr (64 KB).
///
/// The reader threads keep draining past this bound; stopping the read at
/// the bound would reintroduce the pipe-buffer deadlock for anything larger.
/// They retain the first `MAX_ACTION_OUTPUT_BYTES` plus, when the tick knows
/// credentials, enough lookahead to see a value that starts before the bound
/// whole (see [`Redactor::retention`]). The bound applies to gate commands
/// and action commands alike.
pub const MAX_ACTION_OUTPUT_BYTES: usize = 64 * 1024;

/// Size of the chunk each reader thread pulls from its pipe.
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Why a shell command did not succeed.
///
/// `exit_code: -1` used to mean spawn failure, timeout, or wait error, and
/// callers told them apart by searching stderr. This discriminator names the
/// outcome directly; `exit_code` keeps its previous values so evidence
/// written on the success path is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The command ran to completion and exited non-zero.
    NonzeroExit,
    /// The child process could not be spawned.
    SpawnFailed,
    /// The command did not finish within the timeout and its process group
    /// was killed.
    TimedOut,
    /// Waiting for the child failed, so no exit status was ever obtained.
    WaitFailed,
    /// A background run's runner is gone and left no result: it was killed,
    /// or its machine went down (DESIGN-host-resource-pools.md, "Reading a
    /// run"). There is no exit status.
    Lost,
}

impl FailureKind {
    /// Wire name for this kind, used in gate evidence and event payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::NonzeroExit => "nonzero_exit",
            FailureKind::SpawnFailed => "spawn_failed",
            FailureKind::TimedOut => "timed_out",
            FailureKind::WaitFailed => "wait_failed",
            FailureKind::Lost => "lost",
        }
    }
}

/// The shell every command runs under, by absolute path, so neither the
/// ticking shell's `PATH` nor a decoy `sh` on it can pick a different one.
pub const SHELL: &str = "/bin/sh";

/// How the last run of one gate or action ended, as the tick's notes need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutcome {
    Passed,
    /// `not_found` is true when the failure looks like a missing command.
    Failed {
        not_found: bool,
    },
}

/// The environment one tick's commands run with (DESIGN-koto-fixed-environment.md).
///
/// Built once per tick by the engine and passed to every gate and action, so
/// they can't disagree. It's never serialized, and its `Debug` form shows
/// variable names only: values can carry credentials.
///
/// It also keeps how each gate or action last ended on this tick, so the tick
/// can name a failure a stale record or a missing command explains without
/// changing the gate's evidence.
pub struct CommandEnv {
    vars: Vec<(String, String)>,
    inherit: bool,
    outcomes: Mutex<BTreeMap<String, CommandOutcome>>,
    /// The credentials this tick knows, replaced in every command's output.
    redactor: Redactor,
    /// The tick carried a `koto next --tick-env` or `--tick-path` override,
    /// applied to `vars` (`crate::engine::command_env::TickOverride`).
    overridden: bool,
    /// The output each recorded gate or action produced, so a test can see
    /// what a command gate captured: its evidence doesn't carry the streams.
    #[cfg(test)]
    outputs: Mutex<BTreeMap<String, CommandOutput>>,
}

impl CommandEnv {
    /// Exactly `vars`, in order, with nothing inherited from this process,
    /// and `redactor` replacing known credentials in the output of every
    /// command run under it.
    ///
    /// A tick gets its environment from
    /// `crate::engine::command_env::for_tick`, which passes the tick's known
    /// set; the redactor is required here so no environment can be built
    /// without choosing one.
    pub fn cleared(vars: Vec<(String, String)>, redactor: Redactor) -> Self {
        Self {
            vars,
            inherit: false,
            outcomes: Mutex::new(BTreeMap::new()),
            redactor,
            overridden: false,
            #[cfg(test)]
            outputs: Mutex::new(BTreeMap::new()),
        }
    }

    /// The redactor for output captured under this environment.
    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    /// This process's environment with `vars` applied on top, for a session
    /// created with `--legacy-environment`, redacting output against
    /// `redactor` as [`CommandEnv::cleared`] does.
    pub fn inherited(vars: Vec<(String, String)>, redactor: Redactor) -> Self {
        Self {
            inherit: true,
            ..Self::cleared(vars, redactor)
        }
    }

    /// This process's environment unchanged, with no redaction: for callers
    /// outside a tick, which have no known set. A tick's commands never run
    /// under it; they use the environment
    /// `crate::engine::command_env::for_tick` builds.
    pub fn inherit() -> Self {
        Self::inherited(Vec::new(), Redactor::empty())
    }

    /// True when commands inherit this process's environment.
    pub fn inherits(&self) -> bool {
        self.inherit
    }

    /// The variables set on every command, in order. A background action's
    /// runner is handed these so its command gets the environment a tick's
    /// command gets (DESIGN-host-resource-pools.md, "The runner").
    pub fn vars(&self) -> &[(String, String)] {
        &self.vars
    }

    /// The value a command run under this environment sees for `name`.
    pub fn value_of(&self, name: &str) -> Option<String> {
        let set = self.vars.iter().rev().find(|(n, _)| n == name);
        match set {
            Some((_, value)) => Some(value.clone()),
            None if self.inherit => std::env::var(name).ok(),
            None => None,
        }
    }

    /// This environment with `extra` set on top, replacing any value it
    /// already sets for those names, and the same redaction: for one
    /// command that needs a variable the tick's others don't, such as a
    /// pooled action's nesting marker. Outcomes are still recorded on the
    /// tick's own environment.
    pub fn with_vars(&self, extra: Vec<(String, String)>) -> Self {
        let mut vars: Vec<(String, String)> = self
            .vars
            .iter()
            .filter(|(name, _)| !extra.iter().any(|(n, _)| n == name))
            .cloned()
            .collect();
        vars.extend(extra);
        Self {
            inherit: self.inherit,
            overridden: self.overridden,
            ..Self::cleared(vars, Redactor::new(self.redactor.entries()))
        }
    }

    /// This environment with a tick's override applied: `vars` as
    /// [`CommandEnv::with_vars`] sets them, marked so a command started under
    /// it can say it got an override. Built by
    /// `crate::engine::command_env::TickOverride::apply` only.
    pub fn with_tick_override(&self, vars: Vec<(String, String)>) -> Self {
        Self {
            overridden: true,
            ..self.with_vars(vars)
        }
    }

    /// True when a tick's `--tick-env` or `--tick-path` override is applied.
    pub fn overridden(&self) -> bool {
        self.overridden
    }

    /// The value set for `name`, if this value sets one.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Record how the gate or action named `label` ended.
    pub fn record(&self, label: &str, output: &CommandOutput) {
        let outcome = if output.failure_kind.is_none() {
            CommandOutcome::Passed
        } else {
            CommandOutcome::Failed {
                not_found: looks_not_found(output),
            }
        };
        if let Ok(mut map) = self.outcomes.lock() {
            map.insert(label.to_string(), outcome);
        }
        #[cfg(test)]
        if let Ok(mut map) = self.outputs.lock() {
            map.insert(label.to_string(), output.clone());
        }
    }

    /// The output last recorded under `label`, for tests.
    #[cfg(test)]
    pub(crate) fn recorded_output(&self, label: &str) -> Option<CommandOutput> {
        self.outputs.lock().ok()?.get(label).cloned()
    }

    /// Every gate or action whose last run on this tick failed, with whether
    /// the failure looks like a missing command.
    pub fn failures(&self) -> Vec<(String, bool)> {
        match self.outcomes.lock() {
            Ok(map) => map
                .iter()
                .filter_map(|(label, outcome)| match outcome {
                    CommandOutcome::Failed { not_found } => Some((label.clone(), *not_found)),
                    CommandOutcome::Passed => None,
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

impl std::fmt::Debug for CommandEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandEnv")
            .field(
                "names",
                &self
                    .vars
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("inherit", &self.inherit)
            .field("redactor", &self.redactor)
            .finish()
    }
}

/// True when a failed command looks like it couldn't find a program: exit
/// status 127, or the shell's own message on stderr (`<name>: not found` from
/// dash, `command not found` from bash). The message matters because a script
/// whose inner command is missing usually exits with its own status. A tool's
/// own "not found" text ("repository not found", "file not found") doesn't
/// match, because the note it would trigger recommends a new session.
pub fn looks_not_found(output: &CommandOutput) -> bool {
    output.failure_kind == Some(FailureKind::NonzeroExit)
        && (output.exit_code == 127
            || output.stderr.contains(": not found")
            || output.stderr.contains("command not found"))
}

/// Output captured from a shell command execution.
///
/// `stdout` and `stderr` have been through the tick's redactor: every known
/// credential in them is a `[REDACTED:<source>]` marker, and code outside
/// the runner can't reach the raw bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: RedactedText,
    pub stderr: RedactedText,
    /// `None` when the command exited zero; otherwise names why it failed.
    pub failure_kind: Option<FailureKind>,
    /// True when `stdout` may hold less than the command printed: it was
    /// cut at the bound, or a background run stopped waiting for the stream
    /// to end (see [`run_background_command`]).
    pub stdout_truncated: bool,
    /// The same for `stderr`.
    pub stderr_truncated: bool,
    /// `stdout_truncated || stderr_truncated`.
    pub truncated: bool,
    /// True when stderr's last line is a note koto wrote (a timeout, spawn,
    /// wait or polling note) rather than something the command printed.
    pub stderr_ends_with_note: bool,
    /// Wall-clock milliseconds from spawning the command to its exit or
    /// kill: the span the timeout covers.
    pub duration_ms: u64,
}

/// What a reader thread has read so far: the retained bytes, how many the
/// stream has carried in all, and whether it has ended.
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    total: usize,
    ended: bool,
}

/// Where a reader thread puts its capture. [`deliver`] empties it, and a
/// reader that finds it empty stops.
type CaptureSlot = Arc<Mutex<Option<Capture>>>;

/// A reader thread and the slot it fills.
struct Reader {
    thread: JoinHandle<()>,
    slot: CaptureSlot,
}

/// Lock a capture slot. A panic elsewhere never makes its bytes unreadable.
fn lock_slot(slot: &CaptureSlot) -> MutexGuard<'_, Option<Capture>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether any process can still write to a pipe. `read_end` is a copy of the
/// pipe's read end, closed on return.
///
/// The pipe itself answers, so neither how far a reader has got nor which
/// process holds the other end matters: without a writer it reports a hang-up
/// even while bytes in it are unread. When it can't be asked, because there is
/// no copy or `poll` failed, the answer is yes.
fn can_be_written_to(read_end: Option<OwnedFd>) -> bool {
    let Some(read_end) = read_end else {
        return true;
    };
    // Only the hang-up is read. POLLIN is asked for all the same: whether
    // every system reports a hang-up to a look that asks for nothing wasn't
    // tried.
    let mut look = libc::pollfd {
        fd: read_end.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd whose descriptor is open for the whole
        // call. A timeout of 0 returns at once.
        if unsafe { libc::poll(&mut look, 1, 0) } >= 0 {
            return look.revents & libc::POLLHUP == 0;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return true;
        }
    }
}

/// Read `reader` to end on a dedicated thread, retaining the first `retain`
/// bytes and counting every byte.
///
/// The thread keeps reading after `retain` is reached and discards the
/// excess, so the child never blocks writing into a full pipe. It ends when
/// the pipe closes, which happens when every process holding it has exited
/// or been killed, or at its next read once its capture has been delivered.
fn spawn_reader<R>(mut reader: R, retain: usize) -> Reader
where
    R: Read + Send + 'static,
{
    let slot: CaptureSlot = Arc::new(Mutex::new(Some(Capture::default())));
    let fill = Arc::clone(&slot);
    let thread = std::thread::spawn(move || {
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        loop {
            // The read blocks, so it happens outside the lock.
            let read = match reader.read(&mut chunk) {
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                read => read,
            };
            let mut slot = lock_slot(&fill);
            let Some(capture) = slot.as_mut() else {
                return;
            };
            match read {
                // Nothing more can be read after an error either, so it
                // counts as the end, and the stream isn't marked for it.
                Ok(0) | Err(_) => {
                    capture.ended = true;
                    return;
                }
                Ok(n) => {
                    capture.total = capture.total.saturating_add(n);
                    let room = retain.saturating_sub(capture.bytes.len());
                    capture.bytes.extend_from_slice(&chunk[..room.min(n)]);
                }
            }
        }
    });
    Reader { thread, slot }
}

/// Wait for a reader to reach the end of its stream, then deliver what it
/// kept.
fn join_reader(reader: Option<Reader>, killed: bool, redactor: &Redactor) -> (RedactedText, bool) {
    let Some(Reader { thread, slot }) = reader else {
        return (RedactedText::default(), false);
    };
    let _ = thread.join();
    deliver(&slot, killed, redactor)
}

/// Take what a reader has kept and redact it, returning the text and whether
/// it may be less than the stream carried. This is the one place raw capture
/// becomes text.
///
/// `killed` says that the stream may stop mid-value although it has ended:
/// koto ended the command, or another process could still write to the stream
/// when koto began to end the run. A stream that hasn't ended is redacted the
/// same way and is reported as cut. The bytes leave the slot, so the reader
/// can't add to them afterwards.
fn deliver(slot: &CaptureSlot, killed: bool, redactor: &Redactor) -> (RedactedText, bool) {
    let Some(capture) = lock_slot(slot).take() else {
        return (RedactedText::default(), false);
    };
    let cut_off = !capture.ended;
    let (text, truncated) = redact_capture(
        &capture.bytes,
        capture.total,
        killed || cut_off,
        MAX_ACTION_OUTPUT_BYTES,
        redactor,
    );
    (text, truncated || cut_off)
}

/// Append koto's `note` to captured stderr without losing what the command
/// wrote. The note is appended after redaction, so it is never searched.
fn append_note(mut stderr: RedactedText, note: String) -> RedactedText {
    if stderr.is_empty() {
        RedactedText::koto_note(note)
    } else {
        if !stderr.ends_with('\n') {
            stderr.push_koto_note("\n");
        }
        stderr.push_koto_note(&note);
        stderr
    }
}

/// How long a killed command's process group gets to be gone before koto
/// goes on without it.
const GROUP_EXIT_WAIT: Duration = Duration::from_secs(5);

/// Wait until no process is left in the process group `pgid`, killing
/// whatever is still there with SIGKILL on each look, for at most `limit`.
/// Returns whether the group was gone in time.
///
/// SIGKILL is delivered asynchronously: when `killpg` returns, a member can
/// still be running, and one that was mid-`fork` can leave a new child in the
/// group that the first signal never reached. koto writes the action's result
/// to the session log right after this, so a member still alive then could
/// append to the same log after koto has moved on (koto#419). Looking again,
/// and signalling again, until `killpg(pgid, 0)` reports no such group closes
/// that window. A zombie still counts as present until it is reaped, which
/// happens as soon as it is orphaned to init; the bound keeps a host that
/// never reaps from holding the tick.
pub(crate) fn wait_for_group_exit(pgid: i32, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        // SAFETY: signal 0 only checks that the group exists.
        if unsafe { libc::killpg(pgid, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        // The look above just saw the group. For this kill to reach someone
        // else's, its last member would have to exit and a new process
        // would have to lead a group under the same id in the microseconds
        // between the two calls, which takes the kernel's pids wrapping all
        // the way round.
        // SAFETY: SIGKILL to the group the command was started in.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Milliseconds since `started`, saturating.
pub fn elapsed_ms(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// `/bin/sh -c <command>` in `working_dir` with `env`'s environment, stdin
/// at end of file, both streams piped, in a process group of its own so the
/// whole group can be killed without touching the caller.
fn shell_command(command: &str, working_dir: &Path, env: &CommandEnv) -> Command {
    let mut cmd = Command::new(SHELL);
    if !env.inherit {
        cmd.env_clear();
    }
    cmd.envs(env.vars.iter().map(|(n, v)| (n, v)))
        .arg("-c")
        .arg(command)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // SAFETY: setpgid(0, 0) puts the child into its own process group so we
    // can kill the entire group on timeout without affecting the parent.
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    cmd
}

/// The output of a command that could not be spawned.
fn spawn_failure(e: &std::io::Error, started: std::time::Instant) -> CommandOutput {
    CommandOutput {
        exit_code: -1,
        stdout: RedactedText::default(),
        stderr: RedactedText::koto_note(format!("failed to spawn command: {}", e)),
        failure_kind: Some(FailureKind::SpawnFailed),
        stdout_truncated: false,
        stderr_truncated: false,
        truncated: false,
        stderr_ends_with_note: true,
        duration_ms: elapsed_ms(started),
    }
}

/// Run a shell command with process-group isolation, timeout, and output capture.
///
/// The command runs via `/bin/sh -c` in its own process group, with the
/// environment `env` describes and standard input at end of file. A missing
/// `/bin/sh` is reported as a spawn failure; there is no fallback to a `PATH`
/// search. If `timeout_secs` is 0,
/// a default of 30 seconds is used. On timeout the entire process group is
/// killed, and this returns only once the group is gone (or
/// [`GROUP_EXIT_WAIT`] has passed, which the note then says), so nothing
/// the command started is still running when the caller records its result.
///
/// Both pipes are drained on their own threads for the whole life of the
/// child, so a command emitting more than the kernel pipe buffer never
/// blocks on write. Output retained before a timeout kill is returned with
/// the timeout result rather than discarded.
pub fn run_shell_command(
    command: &str,
    working_dir: &Path,
    timeout_secs: u32,
    env: &CommandEnv,
) -> CommandOutput {
    // Send the session records queued so far before anything else, so what
    // led up to the command is out even if the command runs long. The
    // command's time limit is measured from the spawn below, after the
    // flush has returned, so no flush ever sits inside it. With nothing
    // queued, or no sink, this returns at once.
    crate::telemetry::flush();

    let timeout = if timeout_secs == 0 {
        Duration::from_secs(DEFAULT_TIMEOUT_SECS)
    } else {
        Duration::from_secs(u64::from(timeout_secs))
    };

    let mut cmd = shell_command(command, working_dir, env);
    let started = std::time::Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return spawn_failure(&e, started),
    };
    // What it writes, here or in the bucket, can't be seen from this
    // process, so the command that ran it answers as one that wrote.
    crate::session::store_context::note_command_started();

    // Start draining before waiting. A command that writes more than the
    // kernel pipe buffer blocks on write until someone reads, so waiting
    // first would deadlock until the timeout fired.
    let retain = env.redactor.retention(MAX_ACTION_OUTPUT_BYTES);
    let stdout_reader = child.stdout.take().map(|pipe| spawn_reader(pipe, retain));
    let stderr_reader = child.stderr.take().map(|pipe| spawn_reader(pipe, retain));

    let wait_result = child.wait_timeout(timeout);

    // Kill the group on any non-exit outcome. That closes the pipes, which
    // ends the readers, which lets the joins below return.
    let note = match &wait_result {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!(
            "command timed out after {} seconds",
            timeout.as_secs()
        )),
        Err(e) => Some(format!("error waiting for command: {}", e)),
    };
    let note = note.map(|note| {
        let pgid = child.id() as i32;
        // SAFETY: killpg sends SIGKILL to the process group we created.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
        // Reap the child so we don't leave a zombie.
        let _ = child.wait();
        if wait_for_group_exit(pgid, GROUP_EXIT_WAIT) {
            note
        } else {
            format!(
                "{note}; its process group was still present {} seconds after the kill",
                GROUP_EXIT_WAIT.as_secs()
            )
        }
    });
    let duration_ms = elapsed_ms(started);

    // Redact once, after both readers finish and before anything decodes,
    // cuts or reads the output. A killed process may have stopped mid-value.
    let killed = note.is_some();
    let (stdout, stdout_truncated) = join_reader(stdout_reader, killed, &env.redactor);
    let (stderr, stderr_truncated) = join_reader(stderr_reader, killed, &env.redactor);
    let truncated = stdout_truncated || stderr_truncated;

    match wait_result {
        Ok(Some(status)) => {
            let exit_code = status.code().unwrap_or(1);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                failure_kind: (exit_code != 0).then_some(FailureKind::NonzeroExit),
                stdout_truncated,
                stderr_truncated,
                truncated,
                stderr_ends_with_note: false,
                duration_ms,
            }
        }
        Ok(None) => CommandOutput {
            exit_code: -1,
            stdout,
            stderr: append_note(stderr, note.unwrap_or_default()),
            failure_kind: Some(FailureKind::TimedOut),
            stdout_truncated,
            stderr_truncated,
            truncated,
            stderr_ends_with_note: true,
            duration_ms,
        },
        Err(_) => CommandOutput {
            exit_code: -1,
            stdout,
            stderr: append_note(stderr, note.unwrap_or_default()),
            failure_kind: Some(FailureKind::WaitFailed),
            stdout_truncated,
            stderr_truncated,
            truncated,
            stderr_ends_with_note: true,
            duration_ms,
        },
    }
}

/// How often [`run_shell_command_within`] looks at its command, and the pause
/// between two looks while it ends one.
const LIMIT_POLL: Duration = Duration::from_millis(5);

/// The pause between two readings of `/proc` while a limited command runs.
const LIMIT_LOOK_EVERY: Duration = Duration::from_millis(20);

/// How long after SIGTERM a command past its limit gets SIGKILL.
const LIMIT_KILL_AFTER: Duration = Duration::from_millis(50);

/// How long ending a command past its limit may take, and how long koto then
/// waits at most for its output readers and for killed processes to be gone.
const LIMIT_END_WAIT: Duration = Duration::from_millis(100);

/// Kept free of the 200 ms after the limit, for what follows the last wait: a
/// sleep that ends late and the redaction of the output.
const LIMIT_SPARE: Duration = Duration::from_millis(20);

/// What limited commands past their limit left below koto: processes that had
/// not exited, or were not reaped, when koto stopped waiting. By pid and start
/// time, so that a pid used again is never taken for one of them. The next
/// limited command drops the entries whose process is gone. The others aren't
/// something that was there before it: it reaps them, and ends them with its
/// own when it runs past its limit too.
static LEFT_BEHIND: Mutex<Vec<(i32, u64)>> = Mutex::new(Vec::new());

/// Run `command` for at most `limit`. When the limit passes, end its process
/// group and, on Linux, every process started for it since, with SIGTERM and,
/// 50 ms later, SIGKILL. The aim is to return within 200 ms after the limit; on
/// a machine that is busy or runs very many processes it can take longer.
///
/// The limit has also passed when the command has exited and a process it left
/// still holds its output open: that is a [`FailureKind::TimedOut`] too. A
/// command that ends in time gives what [`run_shell_command`] gives, and a
/// background process it leaves runs on.
///
/// On Linux a command whose processes keep leaving its group, starting the next
/// one and exiting can be faster than koto. Then a process of it can run on, or
/// stay unreaped until koto ends. The note says that something was still
/// present, but only when nothing else was below koto before the command:
/// otherwise such a process can't be told from somebody else's.
///
/// A killed process can also take longer to exit than koto waits. The note says
/// so, and the next call takes care of it, see [`LEFT_BEHIND`].
///
/// On Linux koto is a child subreaper meanwhile, so a process that left the
/// group and lost its parent becomes koto's child and is found below it.
/// [`CommandProcesses`] says which processes count as the command's. On macOS
/// only the group is reached.
///
/// Unlike [`run_shell_command`] it doesn't send the queued session records
/// first, since that can take longer than the limit. Start no other process
/// from another thread meanwhile: it can be taken for the command's.
pub fn run_shell_command_within(
    command: &str,
    working_dir: &Path,
    limit: Duration,
    env: &CommandEnv,
) -> CommandOutput {
    // The limit counts from here, the first reading of `/proc` included;
    // `started` below is for the duration that is reported.
    let called = std::time::Instant::now();
    #[cfg(target_os = "linux")]
    let _adopting = Adopting::start();
    let mut left_behind = LEFT_BEHIND
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let others = read_processes().map(|all| others_below(&all, &mut left_behind));

    let mut cmd = shell_command(command, working_dir, env);
    let started = std::time::Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return spawn_failure(&e, started),
    };
    // As in `run_shell_command`: what it writes can't be seen from here.
    crate::session::store_context::note_command_started();

    // With nothing below koto at the start, whatever is there later is the
    // command's or was left behind by an earlier one, so nothing has to be
    // remembered while it runs.
    let mut processes = CommandProcesses {
        command: child.id() as i32,
        others,
        seen: left_behind.clone(),
    };
    let retain = env.redactor.retention(MAX_ACTION_OUTPUT_BYTES);
    let stdout_reader = child.stdout.take().map(|pipe| spawn_reader(pipe, retain));
    let stderr_reader = child.stderr.take().map(|pipe| spawn_reader(pipe, retain));
    let streams_ended = || {
        let mut readers = [&stdout_reader, &stderr_reader].into_iter().flatten();
        readers.all(|reader| reader.thread.is_finished())
    };

    let mut looked: Option<std::time::Instant> = None;
    let in_time = loop {
        match has_exited(processes.command) {
            Err(e) => break Err(e),
            Ok(true) if streams_ended() => break Ok(true),
            Ok(_) if called.elapsed() >= limit => break Ok(false),
            Ok(_) => {}
        }
        if others == Some(true) && looked.is_none_or(|at| at.elapsed() >= LIMIT_LOOK_EVERY) {
            processes.look();
            looked = Some(std::time::Instant::now());
        }
        std::thread::sleep(LIMIT_POLL.min(limit.saturating_sub(called.elapsed())));
    };
    let past = !matches!(in_time, Ok(true));
    if past {
        processes.end();
    }
    let duration_ms = elapsed_ms(started);
    // Remembers what to reap. For a command that ended in time with nothing
    // below koto before, it's the only reading there is. After the last signal
    // a new process, also one that has exited, tells that more can come, and
    // so may a reading that fails where the first one worked.
    let known = processes.seen.len();
    let failed = processes.read().is_none() && others.is_some();
    let more = past && (failed || processes.seen.len() > known);

    // Slow looks at `/proc` come out of this wait, not on top of it. It's for
    // the readers, and for what has just been killed to be gone.
    let returns_by = limit.saturating_add(2 * LIMIT_END_WAIT - LIMIT_SPARE);
    let drain = LIMIT_END_WAIT.min(returns_by.saturating_sub(called.elapsed()));
    let ended = std::time::Instant::now();
    while (!streams_ended() || (past && processes.running())) && ended.elapsed() < drain {
        std::thread::sleep(LIMIT_POLL.min(drain));
    }
    let some_left = more || (past && processes.running());

    // Nothing asks for the command's group by its id any more, so it may go.
    let status = child.try_wait();
    processes.reap();
    // What a command that ended in time leaves may live on, so it isn't added.
    if past {
        left_behind = processes.seen;
    }
    left_behind.retain(|id| Process::read(id.0).is_some_and(|p| p.id() == *id));
    *LEFT_BEHIND.lock().unwrap_or_else(PoisonError::into_inner) = left_behind;

    let (exit_code, failure_kind, note) = match in_time.and_then(|yes| Ok((yes, status?))) {
        Ok((true, Some(status))) => {
            let exit_code = status.code().unwrap_or(1);
            let kind = (exit_code != 0).then_some(FailureKind::NonzeroExit);
            (exit_code, kind, None)
        }
        Ok(_) => {
            let note = format!("command timed out after {} ms", limit.as_millis());
            (-1, Some(FailureKind::TimedOut), Some(note))
        }
        Err(e) => {
            let note = format!("error waiting for command: {e}");
            (-1, Some(FailureKind::WaitFailed), Some(note))
        }
    };
    let killed = note.is_some();
    // A reader that is still blocked is left behind without its capture.
    let take = |reader: Option<Reader>| match reader {
        Some(reader) => deliver(&reader.slot, killed, &env.redactor),
        None => (RedactedText::default(), false),
    };
    let (stdout, stdout_truncated) = take(stdout_reader);
    let (mut stderr, stderr_truncated) = take(stderr_reader);
    if let Some(mut note) = note {
        if some_left {
            note.push_str("; some of its processes were still present after the kill");
        }
        stderr = append_note(stderr, note);
    }
    CommandOutput {
        exit_code,
        stdout,
        stderr,
        failure_kind,
        stdout_truncated,
        stderr_truncated,
        truncated: stdout_truncated || stderr_truncated,
        stderr_ends_with_note: killed,
        duration_ms,
    }
}

/// Makes this process a child subreaper until it is dropped, then puts back
/// what was set before: koto goes on after the command, and a process that is
/// orphaned later isn't its business.
#[cfg(target_os = "linux")]
struct Adopting(libc::c_int);

#[cfg(target_os = "linux")]
impl Adopting {
    fn start() -> Self {
        let mut before: libc::c_int = 0;
        // SAFETY: prctl writes this process's setting to `before`.
        unsafe { libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut before) };
        Self::set(1);
        Self(before)
    }

    fn set(value: libc::c_int) {
        // SAFETY: prctl with PR_SET_CHILD_SUBREAPER only changes this process.
        unsafe {
            libc::prctl(
                libc::PR_SET_CHILD_SUBREAPER,
                value as libc::c_ulong,
                0,
                0,
                0,
            )
        };
    }
}

#[cfg(target_os = "linux")]
impl Drop for Adopting {
    fn drop(&mut self) {
        Self::set(self.0);
    }
}

/// Whether this process's child `pid` has exited, without reaping it: as long
/// as it isn't reaped, no other process or group can get its id.
fn has_exited(pid: i32) -> std::io::Result<bool> {
    // SAFETY: an all-zero siginfo_t is valid for waitid to fill.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: waitid on the one child, which WNOWAIT leaves waitable.
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid filled `info`, or left si_pid zero while the child runs.
    Ok(unsafe { info.si_pid() } == pid)
}

/// Which of the processes below koto belong to one limited command.
///
/// With nothing below koto before the command, everything there is the
/// command's. Otherwise these are, each with everything below it: what is in
/// the command's group, whoever its parent is, and a child of koto that is the
/// command or was seen to be the command's earlier. Any other child of koto is
/// left alone, and so is what is found only below it. Such a child
/// was there before, or is an orphan koto adopted that may come from one that
/// was, and an orphan of the command that was never seen as the command's can
/// outlive the limit that way. A process that was there before needs no list
/// of its own: it stays below such a child or, when its parent exits, becomes
/// one.
struct CommandProcesses {
    /// The command's pid, which is also its group's id.
    command: i32,
    /// Whether koto had other processes below it before the command, without
    /// those in [`LEFT_BEHIND`]. One that had exited but wasn't reaped counts:
    /// its status is its owner's. `None`
    /// where `/proc` can't be read: then only the group is looked at.
    others: Option<bool>,
    /// The command's processes that any look has found, and before them those
    /// that earlier commands left behind.
    seen: Vec<(i32, u64)>,
}

impl CommandProcesses {
    /// Read `/proc` and remember what is the command's now.
    fn read(&mut self) -> Option<Vec<Process>> {
        let others = self.others?;
        let me = std::process::id() as i32;
        let all = read_processes()?;
        let group = all.iter().filter(|p| p.pgid == self.command);
        // The command's pid counts for itself: it may have changed its group.
        let ours = below_this_process(&all, group.copied().collect(), |p| {
            !others || p.ppid != me || p.pid == self.command || self.seen.contains(&p.id())
        });
        for p in &ours {
            if !self.seen.contains(&p.id()) {
                self.seen.push(p.id());
            }
        }
        Some(ours)
    }

    /// Whether any of the command's processes runs, and the pids of those
    /// outside its group. One that has exited and only waits to be reaped
    /// doesn't count. When `/proc` could be read before and can't be now, one
    /// may run.
    fn look(&mut self) -> (bool, Vec<i32>) {
        let Some(mut ours) = self.read() else {
            return (self.others.is_some() || self.running(), Vec::new());
        };
        ours.retain(|p| !p.exited);
        let outside = ours.iter().filter(|p| p.pgid != self.command);
        (!ours.is_empty(), outside.map(|p| p.pid).collect())
    }

    /// Whether any process that a look has found still runs. It needs no new
    /// reading of all of `/proc`. The command itself must not be reaped yet.
    fn running(&self) -> bool {
        if self.others.is_none() {
            // Without `/proc` an exited process can't be told apart, but
            // macOS refuses a signal to a group that has no other.
            // SAFETY: signal 0 only checks that the group can be signalled.
            return unsafe { libc::killpg(self.command, 0) } == 0;
        }
        let now = |id: &(i32, u64)| Process::read(id.0).filter(|p| p.id() == *id);
        self.seen.iter().filter_map(now).any(|p| !p.exited)
    }

    /// End the command's processes: signal them until they are gone, for
    /// [`LIMIT_END_WAIT`] at most. Whether they are is for the caller to find
    /// out: [`Self::running`] tells it of those a look has found, and one more
    /// reading shows new ones. The command itself must not be reaped yet.
    ///
    /// SIGTERM goes out once, to what the first look found: a second one would
    /// hit the `rm` that a trap has just started. A process that appears later
    /// gets SIGKILL only, from [`LIMIT_KILL_AFTER`] on. The last look at
    /// [`LIMIT_END_WAIT`] sends SIGKILL, even when it's the first and nothing
    /// got SIGTERM.
    ///
    /// One reading of `/proc` isn't a snapshot, so only two looks in a row that
    /// find nothing count. A new process that has already exited is something: a
    /// chain in which each process starts the next and exits can be faster than
    /// a look, which then finds only what is left of it.
    fn end(&mut self) {
        // The first look comes before SIGTERM: a parent that ends on it would
        // leave an orphan nobody had seen.
        let started = std::time::Instant::now();
        let mut asked: Option<std::time::Instant> = None;
        let mut found_nothing = 0;
        loop {
            let known = self.seen.len();
            let (some_left, outside) = self.look();
            let new = self.seen.len() > known;
            let out_of_time = started.elapsed() >= LIMIT_END_WAIT;
            let signal = match asked {
                // The last look, which a slow `/proc` can make the first.
                _ if out_of_time => libc::SIGKILL,
                None => libc::SIGTERM,
                Some(at) if at.elapsed() >= LIMIT_KILL_AFTER => libc::SIGKILL,
                Some(_) => 0,
            };
            // SAFETY: a signal, or with 0 only a check, to processes just seen
            // that were started for the command, and to its group. The id is
            // the group's own as long as the command isn't reaped; only where
            // koto inherited an ignored SIGCHLD does the kernel reap it.
            unsafe {
                libc::killpg(self.command, signal);
                for pid in outside {
                    libc::kill(pid, signal);
                }
            }
            asked.get_or_insert_with(std::time::Instant::now);
            found_nothing = if some_left || new {
                0
            } else {
                found_nothing + 1
            };
            if found_nothing == 2 || out_of_time {
                return;
            }
            std::thread::sleep(LIMIT_POLL);
        }
    }

    /// Reap, by pid, the command's processes that koto adopted and that have
    /// exited. Any other child's status is left for its owner.
    fn reap(&self) {
        let me = std::process::id() as i32;
        for id in &self.seen {
            let now = Process::read(id.0);
            if now.is_some_and(|p| p.id() == *id && p.exited && p.ppid == me) {
                // SAFETY: waitpid with WNOHANG on one exited child.
                unsafe { libc::waitpid(id.0, std::ptr::null_mut(), libc::WNOHANG) };
            }
        }
    }
}

/// How long a background run's processes get between TERM and KILL
/// (DESIGN-host-resource-pools.md, "The runner").
pub const BACKGROUND_KILL_GRACE: Duration = Duration::from_secs(2);

/// How long the background runner waits for its output readers once every
/// process of the run has been signalled. A process that escaped every
/// signal (on macOS, one that left the command's group) can keep a pipe
/// open; the runner then delivers what was read so far, marked as truncated,
/// rather than waiting forever.
const BACKGROUND_READER_WAIT: Duration = Duration::from_secs(5);

/// How often the background runner looks at its command.
const BACKGROUND_POLL: Duration = Duration::from_millis(20);

/// Run a background action's command for the runner
/// (DESIGN-host-resource-pools.md, "The runner").
///
/// Like [`run_shell_command`], but it ends the whole run rather than only a
/// timed-out group. When the command exits, when `timeout_secs` passes, or
/// when `stop` becomes true (the runner's SIGTERM handler sets it), every
/// remaining process of the run gets TERM, then KILL after
/// [`BACKGROUND_KILL_GRACE`]: the command's process group and, on Linux,
/// every process that descends from this one. A runner that made itself a
/// child subreaper sees a descendant that left the group with `setsid` as
/// its own child once its parent exits, so the walk finds it too. Nothing
/// is signalled but that group and this process's own descendants. While
/// the command runs, each look at it also reaps the adopted children that
/// have exited (on Linux; see [`reap_adopted`]), so they don't stay zombies
/// until the run ends; [`reap_orphans`] takes the rest once the command's
/// status is read. Between them every exited child is reaped, so this is
/// only for a process whose one child of its own making is the command, as
/// the runner is.
///
/// When the command has exited and a process it left behind can still write to
/// stdout or stderr, ending that process may stop it mid-value. Whether one
/// can is asked before the first signal, and that stream is then redacted as a
/// killed command's is. The text is searched only once the stream has been
/// read to its end: a process that writes the rest of a value on TERM has the
/// whole value masked, and one that writes something else there leaves the
/// start readable. The stream isn't marked as truncated for this, since a mark
/// would refuse the capture of every action that leaves such a process behind.
///
/// A process that escaped all of that may still hold the command's stdout or
/// stderr open. The run waits [`BACKGROUND_READER_WAIT`] for both streams to
/// end, then delivers what was read from one that hasn't and sets its
/// `stdout_truncated` or `stderr_truncated`.
///
/// A stopped command reports [`FailureKind::WaitFailed`] with a note: no
/// tick delivers that result, since the stop is `koto cancel`'s or a
/// re-entry's, and they record the run as cancelled themselves.
pub fn run_background_command(
    command: &str,
    working_dir: &Path,
    timeout_secs: u32,
    env: &CommandEnv,
    stop: &std::sync::atomic::AtomicBool,
) -> CommandOutput {
    use std::sync::atomic::Ordering;

    let timeout = Duration::from_secs(u64::from(timeout_secs.max(1)));
    let mut cmd = shell_command(command, working_dir, env);
    let started = std::time::Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return spawn_failure(&e, started),
    };
    let pgid = child.id() as i32;
    let retain = env.redactor.retention(MAX_ACTION_OUTPUT_BYTES);
    // The readers own the pipes, so the look below needs copies of its own.
    let stdout_copy = child
        .stdout
        .as_ref()
        .and_then(|pipe| pipe.as_fd().try_clone_to_owned().ok());
    let stderr_copy = child
        .stderr
        .as_ref()
        .and_then(|pipe| pipe.as_fd().try_clone_to_owned().ok());
    let stdout_reader = child.stdout.take().map(|pipe| spawn_reader(pipe, retain));
    let stderr_reader = child.stderr.take().map(|pipe| spawn_reader(pipe, retain));

    enum End {
        Exited(std::process::ExitStatus),
        TimedOut,
        Stopped,
        WaitFailed(String),
    }
    let deadline = started + timeout;
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break End::Exited(status),
            Ok(None) => {}
            Err(e) => break End::WaitFailed(e.to_string()),
        }
        // A descendant adopted as a subreaper's child stays a zombie, and
        // counts against a cgroup `pids` limit, until it is waited for.
        reap_adopted(pgid);
        if stop.load(Ordering::SeqCst) {
            break End::Stopped;
        }
        if std::time::Instant::now() >= deadline {
            break End::TimedOut;
        }
        std::thread::sleep(BACKGROUND_POLL);
    };
    let reaped = matches!(end, End::Exited(_));
    // Asked before the first signal: afterwards a process koto ended no longer
    // shows.
    let stdout_held = can_be_written_to(stdout_copy);
    let stderr_held = can_be_written_to(stderr_copy);
    let gone = end_run(pgid, &mut child, reaped);
    let duration_ms = elapsed_ms(started);

    let note = match &end {
        End::Exited(_) => None,
        End::TimedOut => Some(format!(
            "command timed out after {} seconds",
            timeout.as_secs()
        )),
        End::Stopped => Some("the background run was stopped before its command ended".to_string()),
        End::WaitFailed(e) => Some(format!("error waiting for command: {}", e)),
    };
    let note = note.map(|note| {
        if gone {
            note
        } else {
            format!("{note}; some of its processes were still present after the kill")
        }
    });

    let killed = note.is_some();
    let reader_deadline = std::time::Instant::now() + BACKGROUND_READER_WAIT;
    let bounded = |reader: Option<Reader>, held: bool| {
        let Some(Reader { thread, slot }) = reader else {
            return (RedactedText::default(), false);
        };
        while !thread.is_finished() && std::time::Instant::now() < reader_deadline {
            std::thread::sleep(BACKGROUND_POLL);
        }
        // A reader still blocked is left behind without its capture: the
        // runner exits after writing its result, which ends the thread.
        deliver(&slot, killed || held, &env.redactor)
    };
    let (stdout, stdout_truncated) = bounded(stdout_reader, stdout_held);
    let (stderr, stderr_truncated) = bounded(stderr_reader, stderr_held);
    let truncated = stdout_truncated || stderr_truncated;

    match end {
        End::Exited(status) => {
            let exit_code = status.code().unwrap_or(1);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                failure_kind: (exit_code != 0).then_some(FailureKind::NonzeroExit),
                stdout_truncated,
                stderr_truncated,
                truncated,
                stderr_ends_with_note: false,
                duration_ms,
            }
        }
        End::TimedOut | End::Stopped | End::WaitFailed(_) => CommandOutput {
            exit_code: -1,
            stdout,
            stderr: append_note(stderr, note.unwrap_or_default()),
            failure_kind: Some(if matches!(end, End::TimedOut) {
                FailureKind::TimedOut
            } else {
                FailureKind::WaitFailed
            }),
            stdout_truncated,
            stderr_truncated,
            truncated,
            stderr_ends_with_note: true,
            duration_ms,
        },
    }
}

/// End every process of a background run: TERM to the command's group and
/// to this process's descendants, KILL to whatever is left after
/// [`BACKGROUND_KILL_GRACE`], reaping as it goes. `reaped` says whether the
/// command itself has already been waited for. Returns whether nothing of
/// the run was left when it stopped looking.
fn end_run(pgid: i32, child: &mut std::process::Child, mut reaped: bool) -> bool {
    let signal_all = |sig: i32| {
        // SAFETY: a signal to the group the command was started in.
        unsafe {
            libc::killpg(pgid, sig);
        }
        for pid in descendants() {
            // SAFETY: a signal to a process that descends from this one.
            unsafe {
                libc::kill(pid, sig);
            }
        }
    };
    let mut settled = |reaped: &mut bool| -> bool {
        if !*reaped {
            if let Ok(Some(_)) = child.try_wait() {
                *reaped = true;
            }
        }
        if *reaped {
            reap_orphans();
        }
        *reaped && !group_present(pgid) && descendants().is_empty()
    };

    signal_all(libc::SIGTERM);
    let grace = std::time::Instant::now() + BACKGROUND_KILL_GRACE;
    while std::time::Instant::now() < grace {
        if settled(&mut reaped) {
            return true;
        }
        std::thread::sleep(BACKGROUND_POLL);
    }
    signal_all(libc::SIGKILL);
    let limit = std::time::Instant::now() + GROUP_EXIT_WAIT;
    loop {
        if settled(&mut reaped) {
            return true;
        }
        if std::time::Instant::now() >= limit {
            return false;
        }
        // Something forked between the looks: it gets the KILL too.
        signal_all(libc::SIGKILL);
        std::thread::sleep(BACKGROUND_POLL);
    }
}

/// Whether any process is left in the process group `pgid`, a zombie
/// included.
fn group_present(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks that the group exists.
    let r = unsafe { libc::killpg(pgid, 0) };
    !(r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}

/// Reap every child that has exited. Called only once the command spawned
/// through a `Child` has been waited for, so no handle loses its status.
fn reap_orphans() {
    loop {
        let mut status = 0;
        // SAFETY: waitpid with WNOHANG on any child of this process.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            return;
        }
    }
}

/// Reap every exited child of this process except `command`, the pid of the
/// command spawned through a `Child`, whose status stays for its own wait.
///
/// While the command runs, the background runner's only child of its own
/// making is the command; any other child is a descendant it adopted as a
/// child subreaper. Each is found with `waitid(WNOWAIT)`, which reports an
/// exited child without reaping it, and only a pid other than `command` is
/// then reaped. Once the command itself has exited this stops at it, and
/// the zombies behind it are left to [`reap_orphans`] after the command's
/// status is read. Linux only: elsewhere the runner is no subreaper, so it
/// adopts nothing.
fn reap_adopted(command: i32) {
    #[cfg(target_os = "linux")]
    loop {
        // SAFETY: an all-zero siginfo_t is valid for waitid to fill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid on any child of this process; WNOWAIT leaves the
        // child waitable, so nothing is reaped here.
        let r = unsafe {
            libc::waitid(
                libc::P_ALL,
                0,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if r != 0 {
            return;
        }
        // SAFETY: waitid filled `info` for a child state change, or left
        // si_pid zero when no child has exited.
        let pid = unsafe { info.si_pid() };
        if pid <= 0 || pid == command {
            return;
        }
        let mut status = 0;
        // SAFETY: waitpid on the one exited child waitid just named, which
        // is not the command.
        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } <= 0 {
            return;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// One process as `/proc/<pid>/stat` shows it.
#[derive(Clone, Copy)]
struct Process {
    pid: i32,
    ppid: i32,
    pgid: i32,
    /// When it started, in clock ticks since boot. A pid can be used again,
    /// but not with the same start time.
    start: u64,
    /// It has exited, with all its threads, and waits to be reaped. One whose
    /// first thread has exited while another runs shows the same state.
    exited: bool,
}

impl Process {
    fn id(&self) -> (i32, u64) {
        (self.pid, self.start)
    }

    fn read(pid: i32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // `pid (comm) state ppid pgrp ...`: comm may hold spaces and
        // parentheses, so the fields are read after the last `)`. The number
        // of threads is field 20, the eighteenth from there, and the start time
        // field 22.
        let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
        let threads: u32 = fields.get(17)?.parse().ok()?;
        Some(Self {
            pid,
            ppid: fields.get(1)?.parse().ok()?,
            pgid: fields.get(2)?.parse().ok()?,
            start: fields.get(19)?.parse().ok()?,
            exited: matches!(fields[0], "Z" | "X") && threads <= 1,
        })
    }
}

/// Every process of this machine, read one after the other, so not a
/// snapshot. `None` where there is no `/proc` (macOS) or it can't be listed.
fn read_processes() -> Option<Vec<Process>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let pids = std::fs::read_dir("/proc").ok()?.flatten();
    let pids = pids.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    Some(pids.filter_map(Process::read).collect())
}

/// The processes below this one by parent links, without any that `admit`
/// refuses and without what is found only below a refused one. The walk starts
/// from `found` too: those are in the result unasked, with what is below them.
fn below_this_process(
    all: &[Process],
    mut found: Vec<Process>,
    admit: impl Fn(&Process) -> bool,
) -> Vec<Process> {
    let me = std::process::id() as i32;
    let mut frontier: Vec<i32> = found.iter().map(|p| p.pid).collect();
    frontier.push(me);
    while let Some(parent) = frontier.pop() {
        for p in all.iter().filter(|p| p.ppid == parent && p.pid != me) {
            if !found.iter().any(|f| f.pid == p.pid) && admit(p) {
                found.push(*p);
                frontier.push(p.pid);
            }
        }
    }
    found
}

/// Whether anything is below this process that isn't in `left_behind`. Drops the
/// entries of `left_behind` that aren't below it any more, so what another
/// process has reaped or adopted, and every pid that is in use again.
fn others_below(all: &[Process], left_behind: &mut Vec<(i32, u64)>) -> bool {
    let below = below_this_process(all, Vec::new(), |_| true);
    left_behind.retain(|id| below.iter().any(|p| p.id() == *id));
    !below_this_process(all, Vec::new(), |p| !left_behind.contains(&p.id())).is_empty()
}

/// The live (not zombie) processes descending from this one, found in
/// `/proc` by parent links. Empty where there is no `/proc` (macOS), where
/// the runner relies on the command's process group alone.
pub fn descendants() -> Vec<i32> {
    let mut all = read_processes().unwrap_or_default();
    all.retain(|p| !p.exited);
    let below = below_this_process(&all, Vec::new(), |_| true);
    below.iter().map(|p| p.pid).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_pipe_without_a_writer_cannot_be_written_to_even_with_bytes_unread() {
        use std::io::Write;
        for text in ["", "unread"] {
            let (read_end, mut write_end) = std::io::pipe().unwrap();
            write_end.write_all(text.as_bytes()).unwrap();
            drop(write_end);
            assert!(!can_be_written_to(Some(read_end.into())), "{text:?}");
        }
    }

    #[test]
    fn a_pipe_with_a_writer_can_be_written_to() {
        use std::io::Write;
        for text in ["", "unread"] {
            let (read_end, mut write_end) = std::io::pipe().unwrap();
            write_end.write_all(text.as_bytes()).unwrap();
            assert!(can_be_written_to(Some(read_end.into())), "{text:?}");
            drop(write_end);
        }
    }

    #[test]
    fn a_pipe_that_cannot_be_asked_counts_as_one_that_can_be_written_to() {
        assert!(can_be_written_to(None));
    }

    #[test]
    fn captures_stdout() {
        let dir = tmp_dir();
        let out = run_shell_command("echo hello", dir.path(), 5, &CommandEnv::inherit());
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout.trim(), "hello");
        assert!(out.stderr.is_empty());
        assert_eq!(out.failure_kind, None);
        assert!(!out.truncated);
    }

    #[test]
    fn captures_stderr() {
        let dir = tmp_dir();
        let out = run_shell_command("echo oops >&2", dir.path(), 5, &CommandEnv::inherit());
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr.trim(), "oops");
        assert_eq!(out.failure_kind, None);
    }

    #[test]
    fn captures_exit_code() {
        let dir = tmp_dir();
        let out = run_shell_command("exit 42", dir.path(), 5, &CommandEnv::inherit());
        assert_eq!(out.exit_code, 42);
        assert_eq!(out.failure_kind, Some(FailureKind::NonzeroExit));
    }

    #[test]
    fn timeout_returns_negative_exit_code() {
        let dir = tmp_dir();
        let out = run_shell_command("sleep 60", dir.path(), 1, &CommandEnv::inherit());
        assert_eq!(out.exit_code, -1);
        assert!(out.stderr.contains("timed out"));
        assert_eq!(out.failure_kind, Some(FailureKind::TimedOut));
    }

    #[test]
    fn timeout_keeps_output_written_before_the_kill() {
        let dir = tmp_dir();
        let out = run_shell_command(
            "echo partial; echo noticed >&2; sleep 60",
            dir.path(),
            1,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.exit_code, -1);
        assert_eq!(out.failure_kind, Some(FailureKind::TimedOut));
        assert_eq!(out.stdout.trim(), "partial");
        assert!(out.stderr.contains("noticed"));
        assert!(out.stderr.contains("timed out"));
    }

    #[test]
    fn timeout_masks_the_head_of_a_value_before_the_closing_line_break() {
        let dir = tmp_dir();
        let env = CommandEnv::inherited(
            Vec::new(),
            Redactor::new([("API_KEY".to_string(), "made-up-value-0123".to_string())]),
        );
        let out = run_shell_command(
            "echo 'half made-up-value'; echo 'half made-up-value' >&2; sleep 60",
            dir.path(),
            1,
            &env,
        );
        assert_eq!(out.failure_kind, Some(FailureKind::TimedOut));
        assert_eq!(out.stdout.as_str(), "half [REDACTED:API_KEY]\n");
        assert!(
            out.stderr.starts_with("half [REDACTED:API_KEY]\n"),
            "{:?}",
            out.stderr
        );
    }

    /// koto#419: a timed-out command's background children are in its
    /// process group, and none of them is left running, or writing, once
    /// the runner returns. The command records its process group id, starts
    /// two writers in the background that append a line every few
    /// milliseconds (one through a nested subshell, a grandchild), and then
    /// outlives its timeout.
    #[test]
    fn timeout_leaves_nothing_from_the_group_running() {
        let dir = tmp_dir();
        // The command runs in a process group of its own, so a test killed
        // from outside can't stop it. Every loop in it checks this id and
        // ends once the test is gone. The background loops hold no output
        // pipe, so if the timeout ever leaves one running, the runner still
        // returns and the checks below fail.
        let env = CommandEnv::inherited(
            vec![("TEST_PID".to_string(), std::process::id().to_string())],
            Redactor::empty(),
        );
        let out = run_shell_command(
            "echo $$ > pgid; \
             ( while kill -0 \"$TEST_PID\"; do echo a >> appends; sleep 0.002; done ) \
               >/dev/null 2>&1 & \
             sh -c '( while kill -0 \"$TEST_PID\"; do echo b >> appends; sleep 0.002; done ) \
               & wait' >/dev/null 2>&1 & \
             n=0; while [ $n -lt 60 ] && kill -0 \"$TEST_PID\" 2>/dev/null; do \
               sleep 1; n=$((n+1)); done",
            dir.path(),
            1,
            &env,
        );
        assert_eq!(out.failure_kind, Some(FailureKind::TimedOut));
        assert!(
            out.stderr.ends_with("command timed out after 1 seconds"),
            "{}",
            out.stderr
        );

        let pgid: i32 = std::fs::read_to_string(dir.path().join("pgid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only asks whether the group exists.
        let ret = unsafe { libc::killpg(pgid, 0) };
        let errno = std::io::Error::last_os_error().raw_os_error();
        assert!(
            ret != 0 && errno == Some(libc::ESRCH),
            "the group must be gone when the runner returns (ret {ret}, errno {errno:?})"
        );

        let appends = dir.path().join("appends");
        let before = std::fs::read_to_string(&appends).unwrap();
        assert!(before.contains('a') && before.contains('b'), "{before:?}");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            std::fs::read_to_string(&appends).unwrap(),
            before,
            "nothing the command started may write after the runner returns"
        );
    }

    /// The wait reports a missing group as gone at once, and gives up at its
    /// bound on a group that stays. Here that is a child of this test in its
    /// own group: the wait's own SIGKILL kills it, but this test hasn't reaped
    /// it, so it stays in the group as a zombie until the `wait` below.
    #[test]
    fn group_exit_wait_reports_what_it_saw() {
        // No process group has this id on Linux or macOS.
        assert!(wait_for_group_exit(i32::MAX - 1, Duration::from_millis(50)));

        let mut cmd = Command::new(SHELL);
        cmd.args(["-c", "sleep 60"]);
        // SAFETY: setpgid(0, 0) in the child before exec, as the runner does.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        let mut sleeper = cmd.spawn().unwrap();
        let pgid = sleeper.id() as i32;
        assert!(!wait_for_group_exit(pgid, Duration::from_millis(100)));
        let _ = sleeper.wait();
        assert!(wait_for_group_exit(pgid, Duration::from_secs(5)));
    }

    #[test]
    fn spawn_failure_reports_spawn_failed() {
        let out = run_shell_command(
            "echo hi",
            Path::new("/nonexistent/dir/xyz_12345"),
            5,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.exit_code, -1);
        assert_eq!(out.failure_kind, Some(FailureKind::SpawnFailed));
        assert!(out.stderr.contains("failed to spawn command"));
        assert!(!out.truncated);
    }

    #[test]
    fn runs_in_working_dir() {
        let dir = tmp_dir();
        std::fs::write(dir.path().join("marker.txt"), "found").unwrap();
        let out = run_shell_command("cat marker.txt", dir.path(), 5, &CommandEnv::inherit());
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout.trim(), "found");
    }

    #[test]
    fn default_timeout_used_when_zero() {
        let dir = tmp_dir();
        let out = run_shell_command("exit 0", dir.path(), 0, &CommandEnv::inherit());
        assert_eq!(out.exit_code, 0);
    }

    #[test]
    fn output_above_the_pipe_buffer_does_not_deadlock() {
        let dir = tmp_dir();
        // Well above the ~64 KB kernel pipe buffer but at the retention
        // bound, so nothing is dropped: 1024 lines of 63 chars plus newline.
        let out = run_shell_command(
            "for i in $(seq 1 1024); do printf '%063d\\n' \"$i\"; done",
            dir.path(),
            10,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.failure_kind, None);
        assert_eq!(out.stdout.len(), MAX_ACTION_OUTPUT_BYTES);
        assert!(!out.truncated);
    }

    #[test]
    fn stdout_above_the_bound_is_truncated_and_flagged() {
        let dir = tmp_dir();
        let out = run_shell_command(
            "for i in $(seq 1 4096); do printf '%063d\\n' \"$i\"; done",
            dir.path(),
            10,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.exit_code, 0);
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), MAX_ACTION_OUTPUT_BYTES);
    }

    #[test]
    fn stderr_above_the_bound_is_truncated_and_flagged() {
        let dir = tmp_dir();
        let out = run_shell_command(
            "for i in $(seq 1 4096); do printf '%063d\\n' \"$i\" >&2; done",
            dir.path(),
            10,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.exit_code, 0);
        assert!(out.truncated);
        assert_eq!(out.stderr.len(), MAX_ACTION_OUTPUT_BYTES);
        assert!(out.stdout.is_empty());
    }

    #[test]
    fn a_cleared_environment_holds_only_what_it_sets() {
        let dir = tmp_dir();
        let env = CommandEnv::cleared(
            vec![
                ("PATH".to_string(), "/usr/bin:/bin".to_string()),
                ("KOTO_TEST_SET".to_string(), "yes".to_string()),
            ],
            Redactor::empty(),
        );
        // Names only: the child reports which of these it can see.
        let out = run_shell_command(
            "[ -n \"${PATH+x}\" ] && echo PATH; \
             [ -n \"${KOTO_TEST_SET+x}\" ] && echo KOTO_TEST_SET; \
             [ -n \"${HOME+x}\" ] && echo HOME; \
             [ -n \"${CARGO+x}\" ] && echo CARGO; true",
            dir.path(),
            5,
            &env,
        );
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        assert_eq!(out.stdout, "PATH\nKOTO_TEST_SET\n");
    }

    #[test]
    fn standard_input_is_at_end_of_file() {
        let dir = tmp_dir();
        let out = run_shell_command(
            "if read -r line; then echo got; else echo eof; fi",
            dir.path(),
            5,
            &CommandEnv::inherit(),
        );
        assert_eq!(out.stdout, "eof\n");
    }

    #[test]
    fn the_shell_is_found_without_a_path() {
        let dir = tmp_dir();
        let out = run_shell_command(
            "echo ran",
            dir.path(),
            5,
            &CommandEnv::cleared(vec![], Redactor::empty()),
        );
        assert_eq!(out.stdout, "ran\n");
    }

    #[test]
    fn not_found_is_exit_127_or_the_shell_message() {
        let dir = tmp_dir();
        let env = CommandEnv::cleared(
            vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
            Redactor::empty(),
        );
        let missing = run_shell_command("koto_no_such_command_xyz", dir.path(), 5, &env);
        assert!(looks_not_found(&missing), "{:?}", missing.exit_code);
        let wrapped = run_shell_command("koto_no_such_command_xyz; exit 3", dir.path(), 5, &env);
        assert_eq!(wrapped.exit_code, 3);
        assert!(looks_not_found(&wrapped));
        let plain = run_shell_command("exit 1", dir.path(), 5, &env);
        assert!(!looks_not_found(&plain));
        let tool_message = run_shell_command(
            "echo 'fatal: repository not found' >&2; exit 128",
            dir.path(),
            5,
            &env,
        );
        assert!(!looks_not_found(&tool_message));
    }

    #[test]
    fn outcomes_keep_the_last_run_of_each_label() {
        let dir = tmp_dir();
        let env = CommandEnv::cleared(
            vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
            Redactor::empty(),
        );
        env.record("g", &run_shell_command("exit 1", dir.path(), 5, &env));
        env.record(
            "h",
            &run_shell_command("koto_no_such_command_xyz", dir.path(), 5, &env),
        );
        assert_eq!(
            env.failures(),
            vec![("g".to_string(), false), ("h".to_string(), true)]
        );
        env.record("g", &run_shell_command("true", dir.path(), 5, &env));
        assert_eq!(env.failures(), vec![("h".to_string(), true)]);
    }

    #[test]
    fn debug_shows_names_and_never_values() {
        let env = CommandEnv::cleared(
            vec![("GH_TOKEN".to_string(), "marker-value".to_string())],
            Redactor::empty(),
        );
        let shown = format!("{:?}", env);
        assert!(shown.contains("GH_TOKEN"));
        assert!(!shown.contains("marker-value"));
    }

    #[test]
    fn failure_kind_wire_names() {
        assert_eq!(FailureKind::NonzeroExit.as_str(), "nonzero_exit");
        assert_eq!(FailureKind::SpawnFailed.as_str(), "spawn_failed");
        assert_eq!(FailureKind::TimedOut.as_str(), "timed_out");
        assert_eq!(FailureKind::WaitFailed.as_str(), "wait_failed");
    }

    /// A reader on one end of a socket, and the end that feeds it.
    fn fed_reader(retain: usize) -> (std::os::unix::net::UnixStream, Reader) {
        let (feed, read) = std::os::unix::net::UnixStream::pair().unwrap();
        (feed, spawn_reader(read, retain))
    }

    fn wait_until_read(reader: &Reader, total: usize) {
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        while lock_slot(&reader.slot).as_ref().unwrap().total < total {
            assert!(std::time::Instant::now() < limit, "the bytes never arrived");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_delivered_capture_is_out_of_the_readers_reach() {
        use std::io::Write;
        let redactor = Redactor::empty();
        let (mut feed, reader) = fed_reader(1024);
        feed.write_all(b"before").unwrap();
        wait_until_read(&reader, 6);

        let (text, truncated) = deliver(&reader.slot, false, &redactor);
        assert_eq!((text.as_str(), truncated), ("before", true));

        // The reader wakes for these bytes, finds nothing to add them to
        // and ends, though the stream is still open.
        feed.write_all(b" after").unwrap();
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        while !reader.thread.is_finished() {
            assert!(
                std::time::Instant::now() < limit,
                "the reader still has its slot and waits for more"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        reader.thread.join().unwrap();
        assert!(lock_slot(&reader.slot).is_none());
        assert_eq!(text.as_str(), "before");
    }

    #[test]
    fn a_stream_cut_off_inside_a_character_is_still_text() {
        use std::io::Write;
        let redactor = Redactor::new([("API_KEY".to_string(), "s3cr3t-value".to_string())]);
        let (mut feed, reader) = fed_reader(1024);
        feed.write_all("caf\u{e9}".as_bytes().split_last().unwrap().1)
            .unwrap();
        wait_until_read(&reader, 4);

        let (text, truncated) = deliver(&reader.slot, false, &redactor);
        assert_eq!((text.as_str(), truncated), ("caf", true));
    }

    #[test]
    fn a_stream_that_ended_is_not_marked() {
        use std::io::Write;
        let redactor = Redactor::empty();
        let (mut feed, reader) = fed_reader(1024);
        feed.write_all(b"whole").unwrap();
        drop(feed);

        let (text, truncated) = join_reader(Some(reader), false, &redactor);
        assert_eq!((text.as_str(), truncated), ("whole", false));
    }

    #[test]
    fn a_command_counts_as_a_write_once_it_started() {
        use crate::session::store_context::{forget_own_writes_for_test, wrote};
        let dir = tmp_dir();
        forget_own_writes_for_test();
        let none = Path::new("/nonexistent/dir/xyz_12345");
        run_shell_command("echo hi", none, 5, &CommandEnv::inherit());
        assert!(!wrote(dir.path()), "never started");
        run_shell_command("exit 1", dir.path(), 5, &CommandEnv::inherit());
        assert!(wrote(dir.path()));
    }

    /// Kills what a test in a process of its own still has below it.
    #[cfg(target_os = "linux")]
    struct EndsChildren;

    #[cfg(target_os = "linux")]
    impl Drop for EndsChildren {
        fn drop(&mut self) {
            for pid in descendants() {
                // SAFETY: SIGKILL to a process below this one, which runs
                // nothing but that test.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    /// `Some` in a process that runs the test `name` only. If not, starts
    /// one and expects it to pass. `run_shell_command_within` takes what is
    /// below its process for the command's, so the children of the tests that
    /// run beside this one would be ended or change the result.
    #[cfg(target_os = "linux")]
    fn alone(name: &str) -> Option<EndsChildren> {
        if std::env::var_os("ACTION_TEST_ALONE").is_some() {
            return Some(EndsChildren);
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("action::tests::{name}"), "--nocapture"])
            .env("ACTION_TEST_ALONE", "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        None
    }

    /// A child of this process and its entry in [`LEFT_BEHIND`]. It ends by
    /// itself after 20 seconds at most.
    #[cfg(target_os = "linux")]
    fn child(script: &str) -> (std::process::Child, (i32, u64)) {
        let child = Command::new("sh").args(["-c", script]).spawn().unwrap();
        let id = Process::read(child.id() as i32).unwrap().id();
        if script.starts_with("exit") {
            while !has_exited(id.0).unwrap() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        (child, id)
    }

    #[cfg(target_os = "linux")]
    fn within(command: &str, limit_ms: u64) -> Vec<(i32, u64)> {
        let limit = Duration::from_millis(limit_ms);
        run_shell_command_within(command, Path::new("/"), limit, &CommandEnv::inherit());
        LEFT_BEHIND.lock().unwrap().clone()
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn what_a_command_left_behind_is_the_next_ones_to_end() {
        let Some(_guard) = alone("what_a_command_left_behind_is_the_next_ones_to_end") else {
            return;
        };
        let there = |id: (i32, u64)| Process::read(id.0).is_some_and(|p| p.id() == id);
        // Only a zombie is below this process, so what leaves the command's
        // group is still known to be the command's.
        let (_zombie, zombie) = child("exit 0");
        assert_eq!(descendants(), [0; 0], "a zombie doesn't count");
        *LEFT_BEHIND.lock().unwrap() = vec![zombie];
        let left = within(
            "for i in 1 2 3; do (setsid sleep 19.5 &); done; sleep 20",
            1000,
        );
        assert_eq!(descendants(), [0; 0], "the three that left the group");
        assert!(!there(zombie) && left.is_empty(), "{left:?}");

        // Beside a server, a command that ends in time ends nothing, and what
        // it leaves isn't listed. One past its limit ends what is listed.
        let (mut server, server_id) = child("exec sleep 20");
        let (_late, late) = child("exec sleep 20");
        *LEFT_BEHIND.lock().unwrap() = vec![late];
        let left = within("sleep 20 > /dev/null 2>&1 &", 10_000);
        assert_eq!((left, descendants().len()), (vec![late], 3));
        let left = within("sleep 20", 500);
        assert!(!there(late) && left.is_empty(), "{left:?}");
        assert!(there(server_id) && server.try_wait().unwrap().is_none());
        assert_eq!(
            descendants().len(),
            2,
            "the server and the background process"
        );
    }

    /// The pid is in use again: the entry has another start time.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_pid_that_is_used_again_is_somebody_elses() {
        let Some(_guard) = alone("a_pid_that_is_used_again_is_somebody_elses") else {
            return;
        };
        let (mut server, (pid, start)) = child("exec sleep 20");
        let (mut ended, (ended_pid, ended_start)) = child("exit 5");
        let listed = vec![(pid, start - 1), (ended_pid, ended_start - 1)];
        let mut entries = listed.clone();
        assert!(others_below(&read_processes().unwrap(), &mut entries));
        assert!(entries.is_empty(), "{entries:?}");
        *LEFT_BEHIND.lock().unwrap() = listed;
        within("sleep 20", 500);
        assert!(server.try_wait().unwrap().is_none(), "it isn't signalled");
        assert_eq!(ended.wait().unwrap().code(), Some(5), "nor reaped");
    }
}
