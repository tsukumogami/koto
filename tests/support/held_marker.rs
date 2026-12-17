//! A need's `typed-question` marker, held by a test as a writer holds it,
//! for the race tests that force an interleave rather than hope for one.
//!
//! The test holds the marker, starts both writers with
//! [`ARRIVED_ENV`] naming a directory, waits until both have created their
//! arrival file there (each does so just before it waits on the marker, a
//! debug-build seam in `src/cli/decisions.rs`), and then releases the
//! marker. Both writers are then past every check made before the marker
//! and read the need open, so the loser can be refused only by the re-check
//! made under the marker and its holder's lock.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/held_marker.rs"]
//! mod held_marker;
//! ```

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

/// The seam koto reads in a debug build: the directory a writer creates
/// its arrival file in before it waits on a need's marker.
pub const ARRIVED_ENV: &str = "KOTO_TEST_MARKER_ARRIVED";

/// The marker held: its file under the koto root, locked exclusive.
/// Dropped, it removes the file and then unlocks, as koto's own marker
/// does.
pub struct HeldMarker {
    path: PathBuf,
    _lock: std::fs::File,
}

impl Drop for HeldMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Hold the `typed-question` marker of the need whose identity is
/// `identity` (`<raiser session id>/<id>`), under the koto root `home`.
pub fn hold(home: &Path, identity: &str) -> HeldMarker {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    let dir = home.join("prompt-uses");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = format!("typed-question {identity}");
    let path = dir.join(hex::encode(Sha256::digest(key.as_bytes())));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .unwrap();
    // SAFETY: flock on a descriptor `lock` owns for the whole call.
    let held = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(held, 0, "the test couldn't hold the marker of {identity}");
    HeldMarker { path, _lock: lock }
}

/// A fresh, empty arrival directory under `root` for need `identity`.
pub fn arrival_dir(root: &Path, identity: &str) -> PathBuf {
    let dir = root.join(format!("arrived-{}", identity.replace('/', "-")));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Wait until both writers have arrived in `dir`, or one has exited (a
/// writer that stops before the marker never arrives), or a minute has
/// passed; how many arrived.
pub fn await_both(dir: &Path, a: &mut Child, b: &mut Child) -> usize {
    let count = || std::fs::read_dir(dir).unwrap().count();
    let deadline = Instant::now() + Duration::from_secs(60);
    while count() < 2
        && a.try_wait().unwrap().is_none()
        && b.try_wait().unwrap().is_none()
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    count()
}
