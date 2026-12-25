//! A path's mode, changed by a test and put back when the guard drops.
//!
//! A test that hides a path to reach an error branch has to restore its mode
//! before the test ends. A second `set_permissions` call after the code under
//! test never runs when that code panics, and the path left behind can't be
//! listed or emptied, so neither the test's temporary folder nor a later
//! cleanup can remove it. A guard also restores while a panic unwinds.
//!
//! ```ignore
//! let hidden = ModeGuard::set(&dir, 0o000);
//! let out = env.run(&["session", "list"]);
//! drop(hidden);
//! ```
//!
//! Drop the guard where the test needs the path back. One that lives to the
//! end of the test must be declared after the temporary folder, so that it
//! drops first. Bind it to a name: `let _ = ModeGuard::set(..)` restores at
//! once.
//!
//! Restore several paths in the reverse of the order they were changed in: a
//! path can't be restored while the directory that holds it is still hidden.
//! Separate bindings drop that way, but a `Vec` drops its first guard first.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/mode_guard.rs"]
//! mod mode_guard;
//! ```

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The path's mode as it was before [`ModeGuard::set`], restored on drop.
#[must_use = "the mode is restored as soon as the guard drops"]
pub struct ModeGuard {
    path: PathBuf,
    before: Permissions,
}

impl ModeGuard {
    /// Set `path` to `mode` until the guard drops.
    pub fn set(path: impl AsRef<Path>, mode: u32) -> Self {
        let path = path.as_ref().to_path_buf();
        let before = std::fs::metadata(&path).unwrap().permissions();
        std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        Self { path, before }
    }
}

impl Drop for ModeGuard {
    /// A failed restore fails the test, unless it is already failing: a panic
    /// while another unwinds would abort the process.
    fn drop(&mut self) {
        let restored = std::fs::set_permissions(&self.path, self.before.clone());
        if let Err(e) = restored {
            let message = format!("can't restore the mode of {}: {e}", self.path.display());
            if std::thread::panicking() {
                eprintln!("{message}");
            } else {
                panic!("{message}");
            }
        }
    }
}
