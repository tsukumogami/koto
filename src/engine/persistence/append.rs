//! The write half of state-file persistence: every append, the locks it
//! takes, whole-log replacement, the supersede fence's append, and the split
//! of a merged last line. The read half is the parent module.

use std::fs::OpenOptions;
use std::io::Write;

use anyhow::Context;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::engine::atomic_fs::{stage, FileMode, Flush, StagedFile};

/// Serialize one header line (no trailing newline).
///
/// The single definition of "what a header line looks like on disk",
/// shared by the append path and by callers that buffer a header plus
/// their first events into one atomic write.
pub fn serialize_header_line<H: Serialize>(header: &H) -> anyhow::Result<String> {
    serde_json::to_string(header).map_err(|e| anyhow::anyhow!("failed to serialize header: {}", e))
}

/// Write the header line to a new state file.
///
/// Creates the file with mode 0600 on unix. The header has no seq field.
///
/// When the state file did not exist on entry, this call ALSO fsyncs the
/// parent directory after the header write so the new file's directory
/// entry is durable across a crash. Subsequent calls (which reopen an
/// existing file) skip the parent-dir fsync: the directory entry is
/// already committed and `sync_data()` is sufficient. The parent-dir
/// fsync is best-effort — some filesystems reject `O_RDONLY` directory
/// fsync with `EINVAL`; we tolerate that for parity with the existing
/// pattern in `discovery.rs`.
pub fn append_header(path: &Path, header: &StateFileHeader) -> anyhow::Result<()> {
    append_header_line(path, header)
}

/// Header-type-generic form of [`append_header`].
///
/// Same durability discipline; see that function's doc comment.
pub fn append_header_line<H: Serialize>(path: &Path, header: &H) -> anyhow::Result<()> {
    let is_first_write = !path.exists();

    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(false);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(path)
        .map_err(|e| anyhow::anyhow!("failed to open state file {}: {}", path.display(), e))?;

    let mut line = serialize_header_line(header)?;
    line.push('\n');

    file.write_all(line.as_bytes())
        .map_err(|e| anyhow::anyhow!("failed to write header to {}: {}", path.display(), e))?;

    file.sync_data()
        .map_err(|e| anyhow::anyhow!("failed to sync state file {}: {}", path.display(), e))?;

    if is_first_write {
        fsync_parent_dir(path);
    }

    Ok(())
}

/// Best-effort fsync of `path`'s parent directory. Tolerates `EINVAL`
/// on filesystems that reject `O_RDONLY` directory fsync (mirrors
/// `discovery.rs:173-183`). On success the file's directory entry is
/// durable; on failure the prior `sync_data()` on the file is still
/// the truth-of-record and the directory entry will be flushed at the
/// filesystem's next journal commit. Called by [`append_header`] only
/// when a brand-new state file was created — later appends do not
/// change the directory entry and can skip this step.
fn fsync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

/// Append one event to a session state file, auto-assigning its seq number.
///
/// Reads the file to find the last event's seq (or 0 if no events yet),
/// then appends with `max_seq + 1`. Calls `sync_data()` after every write.
///
/// Refuses, writing nothing, unless the file already exists and its first
/// line is a session header. An append is never how a log comes into being:
/// creating a session (init, session start, a batch spawn) writes the header
/// and the first events together in one atomic file. An append that
/// created the file, or extended one that had lost its header, would leave a
/// log whose first line is an event, which every reader rejects from then on
/// (koto#236, koto#200).
pub fn append_event(path: &Path, payload: &EventPayload, timestamp: &str) -> anyhow::Result<u64> {
    append_event_in::<StateFileHeader>(path, payload, timestamp)
}

/// Header-type-generic form of [`append_event`]: the first line must parse
/// as an `H`.
pub fn append_event_in<H: LogHeader>(
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
) -> anyhow::Result<u64> {
    append_event_reading::<H>(path, payload, timestamp).map(|(seq, _)| seq)
}

/// What one committed append to a session's log tells the code that runs
/// after it, all taken from the bytes the append read under its lock.
///
/// Holds no journal types: the run journal is its one reader today, but
/// nothing here knows about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitInfo {
    /// The committed event's `seq`.
    pub seq: u64,
    /// The committed event's timestamp.
    pub timestamp: String,
    /// The log as it stood before this event: the bytes the append read to
    /// find the next `seq`, moved rather than copied. When the append split
    /// a merged last line first, these are the split bytes, so every event
    /// in them has a line of its own; when it cut an unfinished one off,
    /// these are the bytes with the mark in its place.
    pub prior_log: String,
}

impl CommitInfo {
    /// The `seq` of the event that opened the visit the log was in before
    /// this event, by [`visit_start`]'s rule; `None` for a log with no state
    /// entry. Computed from [`prior_log`](Self::prior_log) on each call, so
    /// a commit nobody asks about pays nothing for it.
    pub(crate) fn prior_visit_seq(&self) -> Option<u64> {
        visit_start(&self.prior_log)
    }

    /// The visit `payload` (the committed event) belongs to: its own `seq`
    /// when it opens a visit itself, otherwise the visit the log was in.
    pub(crate) fn visit_seq_for(&self, payload: &EventPayload) -> Option<u64> {
        if opens_visit(payload) {
            Some(self.seq)
        } else {
            self.prior_visit_seq()
        }
    }
}

/// [`append_event`], returning what the append read as well as the `seq` it
/// took (see [`CommitInfo`]). Writes exactly what [`append_event`] writes.
pub(crate) fn append_event_tracked(
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
) -> anyhow::Result<CommitInfo> {
    let (seq, prior_log) = append_event_reading::<StateFileHeader>(path, payload, timestamp)?;
    Ok(CommitInfo {
        seq,
        timestamp: timestamp.to_string(),
        prior_log,
    })
}

/// The one append: returns the `seq` taken and the log's bytes as read
/// under the lock, before the new line.
fn append_event_reading<H: LogHeader>(
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
) -> anyhow::Result<(u64, String)> {
    // Held from reading the last seq until the line is synced, so two
    // processes appending at once can't both take the same seq.
    let lock = AppendLock::acquire(path);
    append_under_lock::<H>(&lock, path, payload, timestamp)
}

/// [`append_event_tracked`] for a caller that already holds the log's append
/// lock through `held`, from [`hold_log_lock`]: the append runs under that
/// lock rather than taking it again, which would wait on `held` itself (see
/// [`HeldLogLock`]). Refused, writing nothing, when `held` is the lock of a
/// log other than `path`.
pub(crate) fn append_event_tracked_held(
    held: &HeldLogLock,
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
) -> anyhow::Result<CommitInfo> {
    held.check(path)
        .map_err(|e| AppendFailed::nothing_written(e.to_string()))?;
    let (seq, prior_log) =
        append_under_lock::<StateFileHeader>(&held.lock, path, payload, timestamp)?;
    Ok(CommitInfo {
        seq,
        timestamp: timestamp.to_string(),
        prior_log,
    })
}

/// The body of every append, run under the caller's `lock`, the log's append
/// lock.
fn append_under_lock<H: LogHeader>(
    lock: &AppendLock,
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
) -> anyhow::Result<(u64, String)> {
    debug_assert!(
        !matches!(payload, EventPayload::Unknown { .. }),
        "Unknown events must not be passed to append_event"
    );
    let tail = prepare_append::<H>(path)?;
    // Checked on the bytes read under the lock, so no write slips in after
    // a fence another process just appended.
    refuse_if_fenced(path, &tail.content, payload)?;
    refuse_if_session_changed(path, &tail.content, payload)?;
    refuse_if_store_mismatch(path, &tail.content, payload)?;
    let tail = tail.without_unfinished_line(path, lock)?;

    let event = Event {
        seq: tail.next_seq,
        timestamp: timestamp.to_string(),
        event_type: payload.type_name().to_string(),
        payload: payload.clone(),
        idempotency_hash: None,
    };
    write_event_line::<H>(lock, path, &event, tail.unterminated)?;

    Ok((tail.next_seq, tail.content))
}

