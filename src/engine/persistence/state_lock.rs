//! The exclusive `flock` on a log's own file: a batch tick holds it for the
//! whole tick ([`lock_state_file`]), and an idempotent append for its read
//! and write.
//!
//! The lock belongs to the file, not to its path, and a cut of an unfinished
//! last line puts another file at the path ([`super::tail_cut`]). Two rules
//! keep one holder per log across a cut. Whoever takes the lock checks that
//! the file it locked is still the one at the path. And a holder that cuts
//! its own log locks the new file before it goes there, and keeps it with the
//! old one until its lock ends.
//!
//! Only the cut does the second. A pull, a resolve or a rewrite of the header
//! puts a new file at the path without locking it, so another process can take
//! the new file's lock while the holder of the old one still runs.
//!
//! [`lock_state_file`]: crate::session::SessionBackend::lock_state_file

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

use super::append::AppendLock;

/// One held lock. The holder is a thread: a tick writes its log from the
/// thread that took the lock, and another thread of the process is as much a
/// stranger to it as another process.
struct Entry {
    id: u64,
    thread: ThreadId,
    /// The locked files: the log as it was when the lock was taken, and one
    /// more for each cut since. Closing them ends the lock.
    files: Vec<File>,
}

static HELD: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn held() -> MutexGuard<'static, Vec<Entry>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The lock of one log, held until this is dropped, whatever files the log
/// has been in the meantime.
#[derive(Debug)]
pub(crate) struct StateLock {
    id: u64,
}

impl StateLock {
    fn hold(file: File) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        held().push(Entry {
            id,
            thread: std::thread::current().id(),
            files: vec![file],
        });
        StateLock { id }
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        held().retain(|entry| entry.id != self.id);
    }
}

/// How long [`try_lock`] waits for a writer of the log to be done before it
/// says that the lock is taken.
const WRITER_WAIT: Duration = Duration::from_millis(200);

/// Take the lock of the log at `path`, or `None` when somebody else has it.
///
/// A cut holds this lock too, for as long as it takes to replace the file,
/// and the append lock around it. So a lock found taken is tried once more
/// under the append lock, and a cut isn't mistaken for a running tick.
pub(crate) fn try_lock(path: &Path) -> std::io::Result<Option<StateLock>> {
    if let Some(lock) = try_lock_now(path)? {
        return Ok(Some(lock));
    }
    let _writer = AppendLock::acquire_within(path, WRITER_WAIT);
    try_lock_now(path)
}

fn try_lock_now(path: &Path) -> std::io::Result<Option<StateLock>> {
    loop {
        let file = File::open(path)?;
        #[cfg(all(test, unix))]
        tests::between_open_and_lock();
        if !flock_now(&file)? {
            return Ok(None);
        }
        if is_at(&file, path)? {
            return Ok(Some(StateLock::hold(file)));
        }
    }
}

/// Take the lock of the log at `path`, waiting for as long as it takes. The
/// file must exist: opening it for the lock never creates it.
pub(super) fn lock(path: &Path) -> std::io::Result<StateLock> {
    loop {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        flock_waiting(&file)?;
        if is_at(&file, path)? {
            return Ok(StateLock::hold(file));
        }
    }
}

/// The lock this thread holds on the log at `path`, for [`carry`].
pub(super) fn held_by_this_thread(path: &Path) -> Option<u64> {
    let thread = std::thread::current().id();
    held()
        .iter()
        .filter(|entry| entry.thread == thread)
        .find(|entry| entry.files.iter().any(|f| is_at(f, path).unwrap_or(false)))
        .map(|entry| entry.id)
}

/// Let the held lock `id` end together with that of `file`, the locked file
/// that has taken the log's place.
pub(super) fn carry(id: u64, file: File) {
    if let Some(entry) = held().iter_mut().find(|entry| entry.id == id) {
        entry.files.push(file);
    }
}

/// The file at `path`, locked, or `None` when somebody else has its lock.
/// Unlike [`try_lock`] this isn't recorded: the caller holds the append lock,
/// so nothing replaces the file, and it lets go again before that lock ends.
pub(super) fn try_lock_file(path: &Path) -> std::io::Result<Option<File>> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    Ok(flock_now(&file)?.then_some(file))
}

/// `flock` without waiting: false when somebody else has the lock.
fn flock_now(file: &File) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        match flock(file, libc::LOCK_EX | libc::LOCK_NB) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(ErrorKind::Unsupported.into())
    }
}

