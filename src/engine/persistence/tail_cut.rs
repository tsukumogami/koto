//! The cut of a session log's unfinished last line, the part of an event that
//! a writer killed in the middle of its write leaves (koto#1368).
//!
//! A command that writes an event cuts first, `koto next` cuts before it looks
//! at the log, and `koto session flush` cuts without an event of its own. No
//! command that only reads does. The cut is made under the append lock and
//! leaves a `log_tail_cut` event in the line's place. The log without the
//! line and with the event is one new file, renamed over the old one: at no
//! moment does the log look whole without saying that something is missing.

use std::path::Path;

use super::append::{publish_log, stage_log, staged_log, AppendFailed, AppendLock, LogLeft};
use super::state_lock;
use crate::engine::types::{now_iso8601, Event, EventPayload, StateFileHeader};

/// A log whose last line isn't whole, as [`find`] took it apart.
pub(super) struct Unfinished {
    /// The log's whole lines, each with its newline.
    pub kept: String,
    /// The seq of the last event in them; 0 when there is none.
    pub after_seq: u64,
    /// How many bytes follow them.
    pub bytes: usize,
}

/// The unfinished last line of the session log whose bytes are `log`, or
/// `None` when it has none that can be cut.
///
/// Bytes that end in a newline are a finished line, whatever they hold. So is
/// an event that lacks only its newline, and so are several written with no
/// newline between them. When part of an event follows such events, they are
/// kept, each on its own line, and only the part goes. A log that can't be
/// appended to for another reason is left to the append to refuse.
///
/// [`whole_lines`] asks less: it leaves the part out of a push also when an
/// earlier line can't be read, where this finds nothing to cut. Such a log
/// stays owed.
pub(super) fn find(log: &[u8], path: &Path) -> Option<Unfinished> {
    let start = log.iter().rposition(|b| *b == b'\n')? + 1;
    let (lines, last) = log.split_at(start);
    let (events, end) = whole_events(last);
    if last[end..].trim_ascii().is_empty() {
        return None;
    }
    let mut kept = std::str::from_utf8(lines).ok()?.to_string();
    let plan = super::plan_append::<StateFileHeader>(&kept, path).ok()?;
    if plan.merged.is_some() {
        return None;
    }
    let mut next_seq = plan.next_seq;
    for (seq, text) in events {
        if seq != next_seq {
            return None;
        }
        kept.push_str(text);
        kept.push('\n');
        next_seq += 1;
    }
    Some(Unfinished {
        kept,
        after_seq: next_seq - 1,
        bytes: last.len() - end,
    })
}

/// The whole lines of a session log, as [`whole_lines`] read it.
pub(crate) struct WholeLines {
    pub data: Vec<u8>,
    /// Whether the log has part of an event after them.
    pub left_out: bool,
}

/// The session log whose bytes are `log`, without the part of an event it may
/// end in: what a push sends, and what counts of a copy the bucket holds. The
/// part belongs to a writer that was killed, or to one that is still at it and
/// pushes its line itself.
///
/// The result is a prefix of `log`, byte for byte. A last event that lacks
/// only its newline stays in it, and so do several with none between them.
/// Only the last line is looked at: a finished line this koto can't read goes
/// up as it is, and the part after it is left out although [`find`] doesn't
/// cut such a log.
pub(crate) fn whole_lines(mut log: Vec<u8>) -> WholeLines {
    let Some(newline) = log.iter().rposition(|b| *b == b'\n') else {
        return WholeLines {
            data: log,
            left_out: false,
        };
    };
    let last = &log[newline + 1..];
    let (_, end) = whole_events(last);
    let left_out = !last[end..].trim_ascii().is_empty();
    if left_out {
        log.truncate(newline + 1 + end);
    }
    WholeLines {
        data: log,
        left_out,
    }
}

/// The whole events `line` starts with, each with its `seq` and its text, and
/// where the last of them ends. An event counts by its `seq` and `type`
/// alone: one whose payload this koto can't read is no less whole.
fn whole_events(line: &[u8]) -> (Vec<(u64, &str)>, usize) {
    use serde_json::Value;
    let mut stream = serde_json::Deserializer::from_slice(line).into_iter::<Value>();
    let mut events = Vec::new();
    let mut end = 0;
    while let Some(Ok(value)) = stream.next() {
        let seq = value.get("seq").and_then(Value::as_u64);
        let typed = value.get("type").is_some_and(Value::is_string);
        let next = stream.byte_offset();
        let text = std::str::from_utf8(&line[end..next]);
        let (Some(seq), true, Ok(text)) = (seq, typed, text) else {
            break;
        };
        events.push((seq, text.trim()));
        end = next;
    }
    (events, end)
}

