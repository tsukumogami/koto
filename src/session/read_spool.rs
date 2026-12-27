//! Reads of a session made by its own tick's scripts or with no reader's
//! anchor, and the pulls such reads make outside the tick, kept on this host
//! and out of the session's log (koto#428, koto#431, koto#1240,
//! DESIGN-session-retention.md Decision 5).
//!
//! A `koto context get` or `exists` logs its read as a `context_read`, so a
//! visit's reads can be folded into the run journal when the visit closes.
//! Logged into the read session's own log, a read from a shell with no
//! anchor makes the reader a writer of that session: on the cloud backend a
//! push of its whole state file for every read, from a host that may not own
//! the session (koto#412, koto#410). So such a read is appended here instead,
//! beside the session in the local store, under either backend, and never
//! pushed.
//!
//! A read by a script the session's own tick runs is appended here too,
//! unless the log has been quiet for two minutes and takes it (koto#1240).
//! Such a script may read every key many times over, and with a line in the
//! log per read a long run's log outgrew what koto reads of another
//! session. The log keeps the reads koto makes itself (a gate's, a result
//! map's, a decider's) and, so that a script that only reads doesn't make
//! its session look idle, the few of its reads that find the log quiet. It
//! also takes a script's reads that this spool drops
//! ([`takes_from_this_process`]).
//!
//! There are two writers: `koto context get` and `exists` spool these reads
//! themselves (`src/cli/context.rs`), on both backends, and the cloud
//! backend's `append_event` spools any other anchorless
//! `context_read` made outside the session's own tick, as a backstop for a
//! caller that doesn't route its reads. `koto context get` and `exists` also
//! spool a read whose reader's anchor is the session or holds it. A read
//! another agent session's anchor records of it goes into that anchor's
//! log.
//!
//! A read of a key another host changed downloads it into this host's local
//! store first, and the cloud backend records that pull as a `context_added`
//! whose writer is `sync`. The pull is the read's doing, so the same rule
//! holds (koto#431): from anything but the session's own tick it is spooled
//! here, beside the read, and the session's log and the bucket are left as
//! they were. Only this host's local mirror of the key and its sync stamp
//! change, which keeps the next read of the session current.
//!
//! The spool is `context-reads.jsonl` in the session's local directory: one
//! line per read or pull, `{"timestamp": ..., "type": "context_read" |
//! "context_added", "payload": {...}}`, an event line without a `seq`,
//! appended by whichever process read. A third type, `context_reads_sum`,
//! stands for many reads and is written only when the file is summed (see
//! below). The file is host-local: nothing uploads
//! it, and a read made on another host isn't in it. So when one visit's
//! ticks run on two hosts, the host that closes the visit doesn't count the
//! reads the other spooled; that other host journals them as late, at the
//! next visit it closes itself.
//!
//! So the spool holds `context_added` lines as well as reads, and [`read`]
//! and [`take`] skip them on purpose: their callers count every line they
//! return as a read, and a pull is what a read cost, not a read. A pull
//! stays in the file, beside the reads that made it, until the file's lines
//! are next summed or taken out.
//!
//! [`append`] is its one writer of reads, which two production call sites
//! use: the read routing of `koto context get` and `koto context exists`, on
//! either backend, and the cloud backend's `append_event` in
//! `crate::session::cloud`, for reads and pulls. The run journal's visit fold
//! (`crate::telemetry`) consumes them through [`take`]; [`read`] returns the
//! single reads the file holds now and takes nothing out.
//! A line names no session: the spool's place beside the session says
//! which, so a move that keeps reads elsewhere adds the session to the
//! line and to `read`'s arguments.
//!
//! # What keeps the file small
//!
//! The commit that ends a visit [`take`]s the reads, journals them and then
//! takes their lines out ([`Taken::clear`]). In between, a visit can read
//! without end, so the append that takes the file past [`SUM_AT`] bytes, or
//! past a multiple of it, sums the lines there: one `context_reads_sum` line
//! per state, key, reader and access, with the counts, times and hashes the
//! fold needs to write the record it would have written from the single
//! lines ([`ReadSum`]). Reads from before the last event that opened or
//! closed a visit are summed apart from the later ones, so a sum never holds
//! reads of both, unless this host's copy of the log doesn't have that event
//! yet. An older koto passes over a sum line.
//!
//! # What guards it
//!
//! - The session directory's `flock`: held by whoever takes lines out, from
//!   reading them until they are out. One process does so at a time, so no
//!   two journal the same line. A visit's end waits a second for it and
//!   otherwise leaves the lines for the next one; a sum doesn't wait.
//! - The file's own `flock`: shared for an append, exclusive for the moment
//!   in which the file is replaced. After getting it an append checks that
//!   the file is still the one at the path. A read waits at most a second for
//!   it, and then appends without it, as it does where the lock fails.
//!
//! Lines go out by a rename over the file, or its removal when nothing is
//! left, so a crash leaves the old file or the new one. Lines can stay here
//! though their records are in the journal: after a crash between the journal
//! write and the rename, when the rename fails, and when the journal took
//! only part of the batch or its flush to disk failed, which counts as not
//! written. The next visit's end then writes them again, as late. That is why
//! a late count is an upper limit. A visit's own is not: a read made from the
//! closing event on is left for the next visit. So no read is in two visits'
//! own counts when a koto that takes reads out ends every visit, on hosts
//! whose clocks agree and aren't set back.
//!
//! An older koto appends without a lock, and so does an append that couldn't
//! get it. What they wrote to the replaced file by the time of the swap is
//! carried over; a line written to that file later is lost.
//!
//! Where the session directory can't be locked (not unix, or a network file
//! system that refuses it) lines are neither summed nor taken out. A visit's
//! end still counts its own reads there, and writes none as late.