/// Append `event` to the log at `path` as one line, in one write, and sync it.
///
/// The line and its newline go out in a single `write_all` of one buffer.
/// Written as two writes (`writeln!` on an unbuffered file issues the line and
/// the `\n` separately), a writer killed between them -- a timed-out action's
/// process group gets SIGKILL -- leaves a line with no terminator, and the next
/// append lands on the same line (koto#419). `unterminated` is the log's own
/// last line lacking its newline, from a writer that died that way before this
/// fix: the buffer then starts with the missing `\n`, so this event still gets
/// a line of its own.
///
/// A write to a session's log that stops part way is taken back at once, when
/// `lock` is really held ([`take_back`]), still under that lock. The error says
/// that the event is missing, so the log gets no mark for it. A newline
/// supplied to the line before stays.
///
/// A failure is an [`AppendFailed`], which says what it left in the log.
fn write_event_line<H: LogHeader>(
    lock: &AppendLock,
    path: &Path,
    event: &Event,
    unterminated: bool,
) -> anyhow::Result<()> {
    // No `create`: if the log disappeared since it was read, the open fails
    // rather than starting a new, headerless one.
    let file = OpenOptions::new().append(true).open(path).map_err(|e| {
        AppendFailed::nothing_written(format!(
            "failed to open state file {}: {}",
            path.display(),
            e
        ))
    })?;
    let start = file
        .metadata()
        .map(|m| m.len())
        .ok()
        .filter(|_| H::CUTS_UNFINISHED_LINE && lock.is_held());
    let buf = event_buffer(event, unterminated)?;
    let mut out = StopsMidLine {
        file: &file,
        at: crate::test_hold::file_in(LOG_LINE_HOLD_ENV),
    };
    write_event_to(&mut out, &buf, unterminated).map_err(|e| {
        // One event, so what is left of its line once the piece is off is
        // nothing.
        let taken_back = e.left == LogLeft::Unfinished
            && start.is_some_and(|start| take_back(&file, start, &buf, e.taken).is_ok());
        AppendFailed {
            left: if taken_back {
                LogLeft::Appendable
            } else {
                e.left
            },
            message: format!("failed to write event to {}: {}", path.display(), e.error),
        }
    })?;
    sync_event_line(&file).map_err(|e| AppendFailed {
        left: LogLeft::Whole,
        message: format!("failed to sync state file {}: {}", path.display(), e),
    })?;
    Ok(())
}

/// A debug build's stop point ([`crate::test_hold`]) in the middle of an
/// event's line, so a test can run another command while it's half written.
const LOG_LINE_HOLD_ENV: &str = "KOTO_TEST_LOG_LINE_HOLD";

/// The log's file. With `at` set, the first write takes half of its bytes and
/// waits there.
struct StopsMidLine<'a> {
    file: &'a std::fs::File,
    at: Option<std::path::PathBuf>,
}

impl Write for StopsMidLine<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        full_disk::refuse(self.file)?;
        let Some(at) = self.at.take() else {
            return self.file.write(buf);
        };
        let taken = self.file.write(&buf[..buf.len().div_ceil(2)])?;
        crate::test_hold::wait_at(&at, "");
        Ok(taken)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// A full disk, for a unit test: a refused write puts nothing in the log and
/// still moves the log's modification time, as a full tmpfs does.
#[cfg(test)]
pub(crate) mod full_disk {
    thread_local! {
        static FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Run `f` with every write of an event's line on this thread refused.
    pub(crate) fn during<T>(f: impl FnOnce() -> T) -> T {
        struct Over;
        impl Drop for Over {
            fn drop(&mut self) {
                FULL.with(|full| full.set(false));
            }
        }
        FULL.with(|full| full.set(true));
        let _over = Over;
        f()
    }

    pub(super) fn refuse(log: &std::fs::File) -> std::io::Result<()> {
        if !FULL.with(std::cell::Cell::get) {
            return Ok(());
        }
        log.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
    }
}

/// The environment variable that makes a debug build's sync of an event's
/// line fail, so a test can reach an event that is in the log and isn't
/// confirmed on disk.
const LOG_SYNC_FAULT_ENV: &str = "KOTO_TEST_LOG_SYNC_FAULT";

fn sync_event_line(file: &std::fs::File) -> std::io::Result<()> {
    if cfg!(debug_assertions) && std::env::var_os(LOG_SYNC_FAULT_ENV).is_some() {
        return Err(std::io::Error::other(format!(
            "failed by {LOG_SYNC_FAULT_ENV}"
        )));
    }
    file.sync_data()
}

/// What an append that failed left at the end of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogLeft {
    /// Nothing of the event, and a log another append can go on.
    Appendable,
    /// Nothing of the event, and a second append may be refused too: the log
    /// holds a line that can't be read, or its last line holds two events or
    /// isn't whole, and the repair of that failed or wasn't possible. So this
    /// doesn't say that the log ends in a newline.
    Unappendable,
    /// Part of this event, as an unfinished last line.
    Unfinished,
    /// The event's whole line. What failed is its newline or its sync.
    Whole,
}

/// An append that failed, with what it left in the log.
#[derive(Debug)]
pub(crate) struct AppendFailed {
    pub(crate) left: LogLeft,
    pub(super) message: String,
}

impl AppendFailed {
    /// A failure that comes before anything is written to the log.
    fn nothing_written(message: String) -> Self {
        AppendFailed {
            left: LogLeft::Appendable,
            message,
        }
    }
}

impl std::fmt::Display for AppendFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppendFailed {}

/// Counts the bytes `inner` took, which a `write_all` that failed doesn't
/// say.
struct Counted<'a, W> {
    inner: &'a mut W,
    taken: usize,
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.taken += n;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Cut a write that stopped off the end of the log: `buf` went to `file` from
/// offset `start` on, and `taken` bytes of it are there. The caller holds the
/// log's append lock.
///
/// The log is cut to the end of the last line `buf` finished, not to `start`:
/// a push reads the log without the lock, so a finished line may be in the
/// bucket already, and its `seq` must not come back with other content. A
/// whole line that lacks only its newline stays too. Returns how many bytes of
/// `buf` are left, so a caller that wrote several lines can tell which are in.
///
/// Refused when the log doesn't end where the write did: then the bytes at its
/// end aren't only this write's.
fn take_back(file: &std::fs::File, start: u64, buf: &str, taken: usize) -> std::io::Result<usize> {
    if file.metadata()?.len() != start + taken as u64 {
        return Err(std::io::Error::other("the log holds other bytes too"));
    }
    let bytes = buf.as_bytes();
    let finished = bytes[..taken]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    if finished == taken || bytes.get(taken) == Some(&b'\n') {
        return Ok(taken);
    }
    file.set_len(start + finished as u64)?;
    file.sync_data()?;
    Ok(finished)
}

/// A write that stopped, with how much of its buffer the log took.
#[derive(Debug)]
struct Stopped {
    left: LogLeft,
    taken: usize,
    error: std::io::Error,
}

/// The bytes that append `event`: its line and newline, and before them the
/// newline an `unterminated` last line lacks.
fn event_buffer(event: &Event, unterminated: bool) -> Result<String, AppendFailed> {
    let line = crate::engine::step_home::event_line(event)
        .map_err(|e| AppendFailed::nothing_written(format!("failed to serialize event: {}", e)))?;
    let mut buf = String::with_capacity(line.len() + 2);
    if unterminated {
        buf.push('\n');
    }
    buf.push_str(&line);
    buf.push('\n');
    Ok(buf)
}

/// Write one event's [`event_buffer`] to `w`, in one `write_all`. Separate
/// from the open so a test can count the writes.
fn write_event_to(w: &mut impl Write, buf: &str, unterminated: bool) -> Result<(), Stopped> {
    let lead = usize::from(unterminated);
    let mut counted = Counted { inner: w, taken: 0 };
    counted.write_all(buf.as_bytes()).map_err(|error| Stopped {
        // The newline before the event ends the line before it.
        left: match counted.taken.saturating_sub(lead) {
            0 => LogLeft::Appendable,
            n if n < buf.len() - lead - 1 => LogLeft::Unfinished,
            _ => LogLeft::Whole,
        },
        taken: counted.taken,
        error,
    })
}

#[cfg(test)]
mod single_write_tests {
    use super::*;
    use crate::engine::types::{Event, EventPayload};

