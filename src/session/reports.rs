//! The writer half of `koto session reports`.
//!
//! A session started with `--dispatched-by NAME` records the dispatch in its
//! own context (`koto/links/dispatched-by/NAME`). To find every session that
//! names a given dispatcher without reading every session, the dispatched
//! session's own process also leaves a pointer under the dispatcher:
//! `<sessions>/<NAME>/ctx/koto/dispatched/<child>`, holding
//! `{"v":1,"holder_session_id":"<child's session id>"}`. The pointer is a
//! bare file: it is in no manifest, takes no lock and emits no event.
//!
//! The read lives in `koto_session_reader::chain::reports`: it lists only
//! the dispatcher's `ctx/koto/dispatched/` directory and trusts a pointer
//! only after the child's own header and its own dispatched-by link agree
//! with it.

use std::fs;
use std::path::Path;

use serde::Serialize;

use koto_session_reader::chain::DISPATCHED_AREA;
use koto_session_reader::source::CTX_DIR;

/// The path components, below a session's directory, of the directory that
/// holds the pointers to the sessions dispatched from it: `ctx/` and the
/// crate's [`DISPATCHED_AREA`], the one name the reader and this writer
/// share.
fn dispatched_parts() -> impl Iterator<Item = &'static str> {
    std::iter::once(CTX_DIR).chain(DISPATCHED_AREA.split('/'))
}

/// Give the new local session `session` its empty dispatched directory, the
/// mark that dispatches to it are recorded. Best-effort: a session without it
/// reads as predating the record, so a failure is dropped.
pub fn make_dispatched_marker(base: &Path, session: &str) {
    let mut dir = base.join(session);
    dir.extend(dispatched_parts());
    let _ = fs::create_dir_all(&dir);
}

/// The body of a pointer, written with its fields in this order.
#[derive(Serialize)]
struct PointerOut<'a> {
    v: u32,
    holder_session_id: &'a str,
}

/// Record that `child` (whose header says `child_id`) was dispatched from
/// `holder`: write `<base>/<holder>/ctx/koto/dispatched/<child>`.
///
/// `Ok(true)` when written, `Ok(false)` when `holder` has no dispatched
/// directory here (it predates the record, or lives on another host), which
/// is not an error. The directory is never created. Every component below
/// `base` is opened without following a symlink, the body goes to a
/// dot-named temporary file (mode 0600, create-only) and is renamed into
/// place, replacing an earlier pointer of the same child. The temporary file
/// is removed on every failure.
#[cfg(unix)]
pub fn write_pointer(
    base: &Path,
    holder: &str,
    child: &str,
    child_id: &str,
) -> std::io::Result<bool> {
    unix::write_pointer(base, holder, child, child_id)
}

/// Without directory handles there is no safe write, so no pointer is
/// written on this host.
#[cfg(not(unix))]
pub fn write_pointer(
    _base: &Path,
    _holder: &str,
    _child: &str,
    _child_id: &str,
) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::io::{Error, ErrorKind, Result, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::{dispatched_parts, PointerOut};

    fn c(name: &[u8]) -> Result<CString> {
        CString::new(name).map_err(|_| Error::from(ErrorKind::InvalidInput))
    }

    fn check(ret: libc::c_int) -> Result<libc::c_int> {
        if ret < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(ret)
        }
    }

    /// Open directory `name` under `dir`, following a symlink only when
    /// `nofollow` is false.
    fn open_dir(dir: libc::c_int, name: &CString, nofollow: bool) -> Result<OwnedFd> {
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if nofollow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: `name` is a valid C string; a returned descriptor is owned
        // by nothing else, so `OwnedFd` takes it.
        let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags) })?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Refuse `fd` unless this process's user owns it.
    fn own(fd: &OwnedFd) -> Result<()> {
        // SAFETY: `stat` is plain data, and `fd` is open for the call.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
        if st.st_uid != unsafe { libc::geteuid() } {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        Ok(())
    }

    pub(super) fn write_pointer(
        base: &Path,
        holder: &str,
        child: &str,
        child_id: &str,
    ) -> Result<bool> {
        let mut body = serde_json::to_string(&PointerOut {
            v: 1,
            holder_session_id: child_id,
        })
        .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        body.push('\n');

        // A missing directory anywhere on the way means the holder predates
        // the record (or isn't on this host): nothing to write, nothing to
        // say.
        let opened = (|| -> Result<OwnedFd> {
            let mut dir = open_dir(libc::AT_FDCWD, &c(base.as_os_str().as_bytes())?, false)?;
            for part in std::iter::once(holder).chain(dispatched_parts().map(|p| -> &str { p })) {
                dir = open_dir(dir.as_raw_fd(), &c(part.as_bytes())?, true)?;
                own(&dir)?;
            }
            Ok(dir)
        })();
        let dir = match opened {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };

        let tmp = c(format!(
            ".koto-dispatched-{}",
            crate::engine::types::generate_session_id()
        )
        .as_bytes())?;
        let target = c(child.as_bytes())?;
        let unlink_tmp = || {
            // SAFETY: `tmp` is a valid C string and `dir` is open.
            unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
        };
        // SAFETY: as above; the descriptor is owned by the `File` built from
        // it.
        let fd = check(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        })?;
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if let Err(e) = file
            .write_all(body.as_bytes())
            .and_then(|_| file.sync_all())
        {
            unlink_tmp();
            return Err(e);
        }
        drop(file);
        // SAFETY: both names are valid C strings and `dir` is open.
        let renamed = check(unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                dir.as_raw_fd(),
                target.as_ptr(),
            )
        });
        match renamed {
            Ok(_) => {
                // SAFETY: `dir` is open; a failed sync only loses durability.
                unsafe { libc::fsync(dir.as_raw_fd()) };
                Ok(true)
            }
            Err(e) => {
                unlink_tmp();
                Err(e)
            }
        }
    }
}