use std::borrow::Cow;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::types::EventPayload;
use crate::session::context_log::WRITER_SYNC;

/// File name of the spool inside a session's local directory.
pub const SPOOL_FILE: &str = "context-reads.jsonl";

/// The event type of a spooled read, the only lines [`read`] returns.
const CONTEXT_READ: &str = "context_read";

/// The type of a line that sums reads. A koto that doesn't know it passes
/// over it.
const READS_SUM: &str = "context_reads_sum";

/// The file the lines that stay are written to before it replaces the spool.
/// It is gone when the command returns: renamed, or removed when that fails.
/// One left by a crash is overwritten or removed the next time lines go out.
#[cfg(unix)]
const REPLACEMENT_FILE: &str = "context-reads.jsonl.tmp";

/// An append that takes the file past this many bytes, or past a multiple of
/// it, sums the file's lines: about 35,000 reads.
#[cfg(unix)]
const SUM_AT: u64 = 8 * 1024 * 1024;

/// How long an append waits for the file, and a visit's end for the
/// directory. The file is held for milliseconds, unless its holder stopped. A
/// visit's end holds the directory until its records are in the run journal,
/// which can take seconds when the journal is locked; another visit's end that
/// gives up meanwhile leaves its reads to be written as late.
#[cfg(unix)]
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// `access` of a read logged without one: such a read saw the content.
pub(crate) const DEFAULT_ACCESS: &str = "content";

/// The parts of a `context_read` payload that are counted. Strings borrow
/// from the line unless they hold an escape.
#[derive(Deserialize)]
pub(crate) struct Read<'a> {
    #[serde(borrow)]
    pub key: Cow<'a, str>,
    #[serde(borrow)]
    pub reader: Cow<'a, str>,
    #[serde(borrow)]
    pub state: Cow<'a, str>,
    pub present: bool,
    #[serde(default, borrow)]
    pub hash: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    pub access: Option<Cow<'a, str>>,
    /// The session read, on a read an anchor recorded for another session.
    /// Any value, a malformed one included, keeps the read out of the count.
    #[serde(default)]
    pub session: Option<serde::de::IgnoredAny>,
}

impl Read<'_> {
    /// This read, made at `at`, as a sum of one.
    pub(crate) fn sum(&self, at: &str) -> ReadSum {
        let seen = self
            .hash
            .as_deref()
            .filter(|_| self.present)
            .map(|hash| Seen {
                at: at.to_string(),
                hash: hash.to_string(),
            });
        ReadSum {
            state: self.state.to_string(),
            key: self.key.to_string(),
            reader: self.reader.to_string(),
            access: self.access.as_deref().unwrap_or(DEFAULT_ACCESS).to_string(),
            reads: 1,
            present: u64::from(self.present),
            first: seen.clone(),
            last: seen,
        }
    }
}

/// When a read found a value, and the value's hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub at: String,
    pub hash: String,
}

/// Reads of one key in one state by one reader with one access: the payload
/// of a [`READS_SUM`] line, and what a single read counts as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadSum {
    pub state: String,
    pub key: String,
    pub reader: String,
    pub access: String,
    pub reads: u64,
    /// How many of them found the key.
    pub present: u64,
    /// The first and last of those by time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<Seen>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Seen>,
}

impl ReadSum {
    /// Count `other`'s reads in this sum too. Of two values seen at the same
    /// time the one already here was first and `other`'s last.
    pub(crate) fn add(&mut self, other: &ReadSum) {
        self.reads += other.reads;
        self.present += other.present;
        if let Some(seen) = &other.first {
            if self.first.as_ref().is_none_or(|f| seen.at < f.at) {
                self.first = Some(seen.clone());
            }
        }
        if let Some(seen) = &other.last {
            if self.last.as_ref().is_none_or(|l| seen.at >= l.at) {
                self.last = Some(seen.clone());
            }
        }
    }
}