    /// Accepts every write whole and keeps each call's bytes apart.
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl Write for Writes {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.push(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn event() -> Event {
        let payload = EventPayload::ContextAdded {
            key: "k".to_string(),
            hash: "0".repeat(64),
            size: 1,
            writer: None,
        };
        Event {
            seq: 7,
            timestamp: "2025-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    /// One state-log event goes out in exactly one write: the whole line
    /// and its newline, never the line in pieces or the newline on its own
    /// (koto#419, koto#728).
    #[test]
    fn an_event_line_goes_out_in_one_write() {
        let event = event();
        let line = serde_json::to_string(&event).unwrap();
        for (unterminated, want) in [(false, format!("{line}\n")), (true, format!("\n{line}\n"))] {
            let mut w = Writes::default();
            let buf = event_buffer(&event, unterminated).unwrap();
            write_event_to(&mut w, &buf, unterminated).unwrap();
            assert_eq!(
                w.0.len(),
                1,
                "unterminated={unterminated}: {} writes: {:?}",
                w.0.len(),
                w.0.iter()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .collect::<Vec<_>>()
            );
            assert_eq!(String::from_utf8_lossy(&w.0[0]), want);
        }
    }

    /// Takes `room` bytes and then fails, as a disk that fills up does.
    struct Room(usize);

    impl Write for Room {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::other("no room"));
            }
            let n = buf.len().min(self.0);
            self.0 -= n;
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A write that stops part way says what of the event is in the log. The
    /// newline that ends an earlier line is no part of it, and an event that
    /// lacks only its own newline is whole.
    #[test]
    fn a_write_that_stops_says_what_it_left() {
        assert_stops_say_what_they_left(&event());
    }

    /// The same for a step, whose line names the koto home after everything
    /// the event serializes to. Run in a process of its own, since naming the
    /// home is a setting of the whole process.
    #[test]
    fn a_step_s_write_that_stops_says_what_it_left() {
        use crate::engine::step_home;

        const INNER: &str = "KOTO_TEST_STEP_WRITE_INNER";
        if std::env::var_os(INNER).is_none() {
            let root = tempfile::tempdir().unwrap();
            let name = "a_step_s_write_that_stops_says_what_it_left";
            let module = module_path!().split_once("::").unwrap().1;
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{module}::{name}")])
                .env(INNER, "1")
                .env(crate::koto_home::KOTO_HOME_ENV, root.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{stdout}");
            assert!(stdout.contains("1 passed"), "{stdout}");
            return;
        }

        step_home::make_ids();
        let payload = EventPayload::Rewound {
            from: "b".to_string(),
            to: "a".to_string(),
            rationale: None,
            opens_epoch: None,
        };
        let step = Event {
            event_type: payload.type_name().to_string(),
            payload,
            ..event()
        };
        let line: serde_json::Value =
            serde_json::from_str(&step_home::event_line(&step).unwrap()).unwrap();
        assert!(line[step_home::HOME_ID].is_string(), "{line}");
        assert!(line[step_home::HOME_MACHINE].is_string(), "{line}");
        assert_stops_say_what_they_left(&step);
    }

    /// A buffer of two lines that stopped anywhere is cut to the end of the
    /// last line it finished, and never into what the log held before.
    #[test]
    fn a_write_of_two_lines_is_taken_back_to_the_last_finished_one() {
        let before = "{\"header\":1}\n";
        let (one, two) = ("{\"seq\":1}\n", "{\"seq\":2}\n");
        let buf = format!("{one}{two}");
        for taken in 0..=buf.len() {
            let kept = match taken {
                n if n < one.len() - 1 => 0,
                n if n == one.len() - 1 || n >= buf.len() - 1 => n,
                _ => one.len(),
            };
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), format!("{before}{}", &buf[..taken])).unwrap();
            let log = OpenOptions::new().append(true).open(file.path()).unwrap();
            let start = before.len() as u64;
            assert_eq!(take_back(&log, start, &buf, taken).unwrap(), kept);
            assert_eq!(
                std::fs::read_to_string(file.path()).unwrap(),
                format!("{before}{}", &buf[..kept]),
                "{taken} bytes went in"
            );
        }
    }

    /// Bytes after the write's own aren't its to cut.
    #[test]
    fn a_log_that_ends_in_other_bytes_is_not_cut() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "{\"se{\"seq\":7}\n").unwrap();
        let log = OpenOptions::new().append(true).open(file.path()).unwrap();
        take_back(&log, 0, "{\"seq\":1}\n", 4).unwrap_err();
        assert_eq!(
            std::fs::read_to_string(file.path()).unwrap(),
            "{\"se{\"seq\":7}\n"
        );
    }

    fn assert_stops_say_what_they_left(event: &Event) {
        let len = crate::engine::step_home::event_line(event).unwrap().len();
        for unterminated in [false, true] {
            let lead = usize::from(unterminated);
            let buf = event_buffer(event, unterminated).unwrap();
            for (room, left) in [
                (0, LogLeft::Appendable),
                (lead, LogLeft::Appendable),
                (lead + 1, LogLeft::Unfinished),
                (lead + len - 1, LogLeft::Unfinished),
                (lead + len, LogLeft::Whole),
            ] {
                let e = write_event_to(&mut Room(room), &buf, unterminated).unwrap_err();
                assert_eq!(e.left, left, "unterminated={unterminated}, room={room}");
                assert_eq!(e.taken, room);
                assert_eq!(e.error.to_string(), "no room");
            }
            write_event_to(&mut Room(lead + len + 1), &buf, unterminated).unwrap();
        }
    }
}

#[cfg(test)]
mod unreadable_log_tests {
    use super::*;

    /// Bytes that aren't UTF-8 in any line refuse the append, and nothing of
    /// the event is in the log.
    #[test]
    fn a_log_that_is_not_utf8_refuses_the_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        for log in [
            &b"{}\n{\"seq\":1,\"note\":\"caf\xc3"[..],
            &b"{}\n{\"seq\":1,\"note\":\"caf\xc3\n"[..],
            &b"{}\n{\"seq\":1,\"note\":\"caf\xc3\"}\n{\"seq\":2}\n"[..],
        ] {
            std::fs::write(&path, log).unwrap();
            let e = text_for_append(&path, log.to_vec()).unwrap_err();
            let text = String::from_utf8_lossy(log);
            assert_eq!(
                e.to_string(),
                format!(
                    "failed to read state file {}: stream did not contain valid UTF-8",
                    path.display()
                ),
                "{text}"
            );
            let failed = e.downcast_ref::<AppendFailed>();
            assert_eq!(
                failed.map(|f| f.left),
                Some(LogLeft::Unappendable),
                "{text}"
            );
        }
    }
}

/// Outcome of an idempotent append.
///
/// Distinguishes "this call wrote a new event" from "this call observed
/// a prior identical event and short-circuited". Both return the
/// authoritative seq number the caller should reference; only
/// [`AppendOutcome::Written`] increments the on-disk event count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// A new event was appended at the returned seq. The file gained
    /// one line and one fsync.
    Written { seq: u64 },
    /// An identical prior event was found via the idempotency hash;
    /// no write or fsync occurred. The returned seq points at the
    /// prior event so the caller can reference it.
    Idempotent { seq: u64 },
}

impl AppendOutcome {
    /// Return the seq number regardless of whether a write occurred.
    pub fn seq(&self) -> u64 {
        match self {
            AppendOutcome::Written { seq } | AppendOutcome::Idempotent { seq } => *seq,
        }
    }
}

/// Compute the SHA-256 hex digest of canonical-JSON serialization of
/// `(state_name, payload)`.
///
/// "Canonical" means: serde-serialize the tuple, parse the result as a
/// [`serde_json::Value`], recursively sort all object keys, then
/// re-serialize without whitespace. Two payloads that differ only in
/// key order or whitespace produce identical hashes, matching the R17
/// idempotency contract.
///
/// `state_name` is included alongside the payload so identical payloads
/// at different states do not short-circuit each other. For payload
/// variants whose serialized form already embeds a `state` field, this
/// is redundant-but-defensive; for payloads with no `state` (e.g.
/// `WorkflowInitialized`, `IntentUpdated`), the explicit `state_name`
/// preserves the hash-domain contract.
pub fn idempotency_hash(state_name: &str, payload: &EventPayload) -> String {
    let payload_value = serde_json::to_value(payload).expect("EventPayload is always serializable");
    let domain = serde_json::json!({
        "state_name": state_name,
        "payload": payload_value,
    });
    let canonical = canonicalize_json(domain);
    let serialized = serde_json::to_string(&canonical).expect("canonical JSON is serializable");
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    hex::encode(hasher.finalize())
}

/// Recursively sort object keys in a [`serde_json::Value`] so the
/// re-serialized form is deterministic regardless of input key order.
///
/// Arrays preserve their order (semantic). Objects are rebuilt with
/// sorted keys (canonicalization).
fn canonicalize_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut sorted: std::collections::BTreeMap<String, serde_json::Value> =
                std::collections::BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k, canonicalize_json(v));
            }
            // BTreeMap iterates in sorted key order; build a
            // serde_json::Map from the sorted entries.
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(canonicalize_json).collect())
        }
        other => other,
    }
}

/// Append an event with idempotency-hash short-circuit semantics.
///
/// Behavior depends on `hash`:
///
/// - `None`: identical to [`append_event`]. The event is appended with no
///   hash field, and the same header check applies.
/// - `Some(h)`: scan the on-disk log for an event whose stored
///   `idempotency_hash` equals `h`.
///   - If found AND its payload bytes-equal the new payload, return
///     [`AppendOutcome::Idempotent`] with the prior seq; no write, no
///     fsync (PRD R17).
///   - If found AND its payload differs, return
///     [`EngineError::ConcurrentSubmissionConflict`] with the supplied
///     `state_name`; no write, no fsync (PRD OQ8).
///   - If not found, append a new event with `idempotency_hash: Some(h)`
///     and return [`AppendOutcome::Written`].
///
/// The hash-vs-payload bytes-equal check is belt-and-suspenders: SHA-256
/// preimage collisions are cryptographically negligible, but if a future
/// schema change makes the hash domain narrower than the payload (an
/// unintended regression) the bytes-equal check catches it.
///
/// Concurrent identical retries are serialized via [`acquire_state_flock`]
/// so the race-condition AC (N=32 concurrent identical retries → 1
/// event on disk) holds. The flock guards the read-then-write window;
/// readers outside this path are unaffected.
pub fn append_event_idempotent(
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
    state_name: &str,
    hash: Option<&str>,
) -> anyhow::Result<AppendOutcome> {
    append_event_idempotent_in::<StateFileHeader>(path, payload, timestamp, state_name, hash)
}

