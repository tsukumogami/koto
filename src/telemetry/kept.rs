//! Journal records whose write ran out of time waiting for the lock.
//!
//! A write that can't take the journal's lock in time has written nothing,
//! so its records are kept here, in memory, and the process's next write to
//! the same journal puts them in front of its own: in order, once each, in
//! one batch. When the process ends first, [`settle`] (an exit hook) tries
//! the lock one last time, without waiting, then saves what is left to a
//! file that the next koto process to write to the journal takes in (see
//! [`super::waiting`]). Records that can't be saved either are counted on
//! standard error, and their number is saved in their place when that much
//! is possible. A process that is killed or panics runs no exit hook, so
//! what it kept is lost uncounted.
//!
//! At most [`MAX_KEPT`] records are kept per journal. Past that the least
//! telling one goes first (see [`rank`]), and the next write that takes the
//! lock starts with one `records_dropped` record for each session that lost
//! any, with the number.

use std::path::{Path, PathBuf};

use super::Record;

/// The most records kept for one journal. At the 4096-byte line cap that is
/// 4 MiB; a usual record is a tenth of that.
pub(super) const MAX_KEPT: usize = 1024;

/// The mark's number of missing records.
const DROPPED_COUNT_FIELD: &str = "koto.dropped.count";

/// One record waiting to be written, with the line it is written as.
pub(super) struct Pending {
    pub record: Record,
    pub line: String,
}

/// The records of one session that were dropped since the last mark.
struct Dropped {
    session: String,
    session_id: String,
    run_id: Option<String>,
    count: u64,
}

/// What is waiting to be written to the journal under `root`.
pub(super) struct Kept {
    pub root: PathBuf,
    /// In the order the records were built.
    pub pending: Vec<Pending>,
    dropped: Vec<Dropped>,
}

impl Kept {
    fn new(root: &Path) -> Self {
        Kept {
            root: root.to_path_buf(),
            pending: Vec::new(),
            dropped: Vec::new(),
        }
    }

    /// The marks the next write starts with, one line per session that lost
    /// records. One over the line cap would refuse the whole batch, so it
    /// is left out for good.
    pub fn marks(&mut self, max: usize) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.dropped.len());
        self.dropped.retain(|d| {
            let run_id = d.run_id.as_deref();
            let line = Record::new("records_dropped", &d.session, &d.session_id, run_id)
                .int(DROPPED_COUNT_FIELD, Some(d.count))
                .to_line();
            let fits = line.len() < max;
            if fits {
                lines.push(line);
            }
            fits
        });
        lines
    }

    /// Forget the first `written` marks, which are in the journal now.
    pub fn marks_written(&mut self, written: usize) {
        self.dropped.drain(..written.min(self.dropped.len()));
    }

    /// Count `record` as dropped for its session.
    pub fn drop_record(&mut self, record: &Record) {
        let text = |key: &str| record.get(key).and_then(|v| v.as_str());
        let session = text("session").unwrap_or_default();
        let session_id = text("koto.session.id").unwrap_or_default();
        match self
            .dropped
            .iter_mut()
            .find(|d| d.session == session && d.session_id == session_id)
        {
            Some(d) => d.count += 1,
            None => self.dropped.push(Dropped {
                session: session.to_string(),
                session_id: session_id.to_string(),
                run_id: text("koto.run.id").map(str::to_string),
                count: 1,
            }),
        }
    }

    /// Drop records until at most [`MAX_KEPT`] are left: the oldest of the
    /// lowest rank first.
    fn enforce_bound(&mut self) {
        while self.pending.len() > MAX_KEPT {
            let Some(i) = (0..self.pending.len()).min_by_key(|i| rank(&self.pending[*i].record))
            else {
                return;
            };
            let gone = self.pending.remove(i);
            self.drop_record(&gone.record);
        }
    }

    /// How many records would be missing if nothing more were written.
    fn missing(&self) -> u64 {
        self.pending.len() as u64 + self.dropped.iter().map(|d| d.count).sum::<u64>()
    }
}

/// How much a reader loses with `record`: a session's start, end and driver
/// can't be worked out from its other records, a state entry says where it
/// was, and the rest describe what happened there.
fn rank(record: &Record) -> u8 {
    match record.kind() {
        "session_started" | "terminal" | "cancelled" | "driver_seen" => 2,
        "state_entered" => 1,
        _ => 0,
    }
}

