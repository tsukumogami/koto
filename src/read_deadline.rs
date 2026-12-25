//! The overall deadline of a read-only decisions command (koto#846).
//!
//! `koto decisions list`, `show`, `open` and `content read` take
//! `--deadline-secs <n>`, 120 by default. Each bucket request already has a
//! timeout of its own, but a read makes many requests (the sync pull, the
//! locate lookup, one listing per session area), so nothing else bounds
//! the command as a whole: a bucket that answers slowly or not at all could
//! hold it for as long as every request's timeout and retry took.
//!
//! [`arm`] starts one watchdog thread when the command starts. If the
//! command hasn't [`settle`]d when the deadline passes, the watchdog prints
//! one JSON error on stdout (`code` `read_deadline`), where koto's other
//! refusals go, naming how many of the sessions the read asked the bucket
//! about went unanswered, and exits [`EXIT_READ_DEADLINE`] through
//! [`crate::exit::exit`].
//!
//! The command settles right before it prints its answer or a refusal of
//! its own. Settling and firing take the same lock, and the watchdog never
//! releases it, so exactly one of them speaks: a command that settled
//! prints and exits as usual, and one that tries to settle after the
//! watchdog fired waits there while the process exits 4. A caller never
//! sees the command's output together with exit 4: stdout holds the
//! answer or the refusal, never both.
//!
//! The progress counts come from the session listings
//! [`crate::decisions::standing`] makes. Counting is a no-op unless a
//! deadline is armed.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The deadline when the caller passes none: twice the longest timeout
/// koto gives a single bucket request (60 s), so one slow request that
/// still answers doesn't fail a read, while a read stuck on a bucket that
/// has stopped answering ends in two minutes.
pub const DEFAULT_DEADLINE_SECS: u64 = 120;

/// The exit code of a read that passed its deadline. 0 to 3 are taken (see
/// the exit code space in `src/cli/mod.rs`).
pub const EXIT_READ_DEADLINE: i32 = 4;

/// The `code` of the error a read past its deadline prints.
pub const CODE: &str = "read_deadline";

/// `--deadline-secs`, flattened into each read-only decisions command that
/// can reach the bucket.
#[derive(clap::Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct DeadlineArgs {
    /// Seconds the whole read may take, 120 when not passed. Past it the
    /// command prints only a `read_deadline` error naming the sessions the
    /// bucket didn't answer for, and exits 4. For `decisions open --person
    /// --at`, 27 or more also lengthens the limits of its tree read
    #[arg(
        long = "deadline-secs",
        value_name = "SECS",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub deadline_secs: Option<u64>,
}

impl DeadlineArgs {
    /// The deadline the command runs under.
    pub fn secs(&self) -> u64 {
        self.deadline_secs.unwrap_or(DEFAULT_DEADLINE_SECS)
    }

    /// What is left of the deadline the caller passed; `None` when it
    /// passed none.
    pub fn left(&self) -> Option<Duration> {
        let passed = Duration::from_secs(self.deadline_secs?);
        let gone = ARMED_AT.get().map_or(Duration::ZERO, Instant::elapsed);
        Some(passed.saturating_sub(gone))
    }
}

static ARMED: AtomicBool = AtomicBool::new(false);
static ARMED_AT: OnceLock<Instant> = OnceLock::new();
static ASKED: AtomicUsize = AtomicUsize::new(0);
static ANSWERED: AtomicUsize = AtomicUsize::new(0);
/// Taken by whichever of the command and the watchdog speaks first; `true`
/// once the command has settled.
static SETTLED: Mutex<bool> = Mutex::new(false);

/// Start the deadline of `command` (as `decisions show`), `secs` from now.
/// A second call does nothing: one process runs one command.
pub fn arm(command: &'static str, secs: u64) {
    if ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = ARMED_AT.set(Instant::now());
    // A watchdog that can't be started leaves the read unbounded, as it
    // was before the deadline existed; that is no reason to refuse it.
    let _ = std::thread::Builder::new()
        .name("read-deadline".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(secs));
            fire(command, secs);
        });
}