/// Header-type-generic form of [`append_event_idempotent`]. Like
/// [`append_event_in`], it refuses a log whose first line isn't an `H`.
pub fn append_event_idempotent_in<H: LogHeader>(
    path: &Path,
    payload: &EventPayload,
    timestamp: &str,
    state_name: &str,
    hash: Option<&str>,
) -> anyhow::Result<AppendOutcome> {
    debug_assert!(
        !matches!(payload, EventPayload::Unknown { .. }),
        "Unknown events must not be passed to append_event_idempotent"
    );

    // No hash → fall back to the non-idempotent path.
    let Some(h) = hash else {
        let seq = append_event_in::<H>(path, payload, timestamp)?;
        return Ok(AppendOutcome::Written { seq });
    };

    // Take an exclusive lock on the state file for the duration of the
    // read-then-write window. The lock file is the same as the state
    // file; concurrent readers via `read_events` do NOT take a lock and
    // are unaffected (advisory).
    let _guard = acquire_state_flock(path)?;
    // The append lock every append path shares, held through the seq read,
    // the scan and the write, so a plain `append_event` from another process
    // can't take the seq this append is about to use.
    let lock = AppendLock::acquire(path);

    // Check the header first, so a log that is missing, empty or headerless
    // is refused whether or not the scan below finds a prior event. Doing it
    // after the scan would let an idempotent hit report success on a log no
    // reader can parse. The scan below reads the bytes this read returns,
    // under the lock taken above.
    let tail = prepare_append::<H>(path)?;
    refuse_if_fenced(path, &tail.content, payload)?;
    refuse_if_session_changed(path, &tail.content, payload)?;

    // Scan for a prior event with the same hash. A malformed line in the
    // middle of the log is skipped, the way `read_events` skips it. A
    // malformed *final* line has been dealt with by this point: the read
    // above split it if it held merged events, left it out if it's the
    // unfinished line of a session's log, and failed otherwise, since it
    // parses that line to work out the next seq. The request store repairs a
    // torn tail itself before it appends. Line 1 is the header, checked
    // above, so events start at line 2 (1-indexed).
    for line in tail.content.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let prior_hash = parsed.get("idempotency_hash").and_then(|v| v.as_str());
        if prior_hash != Some(h) {
            continue;
        }
        let prior_seq = parsed
            .get("seq")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| anyhow::anyhow!("prior event missing seq"))?;
        // Bytes-equal payload check (belt-and-suspenders).
        let prior_payload = parsed
            .get("payload")
            .ok_or_else(|| anyhow::anyhow!("prior event missing payload"))?;
        let new_payload_value =
            serde_json::to_value(payload).expect("EventPayload is always serializable");
        if prior_payload == &new_payload_value {
            return Ok(AppendOutcome::Idempotent { seq: prior_seq });
        } else {
            return Err(EngineError::ConcurrentSubmissionConflict {
                session_id: extract_session_id_from_path(path),
                state_name: state_name.to_string(),
            }
            .into());
        }
    }

    // No prior hash hit → append a new event with the hash stored.
    let tail = tail.without_unfinished_line(path, &lock)?;
    let next_seq = tail.next_seq;
    let event = Event {
        seq: next_seq,
        timestamp: timestamp.to_string(),
        event_type: payload.type_name().to_string(),
        payload: payload.clone(),
        idempotency_hash: Some(h.to_string()),
    };
    write_event_line::<H>(&lock, path, &event, tail.unterminated)?;

    Ok(AppendOutcome::Written { seq: next_seq })
}

// Lock order. A process holding more than one of a session's locks takes
// them in this order, and the reverse only in the places named below:
// `tick.lock`, which `koto next` holds to its end, the state-file lock a
// batch tick holds, `classifier-trial.lock`, `environment.lock` or
// `decider.lock`, the context manifest lock (`ctx/manifest.lock`), the append
// lock below, `cloud-batch.lock`, then `version.lock`. `cloud-owed.lock` and
// `cloud-ctx-owed.lock` come after all of them: each is held only while its
// small record is rewritten, and no other lock is taken under it.
//
// Two places try the state-file lock with the append lock held, the reverse
// of that order: the cut of an unfinished last line, and `lock_state_file`
// when it found the lock taken. Neither waits for it there.
// `run_batch_scheduler_with` also tries the state-file lock, and may do so
// with `classifier-trial.lock` held. It doesn't wait for it either.
//
// Two places wait against the order, both for the manifest lock:
//
// - A flush holds `cloud-batch.lock` and `version.lock` when `carry_indexed`
//   waits, once for each of its two records. `CARRY_MANIFEST_WAIT` bounds each
//   wait, so both together take about 4 seconds at most. A pull under the
//   append lock gets there too, but its thread already holds the manifest
//   lock, so it doesn't wait.
// - A context write or removal that isn't batched holds `version.lock` when it
//   takes the manifest lock, unless its thread holds that already. This wait
//   has no bound of its own, but whoever holds the manifest lock gives up on
//   `version.lock` after `VERSION_LOCK_WAIT`. The holder can also be waiting for
//   `cloud-batch.lock`, and that wait has no limit.

/// File name of the per-log append lock, a sidecar in the log's directory.
/// It holds no data.
pub const APPEND_LOCK_FILE: &str = "append.lock";

/// An exclusive `flock` on the sidecar [`APPEND_LOCK_FILE`] beside a log,
/// released on drop.
///
/// Every append path takes it, and only around reading the last seq, writing
/// the line and syncing it. A writer that replaces the log whole (a header
/// rewrite, a cloud pull) takes it through [`with_log_replace_lock`] and holds
/// it from reading the log to renaming the replacement over it, which is
/// longer than an append but still only file I/O. `koto context add` holds it
/// through [`hold_log_lock`] from its header check, across its store write,
/// to its append, so no replacement lands between them; on the cloud backend
/// that span includes the pull's requests and the content's upload, which is
/// why every replacement's wait is bounded. None holds it while a command
/// runs, so a gate's own `koto context get` can't wait on the tick that is
/// running it; keep slow work out from under it. It is a
/// dedicated file rather than the log itself, so it never contends with the
/// state-file lock a batch tick holds for the whole tick.
///
/// Where the lock can't be had -- no `flock` on this platform, a directory
/// the sidecar can't be created in, a filesystem that refuses the call --
/// the append proceeds unlocked, as appends did before the lock existed. A
/// wait the kernel cuts short with `EINTR` is not one of those: a signal
/// arriving while another process holds the lock retries the wait, so a
/// signal can't let an append through unlocked.
pub(super) struct AppendLock {
    #[cfg(unix)]
    _file: Option<std::fs::File>,
}

impl AppendLock {
    /// Whether the lock is really held, rather than one that couldn't be had.
    pub(super) fn is_held(&self) -> bool {
        #[cfg(unix)]
        return self._file.is_some();
        #[cfg(not(unix))]
        false
    }

    #[cfg(unix)]
    fn acquire(log: &Path) -> Self {
        use std::os::fd::AsRawFd;
        let Some(dir) = log.parent() else {
            return AppendLock { _file: None };
        };
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(APPEND_LOCK_FILE))
        {
            Ok(f) => f,
            Err(_) => return AppendLock { _file: None },
        };
        loop {
            // SAFETY: `fd` is borrowed from `file`, which outlives the call.
            let ret = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if ret == 0 {
                return AppendLock { _file: Some(file) };
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return AppendLock { _file: None };
            }
        }
    }

    #[cfg(not(unix))]
    fn acquire(_log: &Path) -> Self {
        AppendLock {}
    }

    /// [`acquire`](Self::acquire) with the wait bounded by `wait`: `None`
    /// when another process still holds the lock once `wait` has passed.
    /// Where the lock can't be had at all, the fallback is the one
    /// `acquire` takes: an unlocked guard.
    #[cfg(unix)]
    pub(super) fn acquire_within(log: &Path, wait: std::time::Duration) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let Some(dir) = log.parent() else {
            return Some(AppendLock { _file: None });
        };
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(APPEND_LOCK_FILE))
        {
            Ok(f) => f,
            Err(_) => return Some(AppendLock { _file: None }),
        };
        match crate::engine::jsonl_append::lock_exclusive(
            file.as_raw_fd(),
            Some(wait),
            std::time::Instant::now(),
        ) {
            Ok(()) => Some(AppendLock { _file: Some(file) }),
            Err(e) if crate::engine::jsonl_append::lock_timeout(&e).is_some() => None,
            Err(_) => Some(AppendLock { _file: None }),
        }
    }

    #[cfg(not(unix))]
    pub(super) fn acquire_within(_log: &Path, _wait: std::time::Duration) -> Option<Self> {
        Some(AppendLock {})
    }
}

// ===== Whole-log replacement =====

