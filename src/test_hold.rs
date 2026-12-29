//! Stop points a test sets by an environment variable, so it can run another
//! command while this one stands at a chosen place. A release build has none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The longest a command stands at a stop point.
const CAP: Duration = Duration::from_secs(60);

/// The file `env` names, in a debug build that has it set.
pub(crate) fn file_in(env: &str) -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| std::env::var_os(env))
        .flatten()
        .filter(|name: &OsString| !name.is_empty())
        .map(PathBuf::from)
}

/// Write `file`, with `said` in it, and wait until it is gone.
pub(crate) fn wait_at(file: &Path, said: &str) {
    if std::fs::write(file, said).is_err() {
        return;
    }
    let started = Instant::now();
    while file.exists() && started.elapsed() < CAP {
        std::thread::sleep(Duration::from_millis(20));
    }
}