/// A read, or a sum of reads, with the time it or its first one was made.
pub(crate) type Timed = (String, ReadSum);

/// The reads `line` of the spool counts: `None` for a pull, a torn line or a
/// type this koto doesn't know.
fn reads_of(line: &str) -> Option<Timed> {
    #[derive(Deserialize)]
    struct Single<'a> {
        #[serde(borrow)]
        payload: Read<'a>,
    }
    #[derive(Deserialize)]
    struct Sum {
        payload: ReadSum,
    }
    let head: SpoolHead = serde_json::from_str(line).ok()?;
    let sum = match head.event_type.as_str() {
        CONTEXT_READ => {
            let read = serde_json::from_str::<Single<'_>>(line).ok()?.payload;
            if read.session.is_some() {
                return None;
            }
            read.sum(&head.timestamp)
        }
        READS_SUM => serde_json::from_str::<Sum>(line).ok()?.payload,
        _ => return None,
    };
    Some((head.timestamp, sum))
}

/// Whether `payload` may go in the spool: a read that names no other
/// session (`session` unset), or the pull a read made (a
/// `context_added` written by `sync`). A read that names the session it
/// read is an anchor's own record and goes into that anchor's log.
pub fn spooled(payload: &EventPayload) -> bool {
    match payload {
        EventPayload::ContextRead { session: None, .. } => true,
        EventPayload::ContextAdded { writer, .. } => writer.as_deref() == Some(WRITER_SYNC),
        _ => false,
    }
}

/// One spooled line as written: when it was made, and the payload the log
/// would have held.
#[derive(Serialize)]
struct SpooledRead<'a> {
    timestamp: &'a str,
    #[serde(rename = "type")]
    event_type: &'a str,
    payload: &'a EventPayload,
}

/// What every reader parses of a line first. The payload is left to the consumer,
/// which parses it as it parses a log line: `EventPayload` is untagged, so
/// only the line's `type` says which payload it is.
#[derive(Deserialize)]
struct SpoolHead {
    timestamp: String,
    #[serde(rename = "type")]
    event_type: String,
}

/// Whether [`append`] writes what this process reads of the session whose
/// local directory is `session_dir`, by the rule of
/// [`crate::session::store_context::check_session_dir`]: not for a session
/// kept in a bucket when this process resolved the local store or another
/// bucket. Such a read is of a copy only this host holds: it is served, and
/// spooling it would make the copy look current. A read by the session's own
/// tick goes to the log instead, which takes it (`src/cli/context.rs`).
pub fn takes_from_this_process(session_dir: &Path) -> bool {
    let session = session_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    crate::session::store_context::check_session_dir(session_dir, &session).is_ok()
}

/// Append `payload`, made at `timestamp`, to the spool of the session whose
/// local directory is `session_dir`. A payload [`spooled`] doesn't accept is
/// refused: an anchor's record of another session's read never goes here.
/// One from a process whose store isn't the session's is dropped without an
/// error ([`takes_from_this_process`]).
pub fn append(session_dir: &Path, timestamp: &str, payload: &EventPayload) -> anyhow::Result<()> {
    if !spooled(payload) {
        anyhow::bail!(
            "only a context_read that names no session or a sync context_added is spooled"
        );
    }
    if !takes_from_this_process(session_dir) {
        return Ok(());
    }
    let line = serde_json::to_string(&SpooledRead {
        timestamp,
        event_type: payload.type_name(),
        payload,
    })?;
    let line = format!("{}\n", line);
    let mut file = open_to_append(&session_dir.join(SPOOL_FILE))?;
    // One write of the whole line, so concurrent appenders never interleave
    // within a line.
    file.write_all(line.as_bytes())?;
    #[cfg(unix)]
    {
        // Where this line ends, not the file: appends run side by side, and
        // exactly one of them is the one that passes the multiple.
        let end = std::io::Seek::stream_position(&mut file).unwrap_or(0);
        // The lock goes with the file, before the sum asks for it.
        drop(file);
        if end.saturating_sub(line.len() as u64) / SUM_AT != end / SUM_AT {
            // The read is recorded: a sum that fails is tried again at the
            // next multiple.
            let _ = sum_lines(session_dir);
        }
    }
    Ok(())
}

/// The spool at `path`, created when missing, open for one append and locked
/// against its replacement until it is dropped. Unlocked when the lock
/// didn't come within [`LOCK_WAIT`] or can't be had at all.
fn open_to_append(path: &Path) -> std::io::Result<File> {
    #[cfg(unix)]
    if let Some(file) = open_locked(path, |file, wait| flock(file, libc::LOCK_SH, wait))? {
        return Ok(file);
    }
    open_spool(path)
}

