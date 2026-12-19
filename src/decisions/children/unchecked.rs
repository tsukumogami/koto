//! The mark of a session whose copies haven't been checked yet
//! (DESIGN-teardown-handoff.md, "Ensure").
//!
//! `koto session ensure` can only spool the copies a session is missing
//! once it has listed the receiving session's area. Until then nothing
//! local says a copy is missing, so a run that stops first (a failed LIST,
//! a lock it couldn't take, its deadline, a kill) would leave a settled
//! decision with no copy and nothing to keep it. So before its first read
//! of another session the run leaves `<session dir>/.copies-unchecked`, an
//! empty file, in every session that holds a copied record or whose records
//! can't be listed, and removes it once each of those records has its copy
//! in place or spooled. `koto session needed` keeps the path while the mark
//! is there.
//!
//! The mark is this host's: it is in no manifest, never pushed, and goes
//! with the session's directory. It isn't synced to disk: it guards against
//! this run ending early, not against the host going down, after which a
//! removal starts over with a new `ensure`.

use std::io::ErrorKind;
use std::path::PathBuf;

use crate::session::local::LocalBackend;
use crate::session::SessionBackend;

/// The mark's file name in the session's directory.
pub(crate) const MARK: &str = ".copies-unchecked";

fn path(local: &LocalBackend, session: &str) -> PathBuf {
    SessionBackend::session_dir(local, session).join(MARK)
}

/// Mark `session`. `Ok(true)` when this call made the mark, `Ok(false)`
/// when an earlier run had left it.
pub(crate) fn mark(local: &LocalBackend, session: &str) -> Result<bool, String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path(local, session)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("its copies can't be marked unchecked: {e}")),
    }
}

/// Remove `session`'s mark, if it has one.
pub(crate) fn clear(local: &LocalBackend, session: &str) -> Result<(), String> {
    match std::fs::remove_file(path(local, session)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(format!("its unchecked mark can't be removed: {e}"))
        }
        _ => Ok(()),
    }
}

/// Whether `session` is marked. `Err` when that can't be read.
pub(crate) fn is_marked(local: &LocalBackend, session: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(path(local, session)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!(
            "session {session}'s unchecked mark can't be read: {e}"
        )),
    }
}
