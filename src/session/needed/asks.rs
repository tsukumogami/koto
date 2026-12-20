//! The bucket reads of `koto session needed`, several at once and all of
//! them inside one time limit.
//!
//! The caller, a workspace manager about to remove a directory, waits a
//! fixed time for the answer, so a bucket that never answers must not hold
//! the call. Each read runs on a thread nobody joins: a request can hang
//! while connecting, before any timeout of the S3 client's own starts. When
//! the limit passes, a read with no answer is [`Missed::Late`] and its
//! thread is left behind; it only reads, and ends with the process.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// How long a read that failed waits before it is asked once more.
const ASK_AGAIN_AFTER: Duration = Duration::from_millis(200);

/// The time by which one call stops waiting for the bucket.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    until: Instant,
    whole: Duration,
}

impl Limit {
    /// `whole`, counted from now.
    pub fn from_now(whole: Duration) -> Limit {
        Limit {
            until: Instant::now() + whole,
            whole,
        }
    }

    /// The whole limit, for the line that says it was reached.
    pub fn whole(&self) -> Duration {
        self.whole
    }

    fn left(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }
}

/// Why a read has no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missed {
    /// The limit passed before it answered, or before it was asked.
    Late,
    /// It panicked, or no thread could be started for it.
    Ended,
}

/// Run `ask` on each of `tasks`, at most `at_once` at a time, until `limit`
/// passes. The results are in the order of `tasks`.
pub(super) fn run<T, R>(
    tasks: Vec<T>,
    at_once: usize,
    limit: Limit,
    ask: impl Fn(&T) -> R + Send + Sync + 'static,
) -> Vec<Result<R, Missed>>
where
    T: Send + Sync + 'static,
    R: Send + 'static,
{
    let count = tasks.len();
    let mut results: Vec<Option<Result<R, Missed>>> = (0..count).map(|_| None).collect();
    let work = Arc::new((tasks, ask, AtomicUsize::new(0)));
    let (tx, rx) = mpsc::channel();
    for _ in 0..at_once.min(count) {
        let work = Arc::clone(&work);
        let tx = tx.clone();
        let worker = move || {
            let (tasks, ask, next) = &*work;
            while !limit.left().is_zero() {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(task) = tasks.get(i) else { break };
                let got = catch_unwind(AssertUnwindSafe(|| ask(task))).map_err(|_| Missed::Ended);
                if tx.send((i, got)).is_err() {
                    break;
                }
            }
        };
        // A thread that can't start leaves its share to the others.
        if std::thread::Builder::new()
            .name("koto-needed-read".to_string())
            .spawn(worker)
            .is_err()
        {
            break;
        }
    }
    drop(tx);
    // An answer that came before the limit counts even when it is taken
    // after it: a zero wait still hands over what has arrived. The channel
    // closes once every worker is done.
    let out_of_time = loop {
        match rx.recv_timeout(limit.left()) {
            Ok((i, got)) => results[i] = Some(got),
            Err(mpsc::RecvTimeoutError::Timeout) => break true,
            Err(mpsc::RecvTimeoutError::Disconnected) => break limit.left().is_zero(),
        }
    };
    let missed = if out_of_time {
        Missed::Late
    } else {
        Missed::Ended
    };
    results
        .into_iter()
        .map(|r| r.unwrap_or(Err(missed)))
        .collect()
}

/// `ask`, once more after a short wait when `failed` says the first answer
/// was a failure. The S3 client's own retry is off in this command, since it
/// also waits a second on every object that isn't there.
pub(super) fn twice<R>(ask: impl Fn() -> R, failed: impl Fn(&R) -> bool) -> R {
    let first = ask();
    if !failed(&first) {
        return first;
    }
    std::thread::sleep(ASK_AGAIN_AFTER);
    ask()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn results_keep_the_order_of_the_tasks() {
        let got = run((0..20u64).collect(), 4, Limit::from_now(LONG), |n| {
            std::thread::sleep(Duration::from_millis(20 - n));
            n * 2
        });
        assert_eq!(got, (0..20u64).map(|n| Ok(n * 2)).collect::<Vec<_>>());
    }

    #[test]
    fn a_read_that_never_answers_is_late_and_the_others_still_count() {
        let started = Instant::now();
        let got = run(
            vec![1, 2, 3],
            3,
            Limit::from_now(Duration::from_millis(500)),
            |n| {
                if *n == 2 {
                    std::thread::sleep(LONG);
                }
                *n
            },
        );
        assert_eq!(got, vec![Ok(1), Err(Missed::Late), Ok(3)]);
        assert!(started.elapsed() < LONG / 2, "{:?}", started.elapsed());
    }

    #[test]
    fn nothing_is_asked_once_the_limit_has_passed() {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let got = run(
            vec![1, 2],
            2,
            Limit::from_now(Duration::ZERO),
            move |n: &i32| {
                count.fetch_add(1, Ordering::SeqCst);
                *n
            },
        );
        assert_eq!(got, vec![Err(Missed::Late), Err(Missed::Late)]);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_read_that_panics_has_ended_and_the_others_still_run() {
        let got = run(vec![1, 2, 3], 1, Limit::from_now(LONG), |n| {
            assert!(*n != 2, "a read that panics");
            *n
        });
        assert_eq!(got, vec![Ok(1), Err(Missed::Ended), Ok(3)]);
    }

    #[test]
    fn a_failure_is_asked_once_more_and_a_good_answer_is_not() {
        let asked = AtomicUsize::new(0);
        let ask = || asked.fetch_add(1, Ordering::SeqCst);
        assert_eq!(twice(ask, |n| *n == 0), 1);
        assert_eq!(twice(ask, |n| *n == 0), 2);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }
}