/// How long a writer that replaces a whole state log (a header rewrite, a
/// cloud pull) waits for the log's append lock before it gives up with
/// [`StateLogBusy`], having written nothing.
pub const LOG_REPLACE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A writer that replaces a whole state log could not take the log's append
/// lock within its wait: another process was writing the log. Nothing was
/// written, and running the command again is safe.
#[derive(Debug)]
pub struct StateLogBusy {
    path: std::path::PathBuf,
    waited: std::time::Duration,
}

impl std::fmt::Display for StateLogBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "state log {} is busy: another koto process is writing it (waited {} ms); \
             nothing was written, run the command again",
            self.path.display(),
            self.waited.as_millis()
        )
    }
}

impl std::error::Error for StateLogBusy {}

impl StateLogBusy {
    /// The log at `path` stayed busy for `waited`: for a writer whose wait
    /// ran out on a lock it takes before the append lock, as
    /// `koto context add` takes the session's manifest lock.
    pub(crate) fn new(path: std::path::PathBuf, waited: std::time::Duration) -> Self {
        StateLogBusy { path, waited }
    }
}

/// The [`StateLogBusy`] `e` failed with, whatever context was added to it.
pub fn state_log_busy(e: &anyhow::Error) -> Option<&StateLogBusy> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<StateLogBusy>())
}

/// Run `f` holding the append lock of the log at `path`, the same sidecar
/// lock every append takes, waiting for it at most `wait`.
///
/// For a writer that reads the log and then replaces it whole: with the lock
/// held from the read to the replace, an append can't land in between and be
/// dropped by the replacement. A lock still held elsewhere once `wait` has
/// passed is [`StateLogBusy`], and `f` doesn't run. Where the lock can't be
/// had at all, `f` runs unlocked, as an append does.
///
/// `f` must not append to this log or take this lock again (see
/// [`HeldLogLock`]). A caller that already holds the lock runs its
/// replacement through [`with_held_log_lock`] instead.
pub fn with_log_replace_lock<T>(
    path: &Path,
    wait: std::time::Duration,
    f: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let _held = hold_log_lock(path, wait)?;
    f()
}

/// [`with_log_replace_lock`] for a caller that already holds the lock of the
/// log at `path` through `held`: `f` runs under it, with no second
/// acquisition. Refused, running nothing, when `held` locks another log.
pub fn with_held_log_lock<T>(
    held: &HeldLogLock,
    path: &Path,
    f: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    held.check(path)?;
    f()
}

/// The append lock of one log, held by this process until the guard is
/// dropped, for a caller that runs several steps on the log (a check, a
/// write elsewhere, an append) and must keep every other writer of it out
/// until the last one.
///
/// The steps take the guard rather than the lock. The lock belongs to the
/// open file, so a second acquisition in this process, on a file of its own,
/// waits on this one: an append's wait has no bound and never returns, and a
/// bounded wait runs out as [`StateLogBusy`]. Steps under the guard append
/// through [`append_event_tracked_held`] and replace the log through
/// [`with_held_log_lock`].
pub struct HeldLogLock {
    path: std::path::PathBuf,
    lock: AppendLock,
}

impl HeldLogLock {
    /// The log whose lock this is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Refuse a step on a log other than the one this guard locks: it would
    /// run unlocked while looking locked.
    fn check(&self, path: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.path == path,
            "internal error: the append lock held is that of {}, not of {}",
            self.path.display(),
            path.display()
        );
        Ok(())
    }
}

/// Take the append lock of the log at `path`, the same sidecar lock every
/// append takes, waiting for it at most `wait`, and hold it until the guard
/// is dropped. A lock still held elsewhere once `wait` has passed is
/// [`StateLogBusy`], with nothing done. Where the lock can't be had at all
/// (no `flock`, or no directory to put the sidecar in), the guard holds
/// nothing and the steps under it run unlocked, as an append does.
pub fn hold_log_lock(path: &Path, wait: std::time::Duration) -> anyhow::Result<HeldLogLock> {
    let started = std::time::Instant::now();
    let Some(lock) = AppendLock::acquire_within(path, wait) else {
        return Err(StateLogBusy {
            path: path.to_path_buf(),
            waited: started.elapsed(),
        }
        .into());
    };
    Ok(HeldLogLock {
        path: path.to_path_buf(),
        lock,
    })
}

/// [`hold_log_lock`] waiting as long as it takes, as a plain append waits:
/// for an append path with other work to do under the lock before the line
/// goes in.
pub(crate) fn hold_log_lock_blocking(path: &Path) -> HeldLogLock {
    HeldLogLock {
        path: path.to_path_buf(),
        lock: AppendLock::acquire(path),
    }
}

/// Replace the log at `path` with `bytes`: written to a temp file beside it,
/// synced, then renamed over it, so a reader never finds it truncated or
/// half written, and a write that fails leaves the log as it was. The folder
/// isn't synced: after a power loss the log can be the one that was replaced.
/// Call it under [`with_log_replace_lock`].
pub fn replace_log_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    publish_log(stage_log(path, bytes)?, path)
}

/// Where [`stage_log`] puts the new file.
pub(super) fn staged_log(path: &Path) -> std::path::PathBuf {
    path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("state"),
        std::process::id()
    ))
}

/// The first half of [`replace_log_bytes`]: the new file, written and synced
/// beside the log.
pub(super) fn stage_log(path: &Path, bytes: &[u8]) -> anyhow::Result<StagedFile> {
    let tmp = staged_log(path);
    stage(path, &tmp, bytes, FileMode::Private, Flush::Content)
        .map_err(|e| anyhow::anyhow!("failed to write {}: {}", tmp.display(), e))
}

/// The second half of [`replace_log_bytes`]: the rename, without a sync of the
/// folder. [`tail_cut::cut`] makes that itself, since it warns when it fails.
pub(super) fn publish_log(staged: StagedFile, path: &Path) -> anyhow::Result<()> {
    staged.publish().map_err(|e| {
        anyhow::anyhow!(
            "failed to rename {} -> {}: {}",
            staged_log(path).display(),
            path.display(),
            e
        )
    })
}

/// Replace the header of the session log at `path` with what `mutate` makes
/// of it, and keep every event. The log's append lock is held through `held`,
/// so no append lands between the read and the replacement.
///
/// An unfinished last line is cut off in the same replacement, as an append
/// cuts it ([`tail_cut`]): a newline after it would make it a finished line
/// that nothing can read.
pub(crate) fn rewrite_log_header(
    held: &HeldLogLock,
    path: &Path,
    mutate: impl FnOnce(StateFileHeader) -> StateFileHeader,
) -> anyhow::Result<()> {
    held.check(path)?;
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read state file {}", path.display()))?;
    let (content, cut) = match tail_cut::find(&bytes, path) {
        Some(found) => (found.kept, Some((found.after_seq, found.bytes))),
        None => {
            let content = String::from_utf8(bytes)
                .with_context(|| format!("failed to read state file {}", path.display()))?;
            (content, None)
        }
    };
    anyhow::ensure!(
        !content.is_empty(),
        "state file {} is empty",
        path.display()
    );
    let (header, events) = content.split_once('\n').unwrap_or((&content, ""));
    let header: StateFileHeader = serde_json::from_str(header)
        .with_context(|| format!("failed to parse header from {}", path.display()))?;
    let mut new = serialize_header_line(&mutate(header))?;
    new.push('\n');
    new.push_str(events);
    // A whole event that lacks only its newline gets it.
    if !new.ends_with('\n') {
        new.push('\n');
    }
    match cut {
        Some((after_seq, bytes)) => Ok(tail_cut::cut(path, &held.lock, &mut new, after_seq, bytes)
            .map_err(AppendFailed::from)?),
        None => replace_log_bytes(path, new.as_bytes()),
    }
}

/// What [`cut_unfinished_line`] cut off a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct TailCut {
    pub bytes: usize,
    /// The seq of the last event before the cut.
    pub after_seq: u64,
}

/// Whether the session log at `path` ends in an unfinished line that a write
/// would cut off. Only a look: a writer may be about to finish that line. A
/// log that isn't there ends in none.
pub(crate) fn has_unfinished_line(path: &Path) -> Result<bool, LogNotRead> {
    unfinished_line(path).map(|found| found.is_some())
}