/// Mark the command as answered: the watchdog won't fire after this. Call
/// it right before printing the answer or a refusal. Does nothing when no
/// deadline is armed.
pub fn settle() {
    if !ARMED.load(Ordering::SeqCst) {
        return;
    }
    *SETTLED.lock().unwrap_or_else(PoisonError::into_inner) = true;
}

/// `n` session reads were sent to the bucket. Does nothing when no deadline
/// is armed.
pub fn sessions_asked(n: usize) {
    if ARMED.load(Ordering::Relaxed) {
        ASKED.fetch_add(n, Ordering::Relaxed);
    }
}

/// One session read came back, answered or failed. Does nothing when no
/// deadline is armed.
pub fn session_answered() {
    if ARMED.load(Ordering::Relaxed) {
        ANSWERED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The counts so far, as (asked, answered).
#[cfg(test)]
pub(crate) fn counts() -> (usize, usize) {
    (
        ASKED.load(Ordering::Relaxed),
        ANSWERED.load(Ordering::Relaxed),
    )
}

fn fire(command: &'static str, secs: u64) {
    let settled = SETTLED.lock().unwrap_or_else(PoisonError::into_inner);
    if *settled {
        return;
    }
    let asked = ASKED.load(Ordering::Relaxed);
    let unanswered = asked.saturating_sub(ANSWERED.load(Ordering::Relaxed));
    let error = serde_json::json!({
        "error": message(command, secs, asked, unanswered),
        "code": CODE,
        "command": command,
        "deadline_secs": secs,
        "sessions_asked": asked,
        "sessions_unanswered": unanswered,
    });
    // A failed write is ignored rather than allowed to panic: a watchdog
    // that panicked here would drop the lock and leave the read unbounded.
    // Taking stdout's lock can't wait on the command, which prints only
    // after settling and so hasn't printed yet.
    {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{error}");
        let _ = out.flush();
    }
    // The lock stays held until the process ends, so the command can't
    // start printing while koto exits.
    std::mem::forget(settled);
    crate::exit::exit(EXIT_READ_DEADLINE);
}

/// What the error says: the deadline, and what the read was waiting on.
fn message(command: &str, secs: u64, asked: usize, unanswered: usize) -> String {
    let cause = if asked == 0 {
        "it was still waiting on the bucket".to_string()
    } else if unanswered == 0 {
        format!(
            "the bucket answered all {asked} session reads it was asked for, \
             and the read was still waiting on it"
        )
    } else {
        format!(
            "the bucket didn't answer for {unanswered} of the {asked} sessions \
             it was asked about"
        )
    };
    format!(
        "koto {command} didn't finish within its {secs} s deadline: {cause}; \
         pass a larger --deadline-secs to wait longer"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_the_unanswered_sessions() {
        let m = message("decisions show", 2, 7, 3);
        assert!(
            m.contains("the bucket didn't answer for 3 of the 7 sessions"),
            "{m}"
        );
        assert!(m.starts_with("koto decisions show didn't finish within its 2 s deadline"));
        assert_eq!(
            message("decisions open", 5, 0, 0),
            "koto decisions open didn't finish within its 5 s deadline: it was still waiting on \
             the bucket; pass a larger --deadline-secs to wait longer"
        );
        assert!(message("decisions list", 5, 4, 0).contains("answered all 4"));
    }

    #[test]
    fn the_default_is_120_seconds() {
        assert_eq!(DeadlineArgs::default().secs(), 120);
        assert_eq!(EXIT_READ_DEADLINE, 4);
    }

    #[test]
    fn only_a_passed_deadline_has_time_left() {
        assert_eq!(DeadlineArgs::default().left(), None);
        let passed = DeadlineArgs {
            deadline_secs: Some(120),
        };
        let left = passed.left().unwrap();
        assert!(left <= Duration::from_secs(120), "{left:?}");
        assert!(left > Duration::from_secs(60), "{left:?}");
    }
}
