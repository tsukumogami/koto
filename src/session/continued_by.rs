//! The local store's record of a successor beside its predecessor, so
//! `koto session chain` can read a chain forward from any member.
//!
//! A successor `S` that continues `P` records the relation in its own
//! context only (`koto/links/continues/P`). Under the local backend, `S`'s
//! process also leaves a pointer beside `P`:
//! `<sessions>/<P>/ctx/koto/continued-by/<Sp>/<S>`, `<Sp>` the 16-hex
//! prefix of `S`'s workspace, holding `{"v":1,"holder_session_id":<S's
//! id>}`, the body the cloud backend's back-reference carries. Like the
//! dispatched pointer it is a bare file: in no manifest, under no lock, and
//! no event in `P`.
//!
//! The first pointer recorded in a store also creates the store's stamp,
//! `<sessions>/.continued-by-since`, holding `{"v":1,"at":<S's
//! created_at>}`. It is never rewritten. A reader takes a chain whose newest
//! member was created before the stamp's `at` as one whose successors may
//! not be recorded.
//!
//! A write that fails is owed: `<sessions>/<S>/.continued-by-owed` is
//! written before the attempt and removed once it succeeds, and the next
//! command that ticks `S` ([`ensure`]) tries again from `S`'s own relation.
//! None of this ever fails the command that records the relation: a
//! failure warns and leaves the mark.

use std::fs;
use std::path::{Path, PathBuf};

use koto_session_reader::chain::CONTINUED_BY_AREA;
use koto_session_reader::source::CTX_DIR;

use crate::engine::types::StateFileHeader;
use crate::session::continues_bucket::{is_workspace_prefix, pointer_body};
use crate::session::state_file_name;

/// The bare file in a successor's directory saying its pointer beside its
/// predecessor is owed. It is never the cloud backend's mark
/// (`.continues-pointer`), so a store switched to the cloud backend still
/// owes its bucket pointer.
pub const OWED_MARK: &str = ".continued-by-owed";

/// The 16-hex prefix of the workspace `S` runs in: the directory its header
/// records it was started in, else its origin's anchor, else the current
/// directory, the prefix the cloud backend files `S` under.
fn successor_prefix(header: &StateFileHeader) -> Option<String> {
    let recorded = header
        .execution_dir
        .clone()
        .or_else(|| header.origin.as_ref().map(|o| o.anchor.clone()))
        .filter(|p| p.is_absolute());
    let dir = match recorded {
        Some(dir) => dir,
        None => std::env::current_dir().ok()?,
    };
    crate::session::local::prefix_for_workspace(&dir)
        .ok()
        .filter(|p| is_workspace_prefix(p))
}

/// The predecessor `S`'s own `continues` relation names: the one regular
/// file under `ctx/koto/links/continues/` named like a session.
fn relation_of(base: &Path, successor: &str) -> Option<String> {
    let dir = base
        .join(successor)
        .join(CTX_DIR)
        .join(crate::session::links::continues_prefix());
    let mut preds: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.ends_with(".lock"))
        .filter(|n| crate::session::validate::validate_session_id(n).is_ok())
        .collect();
    preds.sort();
    (preds.len() == 1).then(|| preds.remove(0))
}

fn has_state_file(base: &Path, name: &str) -> bool {
    fs::symlink_metadata(base.join(name).join(state_file_name(name))).is_ok_and(|m| m.is_file())
}

fn warn(successor: &str, pred: &str, reason: &dyn std::fmt::Display) {
    eprintln!(
        "warning: could not record that '{successor}' continues '{pred}' for session chain: \
         {reason}"
    );
}

/// Record, beside `pred`, that `successor` continues it: the pointer, and
/// the store's stamp when there is none yet. Called after the relation is
/// written, whether or not it changed, so running the command again
/// repairs a missing pointer.
///
/// A predecessor with no state file here writes nothing and owes nothing.
/// A predecessor whose `ctx/` is gone isn't given one again. Any failure
/// warns and leaves `successor` owing the pointer.
pub fn record(base: &Path, successor: &str, pred: &str) {
    let mark = base.join(successor).join(OWED_MARK);
    if !has_state_file(base, pred) {
        let _ = fs::remove_file(&mark);
        warn(successor, pred, &format!("'{pred}' is not in this store"));
        return;
    }
    if let Err(e) = mark_owed(&mark) {
        warn(successor, pred, &e);
        return;
    }
    match write(base, successor, pred) {
        Ok(()) => {
            let _ = fs::remove_file(&mark);
        }
        Err(e) => warn(successor, pred, &format!("{e:#}")),
    }
}