/// The unfinished line [`has_unfinished_line`] looks for: what cutting it off
/// now would report.
pub(crate) fn unfinished_line(path: &Path) -> Result<Option<TailCut>, LogNotRead> {
    match read_unless_newline_ends(path) {
        Ok(bytes) => Ok(bytes
            .and_then(|bytes| tail_cut::find(&bytes, path))
            .map(|found| TailCut {
                bytes: found.bytes,
                after_seq: found.after_seq,
            })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(LogNotRead {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The bytes of the log at `path`, or `None` when its last one is a newline:
/// then its last line is finished, and one byte says so.
fn read_unless_newline_ends(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.len() > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last == *b"\n" {
            return Ok(None);
        }
        file.rewind()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// A session log that is there and can't be read, so how it ends is unknown.
#[derive(Debug)]
pub(crate) struct LogNotRead {
    path: std::path::PathBuf,
    source: std::io::Error,
}

impl std::fmt::Display for LogNotRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "failed to read the log {}: {}",
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for LogNotRead {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Cut the unfinished last line off the session log at `path` and leave its
/// mark, as an append does before it writes, with no event of its own to
/// write. `None` when the log ends in no such line, which changes nothing.
/// What refuses an append refuses the cut, and leaves the log as it was. For
/// `koto session flush` the command's own store guard refuses first; the
/// check here holds for any other caller.
pub(crate) fn cut_unfinished_line(
    held: &HeldLogLock,
    path: &Path,
) -> anyhow::Result<Option<TailCut>> {
    held.check(path)?;
    let Some(mut found) = tail_cut::find(&read_for_append(path)?, path) else {
        return Ok(None);
    };
    let cut = TailCut {
        bytes: found.bytes,
        after_seq: found.after_seq,
    };
    let mark = EventPayload::LogTailCut {
        bytes: cut.bytes as u64,
        after_seq: cut.after_seq,
    };
    refuse_if_fenced(path, &found.kept, &mark)?;
    refuse_if_session_changed(path, &found.kept, &mark)?;
    refuse_if_store_mismatch(path, &found.kept, &mark)?;
    tail_cut::cut(path, &held.lock, &mut found.kept, cut.after_seq, cut.bytes)?;
    Ok(Some(cut))
}

/// Test support: take the append lock of the log at `log` on a file of its
/// own, as another process would, held until the file is dropped.
#[cfg(all(test, unix))]
pub(crate) fn hold_append_lock(log: &Path) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(log.parent().unwrap().join(APPEND_LOCK_FILE))
        .unwrap();
    // SAFETY: `fd` is borrowed from `file`, which outlives the call.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

/// Test support: hold the append lock of the log at `log` for `hold` from
/// another thread, returning once it is held.
#[cfg(all(test, unix))]
pub(crate) fn hold_append_lock_for(
    log: &Path,
    hold: std::time::Duration,
) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let log = log.to_path_buf();
    let handle = std::thread::spawn(move || {
        let _lock = hold_append_lock(&log);
        tx.send(()).unwrap();
        std::thread::sleep(hold);
    });
    rx.recv().unwrap();
    handle
}

#[cfg(all(test, unix))]
mod log_replace_lock_tests {
    use super::*;
    use std::time::Duration;

    const HEADER: &str = r#"{"schema_version":1,"workflow":"wf","template_hash":"abc","created_at":"2025-01-01T00:00:00Z"}"#;

    /// A writer that replaces the log waits for the append lock, then
    /// reports the log busy, retryably, without running (koto#239).
    #[test]
    fn a_held_append_lock_makes_a_log_replacement_busy() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-wf.state.jsonl");
        std::fs::write(&log, "{}\n").unwrap();
        let held = hold_append_lock(&log);
        let mut ran = false;
        let err = with_log_replace_lock(&log, Duration::from_millis(200), || {
            ran = true;
            Ok(())
        })
        .unwrap_err();
        assert!(!ran);
        assert!(state_log_busy(&err).is_some(), "{err:#}");
        assert!(err.to_string().contains("run the command again"), "{err}");
        drop(held);
        with_log_replace_lock(&log, Duration::from_millis(200), || Ok(())).unwrap();
    }

    /// An append waits for a replacement holding the lock, then lands in the
    /// replaced log rather than in the file the replacement renamed away.
    #[test]
    fn an_append_waits_for_a_replacement_and_lands_in_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-wf.state.jsonl");
        std::fs::write(&log, format!("{HEADER}\n")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let replacer = {
            let log = log.clone();
            std::thread::spawn(move || {
                with_log_replace_lock(&log, Duration::from_secs(5), || {
                    tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(200));
                    replace_log_bytes(&log, format!("{HEADER}\n").as_bytes())
                })
                .unwrap();
            })
        };
        rx.recv().unwrap();
        let payload = EventPayload::ContextAdded {
            key: "k".to_string(),
            hash: "0".repeat(64),
            size: 1,
            writer: None,
        };
        append_event(&log, &payload, "2025-01-01T00:00:00Z").unwrap();
        replacer.join().unwrap();
        let (_, events) = read_events(&log).unwrap();
        assert_eq!(events.len(), 1);
    }

    fn context_added(key: &str) -> EventPayload {
        EventPayload::ContextAdded {
            key: key.to_string(),
            hash: "0".repeat(64),
            size: 1,
            writer: None,
        }
    }

    /// Holding a log's lock waits for another holder, then reports the log
    /// busy, retryably, as a replacement does (koto#728).
    #[test]
    fn hold_log_lock_is_busy_while_another_process_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-wf.state.jsonl");
        std::fs::write(&log, format!("{HEADER}\n")).unwrap();
        let holder = hold_append_lock_for(&log, Duration::from_millis(600));
        let err = hold_log_lock(&log, Duration::from_millis(100))
            .err()
            .expect("the lock is held elsewhere");
        assert!(state_log_busy(&err).is_some(), "{err:#}");
        assert!(err.to_string().contains("is busy"), "{err}");
        holder.join().unwrap();
        let held = hold_log_lock(&log, Duration::from_millis(100)).unwrap();
        assert_eq!(held.path(), log.as_path());
    }

    /// An append through a held guard writes one line with the next seq,
    /// without waiting on the guard, and the lock stays held until the
    /// guard is dropped.
    #[test]
    fn an_append_through_a_held_guard_takes_the_next_seq() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-wf.state.jsonl");
        std::fs::write(&log, format!("{HEADER}\n")).unwrap();
        append_event(&log, &context_added("a"), "2025-01-01T00:00:00Z").unwrap();

        let held = hold_log_lock(&log, Duration::from_millis(200)).unwrap();
        let commit =
            append_event_tracked_held(&held, &log, &context_added("b"), "2025-01-01T00:00:01Z")
                .unwrap();
        assert_eq!(commit.seq, 2);
        let replaced = with_log_replace_lock(&log, Duration::from_millis(100), || Ok(()));
        assert!(
            replaced
                .as_ref()
                .is_err_and(|e| state_log_busy(e).is_some()),
            "the guard still holds the lock: {replaced:?}"
        );
        drop(held);

        let content = std::fs::read_to_string(&log).unwrap();
        assert_eq!(content.lines().count(), 3, "{content}");
        assert!(content.ends_with('\n'));
        let (_, events) = read_events(&log).unwrap();
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
        with_log_replace_lock(&log, Duration::from_millis(100), || Ok(())).unwrap();
    }

    /// A guard is the lock of one log: an append or a replacement of another
    /// log through it is refused, with nothing written or run.
    #[test]
    fn a_held_guard_for_another_log_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("koto-wf.state.jsonl");
        let other_dir = dir.path().join("other");
        std::fs::create_dir(&other_dir).unwrap();
        let other = other_dir.join("koto-other.state.jsonl");
        std::fs::write(&log, format!("{HEADER}\n")).unwrap();
        std::fs::write(&other, format!("{HEADER}\n")).unwrap();

        let held = hold_log_lock(&log, Duration::from_millis(200)).unwrap();
        let err =
            append_event_tracked_held(&held, &other, &context_added("k"), "2025-01-01T00:00:00Z")
                .unwrap_err();
        assert!(err.to_string().contains("not of"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            format!("{HEADER}\n")
        );
        let mut ran = false;
        with_held_log_lock(&held, &other, || {
            ran = true;
            Ok(())
        })
        .unwrap_err();
        assert!(!ran);
    }
}

/// How long `koto init --supersede` waits for a predecessor's append lock
/// before it gives up with `fence_unavailable`, having written nothing.
pub const FENCE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// An append to a superseded session's log, refused with nothing written
/// (error kind `session_superseded`). `fence` is the session's own fence;
/// the CLI follows it forward to the newest session when it reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSupersededError {
    /// The session whose log refused the append.
    pub session: String,
    /// Its fence.
    pub fence: SupersedeFence,
}

impl std::fmt::Display for SessionSupersededError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A fence marked `replaced` was written by the close of a run another
        // run replaced, not by a supersede.
        let how = if self.fence.replaced {
            "replaced"
        } else {
            "superseded"
        };
        let id = if self.fence.is_replace_seal() {
            format!(
                " (session {}{})",
                self.fence.by_session_id,
                superseded_at(&self.fence)
            )
        } else {
            String::new()
        };
        write!(
            f,
            "session '{}' was {how} by '{}'{id} (session_superseded), so nothing was \
             written; continue as '{}'",
            self.session, self.fence.by, self.fence.by
        )
    }
}

impl std::error::Error for SessionSupersededError {}

/// The fields a `session_superseded` refusal prints for `fence`: the
/// successor's name and id, who wrote the fence, and for a replace seal
/// the place the successor was put at.
pub fn superseded_fields(fence: &SupersedeFence) -> serde_json::Value {
    let mut fields = serde_json::json!({
        "superseded_by": fence.by,
        "superseded_by_session_id": fence.by_session_id,
        "actor": fence.actor,
    });
    if let Some(place) = &fence.place {
        fields["place"] = serde_json::json!({"prefix": place.prefix, "name": place.name});
    }
    fields
}