#[derive(Default)]
struct State {
    /// One entry per journal this process couldn't write to.
    journals: Vec<Kept>,
    /// Whether [`settle`] is registered as an exit hook.
    hooked: bool,
    /// Whether [`settle`] has run, so this process has no next write.
    ended: bool,
}

#[cfg(not(test))]
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    static STATE: std::sync::Mutex<State> = std::sync::Mutex::new(State {
        journals: Vec::new(),
        hooked: false,
        ended: false,
    });
    f(&mut STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))
}

// Per thread in unit tests, like the rest of the journal's process state.
#[cfg(test)]
thread_local! {
    static STATE: std::cell::RefCell<State> = std::cell::RefCell::new(State::default());
}

#[cfg(test)]
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

#[cfg(test)]
pub(super) fn reset_for_test() {
    with_state(|s| *s = State::default());
}

/// Take what is waiting for the journal under `root`, which may be nothing.
/// The state isn't held while the caller writes, so a second thread never
/// waits here for a slow write.
pub(super) fn take(root: &Path) -> Kept {
    with_state(
        |s| match s.journals.iter().position(|k| k.root.as_path() == root) {
            Some(i) => s.journals.swap_remove(i),
            None => Kept::new(root),
        },
    )
}

/// Keep `kept` for the next write to its journal, in front of anything
/// another thread left there since it was taken. Once [`settle`] has run
/// there is no next write in this process, so the records are saved for the
/// next one.
///
/// [`settle`] is registered the first time something is kept. A hook
/// registered while the exit hooks run is never called, so this relies on no
/// exit hook writing to the journal, and none does today.
pub(super) fn keep(mut kept: Kept) {
    if kept.missing() == 0 {
        return;
    }
    if with_state(|s| s.ended) {
        save(kept);
        return;
    }
    let hook = with_state(|s| {
        if let Some(i) = s.journals.iter().position(|k| k.root == kept.root) {
            let later = s.journals.swap_remove(i);
            kept.pending.extend(later.pending);
            kept.dropped.extend(later.dropped);
        }
        kept.enforce_bound();
        s.journals.push(kept);
        !std::mem::replace(&mut s.hooked, true)
    });
    if hook {
        crate::exit::register(settle);
    }
}

/// Write what this process still holds, trying each journal's lock once
/// without waiting, and save what that leaves unwritten for the next
/// process. Runs as the process ends.
pub(super) fn settle() {
    let journals = with_state(|s| {
        s.ended = true;
        std::mem::take(&mut s.journals)
    });
    for kept in journals {
        super::write_batch(kept, 0, std::time::Duration::ZERO);
    }
}

/// Save `kept` for the next process that writes to its journal. Records
/// that can't be saved are dropped, and their number is saved instead. The
/// number of every record this process dropped and hasn't marked in the
/// journal is printed on standard error, whether or not it was saved.
fn save(mut kept: Kept) {
    let max = super::max_line_bytes();
    let mut lines = kept.marks(max);
    lines.extend(kept.pending.iter().map(|p| p.line.clone()));
    let unsaved = save_lines(&kept.root, &lines, false).err();
    let records = std::mem::take(&mut kept.pending);
    let mut why = String::new();
    if let Some(e) = unsaved {
        why = format!(": {e}");
        for gone in &records {
            kept.drop_record(&gone.record);
        }
        let marks = kept.marks(max);
        let _ = save_lines(&kept.root, &marks, true);
    }
    let n = kept.missing();
    if n == 0 {
        return;
    }
    super::print_warning(&format!(
        "run journal: {n} record{} dropped, neither written to {} nor saved for later{why}",
        if n == 1 { "" } else { "s" },
        kept.root.join(super::JOURNAL_FILE).display(),
    ));
}

#[cfg(unix)]
fn save_lines(root: &Path, lines: &[String], marks_only: bool) -> std::io::Result<()> {
    super::waiting::save(root, lines, marks_only)
}

// Off unix no lock is taken, so no write times out on one.
#[cfg(not(unix))]
fn save_lines(_root: &Path, _lines: &[String], _marks_only: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