/// `flock`, waiting. A signal during the wait is not a failure to lock.
fn flock_waiting(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    loop {
        match flock(file, libc::LOCK_EX) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            done => return done,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(ErrorKind::Unsupported.into())
    }
}

#[cfg(unix)]
fn flock(file: &File, operation: libc::c_int) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is borrowed from `file`, which outlives the call.
    match unsafe { libc::flock(file.as_raw_fd(), operation) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Whether `file` is the one at `path` now. A held file keeps its inode, so
/// no other file can have the same one.
fn is_at(file: &File, path: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (ours, there) = (file.metadata()?, std::fs::metadata(path)?);
        Ok((ours.dev(), ours.ino()) == (there.dev(), there.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (file, path);
        Ok(true)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::engine::persistence::replace_log_bytes;

    thread_local! {
        /// Run once by this thread's next lock that doesn't wait, after it
        /// has opened the file.
        static BEFORE_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn between_open_and_lock() {
        if let Some(act) = BEFORE_LOCK.take() {
            act();
        }
    }

    /// Whether the file at `path` is locked, asked of the kernel.
    fn is_locked(path: &Path) -> bool {
        try_lock_file(path).unwrap().is_none()
    }

    fn log() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, b"one\n").unwrap();
        (dir, path)
    }

    /// The file was replaced between the open and the lock: what was locked
    /// is no log any more, so the wait goes on with the file at the path.
    #[test]
    fn a_waiter_locks_the_file_that_replaced_the_one_it_waited_for() {
        let (_dir, path) = log();
        let old = try_lock(&path).unwrap().unwrap();
        let waiting = path.clone();
        let waiter = std::thread::spawn(move || {
            let _lock = lock(&waiting).unwrap();
            assert!(is_locked(&waiting));
        });
        // Long enough for the waiter to be in its wait.
        std::thread::sleep(Duration::from_millis(200));
        replace_log_bytes(&path, b"two\n").unwrap();
        drop(old);
        waiter.join().unwrap();
    }

    /// The same for a lock that doesn't wait, as a tick takes it.
    #[test]
    fn a_file_replaced_just_before_the_lock_is_not_the_one_locked() {
        let (_dir, path) = log();
        let there = path.clone();
        BEFORE_LOCK.set(Some(Box::new(move || {
            replace_log_bytes(&there, b"two\n").unwrap();
        })));
        let _lock = try_lock(&path).unwrap().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two\n");
        assert!(is_locked(&path));
    }

    /// A writer that holds the log's lock for the moment of a cut, inside the
    /// append lock, isn't taken for a tick that is running.
    #[test]
    fn a_lock_held_only_for_a_cut_is_not_reported_as_taken() {
        let (_dir, path) = log();
        let writer = crate::engine::persistence::hold_append_lock(&path);
        let cut = try_lock_file(&path).unwrap().unwrap();
        let there = path.clone();
        let tick = std::thread::spawn(move || try_lock(&there).unwrap().is_some());
        std::thread::sleep(WRITER_WAIT / 4);
        drop(cut);
        drop(writer);
        assert!(tick.join().unwrap());
    }

    /// Both files are locked until the one lock ends, and then neither is.
    #[test]
    fn a_carried_file_is_locked_for_as_long_as_the_lock_is_held() {
        let (_dir, path) = log();
        let lock = try_lock(&path).unwrap().unwrap();
        let id = held_by_this_thread(&path).unwrap();
        for _ in 0..2 {
            let new = path.with_file_name("new");
            std::fs::write(&new, b"two\n").unwrap();
            let file = try_lock_file(&new).unwrap().unwrap();
            std::fs::rename(&new, &path).unwrap();
            carry(id, file);
            assert_eq!(held_by_this_thread(&path), Some(id));
            assert!(try_lock(&path).unwrap().is_none());
        }
        drop(lock);
        assert!(held_by_this_thread(&path).is_none());
        assert!(try_lock(&path).unwrap().is_some());
    }

    /// Another thread of this process is a stranger to the lock.
    #[test]
    fn a_lock_belongs_to_the_thread_that_took_it() {
        let (_dir, path) = log();
        let _lock = try_lock(&path).unwrap().unwrap();
        let there = path.clone();
        let other = std::thread::spawn(move || held_by_this_thread(&there).is_some());
        assert!(!other.join().unwrap());
        assert!(held_by_this_thread(&path).is_some());
    }
}