fn mark_owed(mark: &Path) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    opts.open(mark).map(drop)
}

fn write(base: &Path, successor: &str, pred: &str) -> anyhow::Result<()> {
    let header = crate::engine::persistence::read_header(
        &base.join(successor).join(state_file_name(successor)),
    )?;
    if header.session_id.is_empty() {
        anyhow::bail!("its header records no session id");
    }
    let Some(prefix) = successor_prefix(&header) else {
        anyhow::bail!("its workspace prefix can't be told");
    };
    let mut body = pointer_body(&header.session_id);
    body.push(b'\n');
    write_pointer(base, pred, &prefix, successor, &body)?;
    let stamp = serde_json::to_string(&serde_json::json!({ "v": 1, "at": header.created_at }))?;
    create_stamp(base, format!("{stamp}\n").as_bytes())?;
    Ok(())
}

/// Before a command writes `successor` (`Backend::ensure_backref`): when it
/// owes its pointer, try again from its own relation. One `stat` when
/// nothing is owed. A relation that is gone, or a predecessor no longer in
/// the store, clears the mark.
pub fn ensure(base: &Path, successor: &str) {
    let mark = base.join(successor).join(OWED_MARK);
    if fs::symlink_metadata(&mark).is_err() {
        return;
    }
    match relation_of(base, successor) {
        Some(pred) if has_state_file(base, &pred) => record(base, successor, &pred),
        _ => {
            let _ = fs::remove_file(&mark);
        }
    }
}

/// The prefix directories of `pred`'s `continued-by` area that hold a
/// pointer named `successor`: real directories only, never through a
/// symlink.
fn pointers_named(base: &Path, pred: &str, successor: &str) -> Vec<PathBuf> {
    let real_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir());
    let mut on_the_way = base.join(pred);
    if !real_dir(&on_the_way) {
        return Vec::new();
    }
    for part in std::iter::once(CTX_DIR).chain(CONTINUED_BY_AREA.split('/')) {
        on_the_way.push(part);
        if !real_dir(&on_the_way) {
            return Vec::new();
        }
    }
    let Ok(entries) = fs::read_dir(&on_the_way) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(is_workspace_prefix))
        .map(|e| e.path().join(successor))
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
        .collect();
    found.sort();
    found
}

/// Before `successor` is removed from the store: delete the pointer it
/// left beside the predecessor its own relation names. Nothing else is
/// read, and a failure is dropped; a pointer left behind for a session
/// that's gone reads as a broken hop, never as a member.
pub fn drop_own(base: &Path, successor: &str) {
    let Some(pred) = relation_of(base, successor) else {
        return;
    };
    for path in pointers_named(base, &pred, successor) {
        let _ = fs::remove_file(path);
    }
}

/// After the session at `from` was renamed to `to` (a move-aside, its
/// undo, or a relocation): move the pointer it left beside its predecessor
/// to its new name. A pointer beside a renamed predecessor moved with its
/// directory. A failure warns and leaves `to` owing its pointer.
pub fn after_rename(base: &Path, from: &str, to: &str) {
    let Some(pred) = relation_of(base, to) else {
        return;
    };
    for path in pointers_named(base, &pred, from) {
        let Some(dir) = path.parent() else {
            continue;
        };
        if let Err(e) = fs::rename(&path, dir.join(to)) {
            warn(to, &pred, &e);
            let _ = mark_owed(&base.join(to).join(OWED_MARK));
        }
    }
}

#[cfg(unix)]
fn write_pointer(
    base: &Path,
    pred: &str,
    prefix: &str,
    successor: &str,
    body: &[u8],
) -> std::io::Result<()> {
    unix::write_pointer(base, pred, prefix, successor, body)
}

#[cfg(unix)]
fn create_stamp(base: &Path, body: &[u8]) -> std::io::Result<()> {
    unix::create_once(base, koto_session_reader::chain::CONTINUED_BY_SINCE, body)
}