/// A cut that wasn't made on this host. The log is as it was.
#[derive(Debug)]
pub(crate) struct TailCutFailed {
    /// Whether another koto process holds the log, which ends by itself, and
    /// not something on this host that has to be put right.
    pub(crate) in_use: bool,
    message: String,
}

impl TailCutFailed {
    /// The cut of the log at `path` failed with `e` before it began.
    pub(crate) fn before(path: &Path, e: &anyhow::Error) -> Self {
        TailCutFailed {
            in_use: false,
            message: format!(
                "the log {} ends in an unfinished line, which wasn't cut off: {e:#}",
                path.display()
            ),
        }
    }
}

impl std::fmt::Display for TailCutFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TailCutFailed {}

/// For the append whose own cut it was.
impl From<TailCutFailed> for AppendFailed {
    fn from(failed: TailCutFailed) -> Self {
        AppendFailed {
            left: LogLeft::Unappendable,
            message: failed.message,
        }
    }
}

/// Replace the log at `path` with `whole`, its whole lines, and a mark for the
/// `bytes` cut after the event `after_seq`. `whole` is given back with the
/// mark in it, which has the next seq.
///
/// Nothing is cut without `lock`, the log's append lock, really being held,
/// nor while somebody else holds the lock of the log's own file: a tick would
/// be left with the lock of a file that isn't the log any more. When it's this
/// thread that holds it, the new file is locked before it is the log and stays
/// so until that lock ends ([`state_lock`]).
///
/// The folder is synced too, so that a power loss can't bring the old log back
/// and take with it the event the caller adds next and reports as written.
///
/// Every error returned leaves the log as it was. A folder that can't be synced
/// isn't one: the new log is in place by then, and a caller told of a failure
/// would write its event a second time. stderr says so instead.
pub(super) fn cut(
    path: &Path,
    lock: &AppendLock,
    whole: &mut String,
    after_seq: u64,
    bytes: usize,
) -> Result<(), TailCutFailed> {
    let refused = |why: String| TailCutFailed {
        in_use: false,
        message: format!(
            "the log {} ends in an unfinished line, {bytes} bytes after the event with seq \
             {after_seq}, which koto cuts off before it writes; {why}",
            path.display()
        ),
    };
    if !lock.is_held() {
        return Err(refused(format!(
            "it can't take the lock {} for that, so nothing was written. Make that a file koto \
             can write and lock, then run the command again",
            path.with_file_name(super::APPEND_LOCK_FILE).display()
        )));
    }
    let failed =
        |e: &dyn std::fmt::Display| refused(format!("that failed, and the log is as it was: {e}"));

    let own = state_lock::held_by_this_thread(path);
    // Holds the lock of the old log's file until this function returns, so
    // nobody else can take it before the rename.
    let _not_ours = match own {
        Some(_) => None,
        None => match state_lock::try_lock_file(path).map_err(|e| failed(&e))? {
            Some(file) => Some(file),
            None => {
                return Err(TailCutFailed {
                    in_use: true,
                    ..refused(in_use(path))
                })
            }
        },
    };

    let payload = EventPayload::LogTailCut {
        bytes: bytes as u64,
        after_seq,
    };
    let mark = Event {
        seq: after_seq + 1,
        timestamp: now_iso8601(),
        event_type: payload.type_name().to_string(),
        payload,
        idempotency_hash: None,
    };
    whole.push_str(&crate::engine::step_home::event_line(&mark).map_err(|e| failed(&e))?);
    whole.push('\n');

    let staged = stage_log(path, whole.as_bytes()).map_err(|e| failed(&e))?;
    // From here on a failure removes the new file.
    let carried = match own {
        Some(id) => match state_lock::try_lock_file(&staged_log(path)) {
            Ok(Some(file)) => Some((id, file)),
            Ok(None) => return Err(failed(&"the new file is locked")),
            Err(e) => return Err(failed(&e)),
        },
        None => None,
    };
    stop_at("before-rename");
    #[cfg(test)]
    if tests::RENAME_FAILS.get() {
        return Err(failed(&"no rename"));
    }
    publish_log(staged, path).map_err(|e| failed(&e))?;
    stop_at("after-rename");
    if let Some((id, file)) = carried {
        state_lock::carry(id, file);
    }
    let unsynced = unsynced(path, sync_folder(path));
    eprintln!(
        "warning: {} ended in an unfinished line: {bytes} bytes after the event with seq \
         {after_seq} were cut off, and a {} event says so in their place",
        path.display(),
        mark.event_type
    );
    if let Some(warning) = unsynced {
        eprintln!("{warning}");
    }
    Ok(())
}