fn open_spool(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// The spool at `path` with the lock that `lock` takes, waiting no longer
/// than it is told. `None` when the append has to do without.
#[cfg(unix)]
fn open_locked(
    path: &Path,
    lock: impl Fn(&File, std::time::Duration) -> std::io::Result<bool>,
) -> std::io::Result<Option<File>> {
    let started = std::time::Instant::now();
    while started.elapsed() < LOCK_WAIT {
        let file = open_spool(path)?;
        // An error (a file system without `flock`, say) is no reason to lose
        // the read.
        if !lock(&file, LOCK_WAIT.saturating_sub(started.elapsed())).unwrap_or(false) {
            break;
        }
        // Replaced or removed while this waited: the line belongs in the
        // file that is there now.
        if crate::session::tick_lock::still_current(&file, path) {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// Ask for `file`'s `flock` `op` every millisecond until `wait` has passed.
/// `false` when it was still held elsewhere then; a `wait` of zero asks once.
#[cfg(unix)]
fn flock(file: &File, op: libc::c_int, wait: std::time::Duration) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    let started = std::time::Instant::now();
    loop {
        // SAFETY: flock on a descriptor `file` owns, for the duration of the
        // call; it neither closes nor keeps the descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EWOULDBLOCK) => {}
            _ => return Err(err),
        }
        if started.elapsed() >= wait {
            return Ok(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The reads a [`take`] found, and the right to take their lines out.
/// Dropped without [`clear`](Taken::clear), it leaves the file as it was.
pub(crate) struct Taken {
    /// The reads in the order of their lines.
    pub reads: Vec<Timed>,
    /// The file they are in and the lines of the later reads, which stay.
    /// `None` when the session directory can't be locked.
    #[cfg(unix)]
    held: Option<(Held, String)>,
}

/// The file as a [`take`] read it, with the session directory locked.
#[cfg(unix)]
struct Held {
    path: std::path::PathBuf,
    file: File,
    /// Where the lines that were read end.
    end: u64,
    _dir: File,
}

/// Every read the spool of the session at `session_dir` holds from before
/// `until`, of whatever visit. `None` when it holds no line that can go, or
/// when another process that takes lines out of it held on for a second.
///
/// Where the directory can't be locked at all (a network file system, say),
/// the reads are returned all the same, and their lines stay.
pub(crate) fn take(session_dir: &Path, until: &str) -> Option<Taken> {
    #[cfg(unix)]
    if let Ok(held) = hold(session_dir, LOCK_WAIT) {
        let (held, text) = held?;
        let (reads, later) = split(&text, until);
        // Nothing to take out, so the file isn't written anew.
        if later.len() == text.len() {
            return None;
        }
        return Some(Taken {
            reads,
            held: Some((held, later)),
        });
    }
    let text = std::fs::read_to_string(session_dir.join(SPOOL_FILE)).ok()?;
    Some(Taken {
        reads: split(&text, until).0,
        #[cfg(unix)]
        held: None,
    })
}

/// The reads of `text` made before `until`, and the lines of the others.
fn split(text: &str, until: &str) -> (Vec<Timed>, String) {
    let (mut reads, mut later) = (Vec::new(), String::new());
    for line in text.split_inclusive('\n') {
        match reads_of(line) {
            Some((at, _)) if at.as_str() >= until => later.push_str(line),
            Some(read) => reads.push(read),
            None => {}
        }
    }
    (reads, later)
}

impl Taken {
    /// Whether [`clear`](Taken::clear) can take the lines out.
    pub(crate) fn can_clear(&self) -> bool {
        #[cfg(unix)]
        return self.held.is_some();
        #[cfg(not(unix))]
        false
    }

    /// Take the lines that were read out of the file, those that count no
    /// read included. The later reads stay, and so do lines appended since.
    pub(crate) fn clear(self) -> std::io::Result<()> {
        #[cfg(unix)]
        if let Some((held, later)) = self.held {
            return held.replace(later.as_bytes());
        }
        Ok(())
    }
}

/// Lock the session directory within `wait` and read the spool's whole
/// lines. `None` when there are none or the lock didn't come.
#[cfg(unix)]
fn hold(session_dir: &Path, wait: std::time::Duration) -> std::io::Result<Option<(Held, String)>> {
    use std::io::Read as _;
    let path = session_dir.join(SPOOL_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let dir = File::open(session_dir)?;
    if !flock(&dir, libc::LOCK_EX, wait)? {
        return Ok(None);
    }
    let mut file = match File::open(&path) {
        Ok(file) => file,
        // Its last lines went while this waited.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    bytes.truncate(bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
    if bytes.is_empty() {
        return Ok(None);
    }
    let held = Held {
        path,
        file,
        end: bytes.len() as u64,
        _dir: dir,
    };
    Ok(Some((held, String::from_utf8_lossy(&bytes).into_owned())))
}

#[cfg(unix)]
impl Held {
    /// Put `lines` where the lines that were read are, keeping what was
    /// appended since. An error leaves the file as it was.
    fn replace(mut self, lines: &[u8]) -> std::io::Result<()> {
        self.swap(lines)?;
        // The lines that were read are out by now. A line that can't be
        // carried over is lost, like one written to the old file later on.
        let _ = self.carry_over();
        Ok(())
    }

    /// The one step of [`replace`](Held::replace) that changes the file. What
    /// was appended until then is in the new file from the start, so a crash
    /// right after it loses none of it.
    fn swap(&mut self, lines: &[u8]) -> std::io::Result<()> {
        use std::io::{Read as _, Seek, SeekFrom};
        if !flock(&self.file, libc::LOCK_EX, LOCK_WAIT)? {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        // The session's directory was swapped or removed meanwhile, and the
        // file there isn't the one that was read.
        if !crate::session::tick_lock::still_current(&self.file, &self.path) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let mut kept = lines.to_vec();
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.read_to_end(&mut kept)?;
        let replacement = self.path.with_file_name(REPLACEMENT_FILE);
        if kept.is_empty() {
            // One left by a crash goes first: once the spool is gone, nothing
            // would come back for it.
            let _ = std::fs::remove_file(&replacement);
            return std::fs::remove_file(&self.path);
        }
        std::fs::write(&replacement, &kept)
            .and_then(|()| std::fs::rename(&replacement, &self.path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&replacement);
            })
    }

    /// Append what reached the replaced file after its last look: an older
    /// koto that had opened it writes without asking for the lock.
    fn carry_over(&mut self) -> std::io::Result<()> {
        use std::io::Read as _;
        let mut more = Vec::new();
        self.file.read_to_end(&mut more)?;
        if more.is_empty() {
            return Ok(());
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(&more)
    }
}

/// Sum the spool's lines in place, unless another process is taking lines
/// out: one line per state, key, reader and access, in first-read order,
/// first for the reads before the last event of the session's log that opened
/// or closed a visit, then for those since. Without a log here no visit ends
/// here either, and all of them are summed together.
#[cfg(unix)]
fn sum_lines(session_dir: &Path) -> std::io::Result<()> {
    let Some((held, text)) = hold(session_dir, std::time::Duration::ZERO)? else {
        return Ok(());
    };
    // Read after the lines, so it holds the boundary before each of them.
    let session = session_dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let log = std::fs::read(session_dir.join(crate::session::state_file_name(&session)))
        .unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let boundary = crate::telemetry::last_visit_boundary(&log).unwrap_or_default();
    let mut reads: Vec<Timed> = text.lines().filter_map(reads_of).collect();
    // Stable, so reads made at the same time keep the order of their lines.
    reads.sort_by(|a, b| a.0.cmp(&b.0));
    let mut sums: Vec<Timed> = Vec::new();
    let mut places = std::collections::HashMap::new();
    for (at, read) in reads {
        let place = (
            at.as_str() >= boundary,
            read.state.clone(),
            read.key.clone(),
            read.reader.clone(),
            read.access.clone(),
        );
        match places.entry(place) {
            std::collections::hash_map::Entry::Occupied(i) => {
                let i: usize = *i.get();
                sums[i].1.add(&read);
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(sums.len());
                sums.push((at, read));
            }
        }
    }
    let mut lines = Vec::new();
    for (timestamp, payload) in &sums {
        #[derive(Serialize)]
        struct Line<'a> {
            timestamp: &'a str,
            #[serde(rename = "type")]
            event_type: &'a str,
            payload: &'a ReadSum,
        }
        serde_json::to_writer(
            &mut lines,
            &Line {
                timestamp,
                event_type: READS_SUM,
                payload,
            },
        )?;
        lines.push(b'\n');
    }
    held.replace(&lines)
}

/// The spool's single reads, as written, that were made at or after `since` (an
/// RFC 3339 timestamp as `now_iso8601` writes it, which sorts as text), in
/// the order they were appended. A spooled pull is not a read and is left
/// out, and so is a sum of reads. A missing spool is empty; a line that
/// doesn't parse (a torn last write) is skipped. Nothing is taken out of the
/// file.
///
/// koto itself reads the spool through [`take`]; this stays public for callers
/// outside the crate, as `docs/reference/session-feed.md` describes it.
pub fn read(session_dir: &Path, since: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(session_dir.join(SPOOL_FILE)) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| {
            serde_json::from_str::<SpoolHead>(line).is_ok_and(|read| {
                read.event_type == CONTEXT_READ && read.timestamp.as_str() >= since
            })
        })
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Later than every read of these tests.
    const END: &str = "9999";

    /// A process of an older koto that had the file open when it was
    /// replaced writes to the old file, without a lock. Its line is in the new
    /// one afterwards.
    #[cfg(unix)]
    #[test]
    fn a_line_written_to_the_replaced_file_is_carried_over() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(SPOOL_FILE);
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let mut older = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let (mut held, _) = hold(dir.path(), LOCK_WAIT).unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        older.write_all(b"written late\n").unwrap();
        held.carry_over().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "written late\n");
    }

    /// A crash right after the file was replaced: what was appended since the
    /// reads were taken is in the new file already.
    #[cfg(unix)]
    #[test]
    fn the_new_file_holds_the_later_lines_from_the_start() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let (mut held, _) = hold(dir.path(), LOCK_WAIT).unwrap().unwrap();
        append(dir.path(), "2026-10-23T10:00:01.000Z", &read_payload("b")).unwrap();
        held.swap(b"").unwrap();
        let left = read(dir.path(), "");
        assert_eq!(left.len(), 1);
        assert!(left[0].contains("\"key\":\"b\""));
    }

    /// When the new file can't be written, the old one stays whole and nothing
    /// is left beside it.
    #[cfg(unix)]
    #[test]
    fn a_replacement_that_fails_leaves_only_the_old_file() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let taken = take(dir.path(), END).unwrap();
        append(dir.path(), "2026-10-23T10:00:01.000Z", &read_payload("b")).unwrap();
        // Writing through this link fails: its target's directory is missing.
        let replacement = dir.path().join(REPLACEMENT_FILE);
        std::os::unix::fs::symlink(dir.path().join("missing/file"), &replacement).unwrap();
        taken.clear().unwrap_err();
        assert!(std::fs::symlink_metadata(&replacement).is_err(), "left");
        assert_eq!(read(dir.path(), "").len(), 2);
    }

    /// A replacement left by a koto that was killed goes when the spool is
    /// emptied.
    #[cfg(unix)]
    #[test]
    fn emptying_the_file_removes_a_leftover_replacement() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let replacement = dir.path().join(REPLACEMENT_FILE);
        std::fs::write(&replacement, "half a li").unwrap();
        take(dir.path(), END).unwrap().clear().unwrap();
        assert!(!replacement.exists(), "left");
        assert!(!dir.path().join(SPOOL_FILE).exists());
    }

    /// Where the directory can't be locked, a visit's end still gets the reads
    /// and the file stays as it is.
    #[cfg(unix)]
    #[test]
    fn reads_are_counted_where_the_directory_cant_be_locked() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions. Root opens any directory.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let mode = |m| std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(m)).unwrap();
        // Its files can be reached, but the directory itself can't be opened.
        mode(0o300);
        let taken = take(dir.path(), END);
        mode(0o700);
        let taken = taken.expect("the reads are there");
        assert_eq!(taken.reads.len(), 1);
        assert!(!taken.can_clear());
        taken.clear().unwrap();
        assert_eq!(read(dir.path(), "").len(), 1);
    }

    /// Lines appended after the reads were taken stay in the file, and so
    /// does everything when the taken reads are dropped.
    #[cfg(unix)]
    #[test]
    fn only_the_lines_that_were_taken_go() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        drop(take(dir.path(), END).unwrap());
        assert_eq!(read(dir.path(), "").len(), 1);
        let taken = take(dir.path(), END).unwrap();
        assert_eq!(taken.reads.len(), 1);
        append(dir.path(), "2026-10-23T10:00:01.000Z", &read_payload("b")).unwrap();
        taken.clear().unwrap();
        let left = read(dir.path(), "");
        assert_eq!(left.len(), 1);
        assert!(left[0].contains("\"key\":\"b\""));
        take(dir.path(), END).unwrap().clear().unwrap();
        assert!(!dir.path().join(SPOOL_FILE).exists());
        assert!(take(dir.path(), END).is_none());
    }

    /// An append that waited for the file while it was replaced writes to the
    /// new one.
    #[cfg(unix)]
    #[test]
    fn an_append_that_waited_goes_to_the_file_that_is_there() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let path = dir.path().join(SPOOL_FILE);
        let file = File::open(&path).unwrap();
        assert!(flock(&file, libc::LOCK_EX, LOCK_WAIT).unwrap());
        std::thread::scope(|s| {
            let waiting = s.spawn(|| {
                append(dir.path(), "2026-10-23T10:00:01.000Z", &read_payload("b")).unwrap()
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!waiting.is_finished(), "the append waits for the file");
            std::fs::remove_file(&path).unwrap();
            drop(file);
        });
        assert_eq!(read(dir.path(), "").len(), 1);
    }

    /// Where the file system has no `flock`, an append does without the lock
    /// instead of failing, so the read is still recorded.
    #[cfg(unix)]
    #[test]
    fn a_lock_that_fails_leaves_the_append_unlocked() {
        let dir = tempfile::TempDir::new().unwrap();
        let no_flock = |_: &File, _| Err(std::io::Error::from_raw_os_error(libc::ENOLCK));
        let opened = open_locked(&dir.path().join(SPOOL_FILE), no_flock);
        assert!(opened.expect("no error").is_none());
    }

    /// Four processes append while one sums the file over and over and one
    /// takes its lines out: every read is taken once or still there. Each
    /// opens the file and the directory for itself, so threads stand for
    /// processes here.
    ///
    /// The writers go on until a sum was seen in the file, then a take returned
    /// reads, then a sum was seen again, whichever thread gets its turn when.
    /// While a sum is awaited nothing is taken, and a take's lines go out only
    /// after more reads were appended. After that each writer makes `EACH` more
    /// reads, with sums and takes as they come.
    #[cfg(unix)]
    #[test]
    fn appends_beside_sums_and_takes_lose_and_repeat_nothing() {
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        const WRITERS: u64 = 4;
        const EACH: u64 = 1_000;
        /// What has to happen, in this order, while the writers go on.
        const STEPS: [&str; 3] = ["a sum", "a take after a sum", "a sum after a take"];
        /// How long they go on for that before the test fails.
        const STEPS_WAIT: Duration = Duration::from_secs(30);
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        // `step` counts the steps that have happened.
        let (done, step) = (&AtomicBool::new(false), &AtomicUsize::new(0));
        let count = |taken: &Taken| taken.reads.iter().map(|(_, r)| r.reads).sum::<u64>();
        let (started, appended) = (Instant::now(), &AtomicU64::new(0));
        let mut taken = 0;
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|w| {
                    s.spawn(move || {
                        let key = format!("k{w}");
                        let mut more = EACH;
                        while more > 0 {
                            append(dir, "2026-10-23T10:00:00.000Z", &read_payload(&key)).unwrap();
                            appended.fetch_add(1, Ordering::SeqCst);
                            let all = step.load(Ordering::SeqCst) == STEPS.len();
                            if all || started.elapsed() >= STEPS_WAIT {
                                more -= 1;
                            } else {
                                // Keeps the file small until then.
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                    })
                })
                .collect();
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let now = step.load(Ordering::SeqCst);
                    sum_lines(dir).unwrap();
                    let text = std::fs::read_to_string(dir.join(SPOOL_FILE)).unwrap_or_default();
                    if (now == 0 || now == 2) && text.contains(READS_SUM) {
                        step.store(now + 1, Ordering::SeqCst);
                    }
                }
            });
            let taker = s.spawn(|| {
                let mut n = 0;
                while !done.load(Ordering::Relaxed) {
                    let now = step.load(Ordering::SeqCst);
                    if now == 1 || now == 3 {
                        if let Some(t) = take(dir, END) {
                            let reads = count(&t);
                            // Each writer has one append under way at most, so one more
                            // than that was begun after the take.
                            let enough = appended.load(Ordering::SeqCst) + WRITERS + 1;
                            while appended.load(Ordering::SeqCst) < enough
                                && !done.load(Ordering::Relaxed)
                            {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            t.clear().unwrap();
                            n += reads;
                            if now == 1 && reads > 0 {
                                step.store(2, Ordering::SeqCst);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                n
            });
            let ended: Result<Vec<()>, _> = writers.into_iter().map(|w| w.join()).collect();
            // Before the unwrap, or a writer's panic leaves the others looping.
            done.store(true, Ordering::Relaxed);
            ended.unwrap();
            taken = taker.join().unwrap();
        });
        let left = take(dir, END).map_or(0, |t| count(&t));
        assert_eq!(
            taken + left,
            appended.load(Ordering::SeqCst),
            "reads lost or repeated: {taken} taken, {left} left"
        );
        if let Some(missing) = STEPS.get(step.load(Ordering::SeqCst)) {
            panic!("the writers went on for {STEPS_WAIT:?} without {missing}");
        }
    }

    /// Summing twice, with single reads added in between, gives the counts,
    /// times and hashes of all of them, reads before the last visit boundary
    /// apart from those since.
    #[cfg(unix)]
    #[test]
    fn a_sum_of_sums_counts_every_read_on_its_side_of_the_boundary() {
        let root = tempfile::TempDir::new().unwrap();
        let dir = root.path().join("s");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(crate::session::state_file_name("s")),
            concat!(
                r#"{"seq":1,"timestamp":"2026-10-23T10:00:05.000Z","type":"transitioned","#,
                r#""payload":{"from":"x","to":"work","condition_type":"auto"}}"#,
                "\n"
            ),
        )
        .unwrap();
        let at = |s: u32| format!("2026-10-23T10:00:{s:02}.000Z");
        for s in [3, 4, 5, 6] {
            append(&dir, &at(s), &read_payload("a")).unwrap();
        }
        append(&dir, &at(6), &added_payload("a", WRITER_SYNC)).unwrap();
        sum_lines(&dir).unwrap();
        append(&dir, &at(7), &read_payload("a")).unwrap();
        sum_lines(&dir).unwrap();
        let reads = take(&dir, END).unwrap().reads;
        let shown: Vec<_> = reads
            .iter()
            .map(|(first, sum)| {
                let seen = |s: &Option<Seen>| s.as_ref().unwrap().at.clone();
                (first.clone(), sum.reads, seen(&sum.first), seen(&sum.last))
            })
            .collect();
        assert_eq!(shown, [(at(3), 2, at(3), at(4)), (at(5), 3, at(5), at(7))]);
        assert!(read(&dir, "").is_empty(), "a sum isn't a single read");
    }

    fn read_payload(key: &str) -> EventPayload {
        EventPayload::ContextRead {
            key: key.to_string(),
            reader: "cli".to_string(),
            state: "work".to_string(),
            present: true,
            hash: Some("ab".repeat(32)),
            access: None,
            gate: None,
            session: None,
        }
    }

    #[test]
    fn appended_reads_come_back_from_the_time_asked() {
        let dir = tempfile::TempDir::new().unwrap();
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        append(dir.path(), "2026-10-23T10:00:01.000Z", &read_payload("b")).unwrap();
        let lines = read(dir.path(), "2026-10-23T10:00:00.500Z");
        assert_eq!(lines.len(), 1);
        let only: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(only["type"], "context_read");
        assert_eq!(only["payload"]["key"], "b");
        assert_eq!(read(dir.path(), "").len(), 2);
    }

    #[test]
    fn a_missing_spool_is_empty_and_a_torn_line_is_skipped() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(read(dir.path(), "").is_empty());
        append(dir.path(), "2026-10-23T10:00:00.000Z", &read_payload("a")).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(SPOOL_FILE))
            .unwrap();
        f.write_all(b"{\"timestamp\":\"2026-10-23T10:00:0").unwrap();
        assert_eq!(read(dir.path(), "").len(), 1);
    }

    fn added_payload(key: &str, writer: &str) -> EventPayload {
        EventPayload::ContextAdded {
            key: key.to_string(),
            hash: "cd".repeat(32),
            size: 3,
            writer: Some(writer.to_string()),
        }
    }

    #[test]
    fn a_read_that_names_a_session_or_an_agents_add_is_not_spooled() {
        let dir = tempfile::TempDir::new().unwrap();
        let other = EventPayload::WorkflowCancelled {
            state: "work".to_string(),
            reason: "x".to_string(),
            replaced_by: None,
            replaced_by_session_id: None,
        };
        let anchored = match read_payload("a") {
            EventPayload::ContextRead {
                key,
                reader,
                state,
                present,
                hash,
                access,
                gate,
                ..
            } => EventPayload::ContextRead {
                key,
                reader,
                state,
                present,
                hash,
                access,
                gate,
                session: Some("worker".to_string()),
            },
            _ => unreachable!(),
        };
        assert!(append(dir.path(), "t", &other).is_err());
        assert!(append(dir.path(), "t", &added_payload("a", "agent")).is_err());
        assert!(append(dir.path(), "t", &anchored).is_err());
        assert!(!dir.path().join(SPOOL_FILE).exists());
        assert!(spooled(&read_payload("a")));
        assert!(!spooled(&anchored));
        assert!(spooled(&added_payload("a", WRITER_SYNC)));
    }

    #[test]
    fn a_spooled_pull_is_written_as_context_added_and_is_not_a_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let pull = added_payload("a", WRITER_SYNC);
        append(dir.path(), "2026-10-23T10:00:00.000Z", &pull).unwrap();
        append(dir.path(), "2026-10-23T10:00:00.001Z", &read_payload("a")).unwrap();
        let text = std::fs::read_to_string(dir.path().join(SPOOL_FILE)).unwrap();
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["type"], "context_added");
        assert_eq!(first["payload"]["writer"], WRITER_SYNC);
        let reads = read(dir.path(), "");
        assert_eq!(reads.len(), 1);
        assert!(reads[0].contains("\"context_read\""));
    }
}