/// Without directory handles there is no safe write, so no pointer is
/// written on this host and its chains read as predating the record.
#[cfg(not(unix))]
fn write_pointer(
    _base: &Path,
    _pred: &str,
    _prefix: &str,
    _successor: &str,
    _body: &[u8],
) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn create_stamp(_base: &Path, _body: &[u8]) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::io::{Error, ErrorKind, Result, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use koto_session_reader::chain::CONTINUED_BY_AREA;
    use koto_session_reader::source::CTX_DIR;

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

    /// Open directory `name` under `dir`, never through a symlink when
    /// `nofollow`, and refuse one this process's user doesn't own.
    fn open_dir(dir: libc::c_int, name: &[u8], nofollow: bool) -> Result<OwnedFd> {
        let name = c(name)?;
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if nofollow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: `name` is a valid C string; a returned descriptor is owned
        // by nothing else, so `OwnedFd` takes it.
        let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags) })?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: `stat` is plain data, and `fd` is open for the call.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
        if st.st_uid != unsafe { libc::geteuid() } {
            return Err(Error::from(ErrorKind::PermissionDenied));
        }
        Ok(fd)
    }

    /// [`open_dir`], making the directory first when it is missing.
    fn open_or_make(dir: &OwnedFd, name: &str) -> Result<OwnedFd> {
        match open_dir(dir.as_raw_fd(), name.as_bytes(), true) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let cname = c(name.as_bytes())?;
                // SAFETY: `cname` is a valid C string and `dir` is open.
                let made = check(unsafe { libc::mkdirat(dir.as_raw_fd(), cname.as_ptr(), 0o777) });
                match made {
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                open_dir(dir.as_raw_fd(), name.as_bytes(), true)
            }
            other => other,
        }
    }

    /// Write `body` to a dot-named temporary file in `dir` (mode 0600,
    /// create-only), synced; the caller puts it in place. The file is
    /// removed when the write fails.
    fn temp_in(dir: &OwnedFd, body: &[u8]) -> Result<CString> {
        let tmp = c(format!(
            ".koto-continued-by-{}",
            crate::engine::types::generate_session_id()
        )
        .as_bytes())?;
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
        if let Err(e) = file.write_all(body).and_then(|_| file.sync_all()) {
            unlink(dir, &tmp);
            return Err(e);
        }
        Ok(tmp)
    }

    fn unlink(dir: &OwnedFd, name: &CString) {
        // SAFETY: `name` is a valid C string and `dir` is open.
        unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    }

    /// Write `<base>/<pred>/ctx/koto/continued-by/<prefix>/<successor>`.
    /// Every component below `base` is opened without following a symlink.
    /// `ctx/` must be there; the directories below it are made when
    /// missing. The body is renamed into place, replacing an earlier one.
    pub(super) fn write_pointer(
        base: &Path,
        pred: &str,
        prefix: &str,
        successor: &str,
        body: &[u8],
    ) -> Result<()> {
        let base = open_dir(libc::AT_FDCWD, base.as_os_str().as_bytes(), false)?;
        let pred_dir = open_dir(base.as_raw_fd(), pred.as_bytes(), true)?;
        let ctx = open_dir(pred_dir.as_raw_fd(), CTX_DIR.as_bytes(), true).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                Error::new(ErrorKind::NotFound, "its ctx directory is gone")
            } else {
                e
            }
        })?;
        let mut dir = ctx;
        for part in CONTINUED_BY_AREA.split('/').chain(std::iter::once(prefix)) {
            dir = open_or_make(&dir, part)?;
        }
        let tmp = temp_in(&dir, body)?;
        let target = c(successor.as_bytes())?;
        // SAFETY: both names are valid C strings and `dir` is open.
        let renamed = check(unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                dir.as_raw_fd(),
                target.as_ptr(),
            )
        });
        if let Err(e) = renamed {
            unlink(&dir, &tmp);
            return Err(e);
        }
        // SAFETY: `dir` is open; a failed sync only loses durability.
        unsafe { libc::fsync(dir.as_raw_fd()) };
        Ok(())
    }

    /// Create `<base>/<name>` holding `body`, unless something is already
    /// there, which is left as it is. The body is whole before the name
    /// appears: it is linked into place from a temporary file.
    pub(super) fn create_once(base: &Path, name: &str, body: &[u8]) -> Result<()> {
        let dir = open_dir(libc::AT_FDCWD, base.as_os_str().as_bytes(), false)?;
        let tmp = temp_in(&dir, body)?;
        let target = c(name.as_bytes())?;
        // SAFETY: both names are valid C strings and `dir` is open.
        let linked = check(unsafe {
            libc::linkat(
                dir.as_raw_fd(),
                tmp.as_ptr(),
                dir.as_raw_fd(),
                target.as_ptr(),
                0,
            )
        });
        unlink(&dir, &tmp);
        match linked {
            Ok(_) => {
                // SAFETY: `dir` is open; a failed sync only loses durability.
                unsafe { libc::fsync(dir.as_raw_fd()) };
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