/// Flush the folder of the log at `path`, which holds the name the rename
/// changed, to the device.
fn sync_folder(path: &Path) -> std::io::Result<()> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    std::fs::File::open(folder)?.sync_all()
}

/// What a file system that can't sync a folder at all answers. EINVAL is
/// fsync(2)'s own code for it, and EBADF comes from one that wants a descriptor
/// open for writing, which a folder never has. ENOTSUP (EOPNOTSUPP on Linux)
/// and ENOTTY come from macOS's F_FULLFSYNC on network volumes.
const NO_FOLDER_SYNC: [i32; 5] = [
    libc::EINVAL,
    libc::EBADF,
    libc::ENOTSUP,
    libc::EOPNOTSUPP,
    libc::ENOTTY,
];

/// The warning for a cut whose folder wasn't synced, if it is worth one. On a
/// file system that can't do it, every cut would warn and nobody could help it.
fn unsynced(path: &Path, synced: std::io::Result<()>) -> Option<String> {
    let e = synced.err()?;
    if e.raw_os_error()
        .is_some_and(|code| NO_FOLDER_SYNC.contains(&code))
    {
        return None;
    }
    Some(format!(
        "warning: the folder of {} couldn't be synced to the disk: {e}. What was written is in \
         place, but after a power loss the log from before the cut can come back, without it",
        path.display()
    ))
}

/// Why a log whose file somebody else has locked isn't cut. A command a tick
/// runs can't wait for that tick, so it isn't told to.
fn in_use(path: &Path) -> String {
    let session = super::append::extract_session_id_from_path(path);
    if crate::engine::reentrancy::runs_inside_tick_of(&session) {
        "the `koto next` that runs this command holds the log, so nothing was written. That tick \
         cuts the line off with its own next write"
            .to_string()
    } else {
        "another koto command, most likely a `koto next`, holds the log, so nothing was written. \
         Run the command again once that one has ended"
            .to_string()
    }
}

/// The environment variable that ends a debug build at the named point of a
/// cut, as a kill there would.
const CUT_FAULT_ENV: &str = "KOTO_TEST_LOG_CUT_FAULT";

