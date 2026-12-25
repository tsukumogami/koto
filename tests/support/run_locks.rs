//! Waits on the lock files of a background action's run, for the tests that
//! tick once the run is over.

use std::path::Path;
use std::time::{Duration, Instant};

/// How long a wait for something that must happen may take. It only catches a
/// hang: nothing is asserted about how fast the machine is.
pub const HANG: Duration = Duration::from_secs(30);

/// Whether another process holds an flock on `path`. A missing file is free.
pub fn held(path: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    // SAFETY: flock on a descriptor this test owns; released on drop.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Wait until no process holds `lock`, which must exist.
pub fn wait_until_free(lock: &Path) {
    assert!(lock.exists(), "{} is missing", lock.display());
    let started = Instant::now();
    while held(lock) {
        assert!(
            started.elapsed() < HANG,
            "a process still holds {}",
            lock.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait until the runner has exited, so the next tick delivers the result.
///
/// `result.json` alone doesn't say that: the runner writes it, then exits, and
/// holds `runner.lock` until it is gone. A tick in between reads the run as
/// running, which is what koto means it to do. From the table in "Reading a
/// run", docs/designs/current/DESIGN-host-resource-pools.md:
///
/// | Run directory | runner.lock | result.json | run.lock | Reads as |
/// | present | held | any | any | running |
pub fn wait_for_runner_exit(run_dir: &Path) {
    wait_until_free(&run_dir.join("runner.lock"));
}