/// ` at <prefix>/<name>` for a fence that names the successor's place,
/// empty otherwise.
pub fn superseded_at(fence: &SupersedeFence) -> String {
    fence
        .place
        .as_ref()
        .map(|p| format!(" at {}/{}", p.prefix, p.name))
        .unwrap_or_default()
}

/// The [`SessionSupersededError`] `e` failed with, whatever context was
/// added to it since.
pub fn session_superseded(e: &anyhow::Error) -> Option<&SessionSupersededError> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<SessionSupersededError>())
}

/// Refuse appending `payload` to a log whose bytes (`content`, read under
/// the append lock) hold a fence. A `context_read` passes: reads of a
/// superseded session keep working, and an anchored read records itself
/// in the session it read.
fn refuse_if_fenced(path: &Path, content: &str, payload: &EventPayload) -> anyhow::Result<()> {
    if matches!(payload, EventPayload::ContextRead { .. }) {
        return Ok(());
    }
    match superseded_by_in_log(content) {
        Some(fence) => Err(SessionSupersededError {
            session: extract_session_id_from_path(path),
            fence,
        }
        .into()),
        None => Ok(()),
    }
}

/// Refuse appending `payload` to a log whose header (the first line of
/// `content`, read under the append lock) carries another session id than
/// the one this process first read of the log at `path`
/// (`crate::session::id_check::check_id`): a replace put another session's
/// log there in between. A `context_read` passes, as it does
/// [`refuse_if_fenced`]: it records a read, and reads keep working.
///
/// Only `content`'s first line is read; `path` names the log whose first
/// read this process recorded, and is never opened.
fn refuse_if_session_changed(
    path: &Path,
    content: &str,
    payload: &EventPayload,
) -> anyhow::Result<()> {
    if matches!(payload, EventPayload::ContextRead { .. }) {
        return Ok(());
    }
    let line = content.lines().next().unwrap_or_default();
    crate::session::id_check::check_id(&extract_session_id_from_path(path), path, line)?;
    Ok(())
}

/// Refuse appending `payload` to a log whose header (the first line of
/// `content`, read under the append lock) records a session store other than
/// the one this process resolved (`crate::session::store_context`). A
/// `context_read` passes: reads keep working from any process. Costs no read beyond the bytes the append already holds.
fn refuse_if_store_mismatch(
    path: &Path,
    content: &str,
    payload: &EventPayload,
) -> anyhow::Result<()> {
    if matches!(payload, EventPayload::ContextRead { .. }) {
        return Ok(());
    }
    let line = content.lines().next().unwrap_or_default();
    crate::session::store_context::check_header_line(&extract_session_id_from_path(path), line)?;
    Ok(())
}

/// What [`append_supersede_fence`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FenceOutcome {
    /// The fence was appended at `seq`.
    Fenced { seq: u64 },
    /// The log already held this same fence (same successor name and
    /// session id): an earlier run of the same command wrote it.
    AlreadyOurs,
    /// The log already held a fence naming another successor, which won.
    SupersededByOther(Box<SupersedeFence>),
    /// The append lock was still held elsewhere when the wait ran out.
    /// Nothing was written.
    Unavailable,
}

/// Append `fence` to the session log at `path`, under the append lock every
/// append takes, held for this one append. The lock is waited for at most
/// `wait`; a lock still held then is [`FenceOutcome::Unavailable`] with
/// nothing written. Under the lock the log is checked for a fence again, so
/// of two successors the first append wins and the second reads it.
pub fn append_supersede_fence(
    path: &Path,
    fence: &SupersedeFence,
    timestamp: &str,
    wait: std::time::Duration,
) -> anyhow::Result<FenceOutcome> {
    let Some(lock) = AppendLock::acquire_within(path, wait) else {
        return Ok(FenceOutcome::Unavailable);
    };
    let tail = prepare_append::<StateFileHeader>(path)?;
    if let Some(existing) = superseded_by_in_log(&tail.content) {
        return Ok(
            if existing.by == fence.by && existing.by_session_id == fence.by_session_id {
                FenceOutcome::AlreadyOurs
            } else {
                FenceOutcome::SupersededByOther(Box::new(existing))
            },
        );
    }
    let tail = tail.without_unfinished_line(path, &lock)?;
    let payload = fence.to_payload();
    let event = Event {
        seq: tail.next_seq,
        timestamp: timestamp.to_string(),
        event_type: payload.type_name().to_string(),
        payload,
        idempotency_hash: None,
    };
    write_event_line::<StateFileHeader>(&lock, path, &event, tail.unterminated)?;
    Ok(FenceOutcome::Fenced { seq: tail.next_seq })
}

/// Take the exclusive lock of the state file at `path`, waiting for it. It is
/// released when the returned guard is dropped.
///
/// Used by [`append_event_idempotent`] to serialize the read-then-write
/// window so concurrent identical retries collapse to a single write
/// rather than racing past the hash scan.
///
/// # Lock order and the invariant it relies on
///
/// [`append_event_idempotent_in`] takes this lock first and the sidecar
/// [`AppendLock`] second. This is the same file
/// [`SessionBackend::lock_state_file`](crate::session::SessionBackend::lock_state_file)
/// locks for a whole batch tick, and `flock` locks belong to the open file,
/// not the process: a thread holding that tick lock that reached this
/// blocking call on the same state file would wait on itself forever. No
/// production caller does -- the only idempotent append today writes a
/// request store's log, a different file -- and nothing may start to: an
/// idempotent append to a session's state file must not run on a thread
/// holding that session's tick lock. Debug builds check this with
/// [`state_lock::held_by_this_thread`] and panic instead of hanging.
fn acquire_state_flock(path: &Path) -> anyhow::Result<state_lock::StateLock> {
    debug_assert!(
        state_lock::held_by_this_thread(path).is_none(),
        "acquire_state_flock on {} while this thread holds its lock_state_file lock \
         would deadlock",
        path.display()
    );
    state_lock::lock(path)
        .map_err(|e| anyhow::anyhow!("failed to lock state file {}: {}", path.display(), e))
}

/// Extract the session id (workflow name) from a state file path.
///
/// State files live at `<sessions_root>/<session_id>/koto-<session_id>.state.jsonl`.
/// The session id is the file's parent directory's basename. Used by
/// [`append_event_idempotent`] to populate the
/// [`EngineError::ConcurrentSubmissionConflict`] envelope; falls back to
/// `"<unknown>"` if the path doesn't follow the convention.
pub(super) fn extract_session_id_from_path(path: &Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "<unknown>".to_string())
}

/// fsync the three log files that must be durable BEFORE the
/// coordinator's `substrate_wake()` call (R19 / Issue 12 Decision 2
/// sub-question 2):
///
/// 1. The child's terminal-evidence log
/// 2. The coordinator's log (which carries the appended `ChildDispatched` event)
/// 3. The coordinator's log (which carries the appended `RequesterWoken` event)
///
/// Points 2 and 3 are the same file; the helper fsyncs it twice to
/// reflect the design's three-point discipline. The fsync of an
/// already-fsync'd file is a benign no-op on Linux/macOS.
///
/// `child_log_path` and `coord_log_path` are caller-supplied so the
/// helper can be unit-tested without a full backend; the wake-emission
/// path (Issue 15) resolves them from the backend's `session_dir(id)`.
///
/// Returns an error if either fsync fails; the wake-delivery primitive
/// must NOT be invoked when this helper returns `Err`.
pub fn fsync_wake_preconditions(
    child_log_path: &Path,
    coord_log_path: &Path,
) -> anyhow::Result<()> {
    fsync_log_file(child_log_path).map_err(|e| {
        anyhow::anyhow!(
            "fsync_wake_preconditions: child log {} fsync failed: {}",
            child_log_path.display(),
            e
        )
    })?;
    fsync_log_file(coord_log_path).map_err(|e| {
        anyhow::anyhow!(
            "fsync_wake_preconditions: coord log {} (post-ChildDispatched) fsync failed: {}",
            coord_log_path.display(),
            e
        )
    })?;
    fsync_log_file(coord_log_path).map_err(|e| {
        anyhow::anyhow!(
            "fsync_wake_preconditions: coord log {} (post-RequesterWoken) fsync failed: {}",
            coord_log_path.display(),
            e
        )
    })?;
    Ok(())
}

/// Open `path` and call `sync_all`. Missing files are NOT tolerated —
/// the caller must guarantee the log has been initialized before
/// invoking `fsync_wake_preconditions`.
fn fsync_log_file(path: &Path) -> std::io::Result<()> {
    let file = std::fs::File::open(path)?;
    file.sync_all()
}

/// What an append needs to know about the log it is about to extend, read
/// under the append lock.
struct AppendTail {
    /// The seq the appended event takes.
    next_seq: u64,
    /// The log's bytes as the append found them, or as the split of a merged
    /// last line left them.
    content: String,
    /// The log's last line has no newline: a complete event from a writer
    /// that died between writing a line and its `\n`, before appends became
    /// one write. The append supplies the newline first.
    unterminated: bool,
    /// How many bytes of an unfinished last line follow `content` in the log.
    unfinished: Option<usize>,
}