// A kill runs no exit hooks, so this goes past `koto::exit::exit`.
#[allow(clippy::disallowed_methods)]
fn stop_at(point: &str) {
    if cfg!(debug_assertions) && std::env::var_os(CUT_FAULT_ENV).is_some_and(|at| at == point) {
        std::process::exit(86);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Makes a cut on this thread fail where it would rename the new file.
        pub(super) static RENAME_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    const HEADER: &str = r#"{"schema_version":1,"workflow":"wf","template_hash":"abc","created_at":"2025-01-01T00:00:00Z"}"#;

    fn event(seq: u64) -> String {
        format!(
            r#"{{"seq":{seq},"timestamp":"t","type":"context_removed","payload":{{"key":"é"}}}}"#
        )
    }

    /// What [`find`] keeps and how much it cuts.
    fn found(log: &[u8]) -> Option<(String, u64, usize)> {
        find(log, Path::new("log")).map(|u| (u.kept, u.after_seq, u.bytes))
    }

    /// Wherever the write of an event stopped, what is there of it goes, and
    /// the whole event stays.
    #[test]
    fn an_event_cut_off_anywhere_goes_and_a_whole_one_stays() {
        let whole = format!("{HEADER}\n{}\n", event(1));
        let line = event(2);
        for n in 1..line.len() {
            let log = [whole.as_bytes(), &line.as_bytes()[..n]].concat();
            assert_eq!(found(&log), Some((whole.clone(), 1, n)), "{n} bytes");
        }
        assert_eq!(found(format!("{whole}{line}").as_bytes()), None);
        assert_eq!(found(whole.as_bytes()), None);
        // One that a newer koto wrote with a payload this one can't read.
        let newer = r#"{"seq":2,"type":"context_removed","payload":7}"#;
        assert_eq!(found(format!("{whole}{newer}").as_bytes()), None);
    }

    /// Whole events before the part of one keep their text and get a line of
    /// their own, when they continue the log.
    #[test]
    fn whole_events_before_the_part_of_one_are_kept() {
        let whole = format!("{HEADER}\n");
        let part = &event(3)[..20];
        let log = format!("{whole}{}{}{part}", event(1), event(2));
        let kept = format!("{whole}{}\n{}\n", event(1), event(2));
        assert_eq!(found(log.as_bytes()), Some((kept, 2, 20)));

        let log = format!("{whole}{}{part}", event(4));
        assert_eq!(found(log.as_bytes()), None);
    }

    /// A push sends every whole event and no byte of the part of one,
    /// wherever its write stopped. The log's other lines don't matter.
    #[test]
    fn a_push_sends_whole_events_only() {
        let sent = |log: &[u8]| {
            let whole = whole_lines(log.to_vec());
            assert!(log.starts_with(&whole.data));
            assert_eq!(whole.left_out, whole.data.len() < log.len());
            log.len() - whole.data.len()
        };
        let line = event(2);
        for before in [
            format!("{HEADER}\n{}\n", event(1)),
            format!("{HEADER}\n{}\n{}", event(0), event(1)),
            format!("{HEADER}\n{{\"seq\":1,\n"),
        ] {
            assert_eq!(sent(before.as_bytes()), 0, "{before}");
            for n in 1..line.len() {
                let log = [before.as_bytes(), &line.as_bytes()[..n]].concat();
                assert_eq!(sent(&log), n, "{n} bytes after {before}");
            }
            assert_eq!(sent(format!("{before}{line}").as_bytes()), 0);
            assert_eq!(sent(format!("{before}{line} \n").as_bytes()), 0);
        }
        assert_eq!(sent(HEADER.as_bytes()), 0);
        assert_eq!(sent(b""), 0);
    }

    /// A cut inside the holder's own lock that fails once the new file is
    /// locked: the old log and its lock stay, and the new file goes. The next
    /// cut takes the lock along, and it ends with the holder's.
    #[cfg(unix)]
    #[test]
    fn a_cut_that_fails_late_keeps_the_log_and_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("koto-wf.state.jsonl");
        let torn = format!("{HEADER}\n{}\n{}", event(1), &event(2)[..20]);
        std::fs::write(&path, &torn).unwrap();
        let payload = EventPayload::ContextRemoved {
            key: "k".to_string(),
            writer: None,
        };
        let append = || super::super::append_event(&path, &payload, "t");
        let taken = || state_lock::try_lock(&path).unwrap().is_none();

        let tick = state_lock::try_lock(&path).unwrap().unwrap();
        RENAME_FAILS.set(true);
        let e = append().unwrap_err().to_string();
        RENAME_FAILS.set(false);
        assert!(e.contains("the log is as it was: no rename"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), torn);
        assert!(!staged_log(&path).exists());
        assert!(taken());

        assert_eq!(append().unwrap(), 3);
        assert!(taken());
        drop(tick);
        assert!(!taken());
    }

    /// Syncing a folder works on the file system the tests run on, macOS's own
    /// flush included, after a cut there.
    #[cfg(unix)]
    #[test]
    fn the_folder_of_a_cut_log_can_be_synced_here() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("koto-wf.state.jsonl");
        std::fs::write(&path, format!("{HEADER}\n{}\n{{\"seq\":2,", event(1))).unwrap();
        let payload = EventPayload::ContextRemoved {
            key: "k".to_string(),
            writer: None,
        };
        assert_eq!(super::super::append_event(&path, &payload, "t").unwrap(), 3);
        let synced = sync_folder(&path);
        println!("sync of {}: {synced:?}", dir.path().display());
        synced.unwrap();
        // A bare file name is in the folder koto runs in.
        sync_folder(Path::new("koto-wf.state.jsonl")).unwrap();
    }

    /// A failure is worth a warning; a file system that has no such sync isn't.
    #[cfg(unix)]
    #[test]
    fn only_a_real_failure_of_the_folders_sync_warns() {
        let warned = |code| {
            let failed = Err(std::io::Error::from_raw_os_error(code));
            unsynced(Path::new("log"), failed).is_some()
        };
        for code in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::EACCES] {
            assert!(warned(code), "{code}");
        }
        for code in NO_FOLDER_SYNC {
            assert!(!warned(code), "{code}");
        }
        assert_eq!(unsynced(Path::new("log"), Ok(())), None);
    }

    /// A finished line is never cut, and a log whose finished lines can't be
    /// read isn't either.
    #[test]
    fn a_log_with_another_fault_is_left_alone() {
        let whole = format!("{HEADER}\n{}\n", event(1));
        for log in [
            format!("{whole}{{\"seq\":2,\n"),
            format!("{whole}{{\"seq\":2,\n{{\"seq\":3,"),
            format!("{HEADER}\n{}{}\n{{\"seq\":3,", event(1), event(2)),
            HEADER[..20].to_string(),
            format!("{}\n{{\"seq\":2,", event(1)),
        ] {
            assert_eq!(found(log.as_bytes()), None, "{log}");
        }
        assert_eq!(found(&[whole.as_bytes(), b"\xc3\n{"].concat()), None);
    }
}