impl AppendTail {
    /// The log with its unfinished last line cut off and marked, as it has to
    /// be before the append writes. Called once nothing else refuses the
    /// append, so a refused command leaves the log as it was.
    fn without_unfinished_line(
        mut self,
        path: &Path,
        lock: &AppendLock,
    ) -> Result<Self, AppendFailed> {
        if let Some(bytes) = self.unfinished.take() {
            tail_cut::cut(path, lock, &mut self.content, self.next_seq - 1, bytes)?;
            self.next_seq += 1;
        }
        Ok(self)
    }
}

/// Read the log at `path` for an append: the seq the next event gets and the
/// bytes read, refusing a log that has no header. Usually only a read, but it
/// can write: see the split below. The caller must hold the append lock.
///
/// The file must exist and its first line must parse as an `H`. Checking
/// the header, rather than skipping line 1 unseen, is what stops an append
/// from ever producing a log koto can't read: a missing or empty file, or
/// one whose first line is an event, is refused before anything is
/// written. Skipping it unseen also made a headerless log hide its own
/// first event, so the next append reused `seq: 1` (koto#236).
///
/// Reads only the last non-empty line's seq, since in a valid file seq
/// equals line index. This avoids silently masking corruption where events
/// appear out of order.
///
/// A last line that doesn't parse fails the append, with two exceptions. An
/// unfinished one at the end of a session's log is left out of what this
/// returns, for [`AppendTail::without_unfinished_line`] to cut off. And a line
/// holding two or more well-formed events written with no newline between
/// them (koto#419), whose seqs follow the line before (the one case where
/// that line's seq is read too), is split on disk into one line per event,
/// with the log as it was kept beside it, and the append goes on (see
/// [`split_merged_last_line`]). Merged events whose seqs don't follow, or
/// whose line before can't be read, are refused and left as they are.
fn prepare_append<H: LogHeader>(path: &Path) -> anyhow::Result<AppendTail> {
    let bytes = read_for_append(path)?;
    if H::CUTS_UNFINISHED_LINE {
        if let Some(found) = tail_cut::find(&bytes, path) {
            return Ok(AppendTail {
                next_seq: found.after_seq + 1,
                content: found.kept,
                unterminated: false,
                unfinished: Some(found.bytes),
            });
        }
    }
    tail_for_append::<H>(path, text_for_append(path, bytes)?)
}

/// `bytes`, the log [`prepare_append`] read, as text. Bytes that aren't UTF-8
/// refuse every append.
fn text_for_append(path: &Path, bytes: Vec<u8>) -> anyhow::Result<String> {
    String::from_utf8(bytes).map_err(|_| {
        AppendFailed {
            left: LogLeft::Unappendable,
            message: format!(
                "failed to read state file {}: stream did not contain valid UTF-8",
                path.display()
            ),
        }
        .into()
    })
}

/// The read [`prepare_append`] starts with: the log's bytes, or an error
/// naming a log that doesn't exist. Each error is an [`AppendFailed`] that
/// says nothing about the next append.
fn read_for_append(path: &Path) -> anyhow::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(AppendFailed::nothing_written(format!(
                "state file {} does not exist, so nothing was appended; a session's log is written when the session is created, never by an append",
                path.display()
            ))
            .into())
        }
        Err(e) => Err(AppendFailed::nothing_written(format!(
            "failed to read state file {}: {}",
            path.display(),
            e
        ))
        .into()),
    }
}

/// The rest of [`prepare_append`], on the bytes it read.
fn tail_for_append<H: LogHeader>(path: &Path, content: String) -> anyhow::Result<AppendTail> {
    let AppendPlan {
        next_seq,
        unterminated,
        merged,
    } = plan_append::<H>(&content, path).map_err(|e| refused_by_log(e, LogLeft::Unappendable))?;
    let Some(merged) = merged else {
        return Ok(AppendTail {
            next_seq,
            content,
            unterminated,
            unfinished: None,
        });
    };
    let content = split_merged_last_line(
        path,
        &content,
        merged.offset,
        merged.line_number,
        &merged.pieces,
    )
    // Deliberately cautious: a split that only had no room for its backup
    // would go through later, but one that failed part way may not, so the
    // error promises neither.
    .map_err(|e| refused_by_log(e, LogLeft::Unappendable))?;
    Ok(AppendTail {
        next_seq,
        content,
        unterminated: false,
        unfinished: None,
    })
}

/// `e`, which refused an append for what the log holds, as an
/// [`AppendFailed`]. A log koto calls corrupted keeps the type that says so.
fn refused_by_log(e: anyhow::Error, left: LogLeft) -> anyhow::Error {
    if e.is::<EngineError>() {
        return e;
    }
    AppendFailed {
        left,
        message: format!("{e:#}"),
    }
    .into()
}

/// Split the merged last line of the log at `path`, which starts at byte
/// `offset` of `content` and holds `pieces`, into one line per event, and
/// return the log's new bytes.
///
/// The log as it was goes first to a backup beside it, named after the
/// log and the first merged seq (`<log>.seq<N>-merged.bak`), so the repair
/// can be checked or undone by hand. Each event keeps the exact text it was
/// written with. The caller holds the append lock, so no other append runs
/// in between; what was done is announced on stderr.
///
/// The split is written over the merged line in place, not by renaming a
/// new file over the log. A `koto next` holds `lock_state_file`'s `flock` on
/// the log's own inode for its whole tick, and a rename would leave that
/// lock on an orphaned inode while the next tick locked the new file at
/// once. Everything before the merged line is untouched, and the new tail is
/// written in one write. A lock-free reader that lands in the middle of it
/// sees a final line it can't parse and recovers the way it does from any
/// torn tail; a crash in the middle leaves the backup to restore from.
fn split_merged_last_line(
    path: &Path,
    content: &str,
    offset: usize,
    line_number: usize,
    pieces: &[(&str, Event)],
) -> anyhow::Result<String> {
    let mut tail = String::with_capacity(content.len() - offset + pieces.len());
    for (text, _) in pieces {
        tail.push_str(text);
        tail.push('\n');
    }

    let first_seq = pieces[0].1.seq;
    let backup = write_backup(path, content, first_seq, "merged")?;
    rewrite_tail(path, offset, &tail, "merged")?;
    let mut split = String::with_capacity(offset + tail.len());
    split.push_str(&content[..offset]);
    split.push_str(&tail);
    let seqs: Vec<u64> = pieces.iter().map(|(_, e)| e.seq).collect();
    eprintln!(
        "warning: line {} of {} held {} events written with no newline between them (seq {}); \
         split it into one line per event. The log as it was is kept at {}",
        line_number,
        path.display(),
        pieces.len(),
        join_seqs(&seqs),
        backup.display()
    );
    Ok(split)
}

/// Write `content` to a new file beside `log`, named for `first_seq` and
/// the repair it is kept for (`kind`: `merged` or `torn`), and sync it.
/// Never overwrites: a name already taken gets a numeric suffix.
fn write_backup(
    log: &Path,
    content: &str,
    first_seq: u64,
    kind: &str,
) -> anyhow::Result<std::path::PathBuf> {
    let name = log
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.jsonl");
    for n in 0..100u32 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!(".{n}")
        };
        let backup = log.with_file_name(format!("{name}.seq{first_seq}-{kind}{suffix}.bak"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = match opts.open(&backup) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let repair = if kind == "torn" {
                    "trimming a torn last line"
                } else {
                    "splitting a merged line"
                };
                return Err(anyhow::anyhow!(
                    "failed to create backup {} before {repair}: {}",
                    backup.display(),
                    e
                ));
            }
        };
        file.write_all(content.as_bytes())
            .and_then(|()| file.sync_data())
            .map_err(|e| anyhow::anyhow!("failed to write backup {}: {}", backup.display(), e))?;
        return Ok(backup);
    }
    Err(anyhow::anyhow!(
        "no free backup name beside {} for seq {}",
        log.display(),
        first_seq
    ))
}

/// Write `tail` over the file at `path` from byte `offset` on, in one write,
/// cut the file to end where `tail` does, and sync it. The file keeps its
/// inode, mode and every byte before `offset`. `kind` (`merged` or `torn`)
/// names the repair in the error.
fn rewrite_tail(path: &Path, offset: usize, tail: &str, kind: &str) -> anyhow::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| anyhow::anyhow!("failed to open state file {}: {}", path.display(), e))?;
    let end = (offset + tail.len()) as u64;
    file.seek(SeekFrom::Start(offset as u64))
        .and_then(|_| file.write_all(tail.as_bytes()))
        .and_then(|()| file.set_len(end))
        .and_then(|()| file.sync_data())
        .map_err(|e| {
            let what = if kind == "torn" {
                "trim the torn last line"
            } else {
                "split the last line"
            };
            anyhow::anyhow!("failed to {what} of {}: {}", path.display(), e)
        })
}
