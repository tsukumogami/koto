//! Rotation and retention for the run journal.
//!
//! Rotation is on by default, at `run_journal.rotate_bytes` (64 MiB; user
//! config only, and 0 turns it off). The append that would take a non-empty
//! journal past the bound moves the file to the next
//! `_run_journal.NNNNNNNNNN.jsonl` name, under the journal's own lock, and the
//! records go to a fresh `_run_journal.jsonl`. So no file grows past the bound
//! unless a single write is larger than it.
//! The move is a hard link to the new name (which fails rather than replace
//! anything) followed by an unlink of the old one, so the file keeps its
//! inode: a reader positioned in it finds it again by `(dev, inode)`. A
//! writer that opened the file before the move notices after taking the lock
//! and opens the path again (see
//! [`crate::engine::jsonl_append::append_bounded_lines_current`]), so nothing
//! is written to a file after its rename.
//!
//! Retention runs right after a rotation, under the same lock. It reads file
//! names, `stat` metadata and the position files readers keep in
//! `_run_journal.readers/`, never a journal record. A rotated file is removed
//! when it is older than `run_journal.retain_days` and no recorded position
//! still needs it. Then the size cap: while the rotated files plus room for
//! a full journal (`rotate_bytes`) come to more than
//! `run_journal.max_total_bytes` (256 MiB by default, 0 for no cap), the
//! oldest rotated file is removed, whether or not a reader still needs it.
//! The newest rotated file is always kept, so the journal and its rotated
//! files together stay within the larger of the cap and twice
//! `rotate_bytes`. `docs/reference/run-journal.md` states the rules readers
//! follow.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::JOURNAL_FILE;
use crate::engine::jsonl_append::{append_bounded_lines_current, UnderLock};

/// The directory beside the journal where readers record their positions.
pub(crate) const READERS_DIR: &str = "_run_journal.readers";

/// The largest position file koto reads.
const MAX_POSITION_BYTES: u64 = 4096;

/// The rotation and retention settings: the four `[run_journal]` keys
/// rotation reads, resolved from user config. The table's other key,
/// `enabled`, is read by the write path, not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings {
    /// 0 turns rotation off.
    pub rotate_bytes: u64,
    pub retain_days: u64,
    pub reader_stale_days: u64,
    /// 0 turns the size cap off.
    pub max_total_bytes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        let c = crate::config::RunJournalConfig::default();
        Settings {
            rotate_bytes: c.rotate_bytes,
            retain_days: c.retain_days,
            reader_stale_days: c.reader_stale_days,
            max_total_bytes: c.max_total_bytes,
        }
    }
}

/// The settings, from the `[run_journal]` table the journal resolves once
/// per process (`super::journal_config`). A config that can't be read
/// leaves the defaults.
#[cfg(not(test))]
fn settings() -> Settings {
    let c = super::journal_config();
    Settings {
        rotate_bytes: c.rotate_bytes,
        retain_days: c.retain_days,
        reader_stale_days: c.reader_stale_days,
        max_total_bytes: c.max_total_bytes,
    }
}

/// Print a rotation warning on stderr.
#[cfg(not(test))]
fn warn(message: &str) {
    eprintln!("warning: run journal: {}", message);
}

/// Whether a failed move already switched rotation off for this process.
#[cfg(not(test))]
fn rotation_disabled() -> bool {
    ROTATION_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(test))]
fn disable_rotation() {
    ROTATION_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(test))]
static ROTATION_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// In unit tests the settings, the warnings and the disabled flag are per
// thread, so each test sees only its own.
#[cfg(test)]
thread_local! {
    static TEST_SETTINGS: std::cell::Cell<Settings> = const {
        std::cell::Cell::new(Settings {
            rotate_bytes: 0,
            retain_days: 30,
            reader_stale_days: 90,
            max_total_bytes: 0,
        })
    };
    static TEST_WARNINGS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static TEST_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_SLOW_STEP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hold` inside this thread's next rotation, with the journal's lock
/// held, just before the rotated file's `sync_data`: a test's stand-in for
/// a slow flush.
#[cfg(test)]
pub(crate) fn hold_next_rotation_for_test(hold: impl FnOnce() + 'static) {
    TEST_SLOW_STEP.with(|s| *s.borrow_mut() = Some(Box::new(hold)));
}

#[cfg(test)]
fn hold_slow_step() {
    if let Some(hold) = TEST_SLOW_STEP.with(|s| s.borrow_mut().take()) {
        hold();
    }
}

/// The marker path a debug build reads from the environment to hold its
/// first rotation's slow step, so the binary's tests can show another
/// writer giving up on the lock while a rotation holds it. Release builds
/// don't read it.
#[cfg(all(not(test), debug_assertions))]
const ROTATE_HOLD_TEST_ENV: &str = "KOTO_TEST_JOURNAL_ROTATE_HOLD";

/// In a debug build with [`ROTATE_HOLD_TEST_ENV`] set, the process's first
/// rotation creates the file it names and then waits, with the journal's
/// lock held, until the test removes it (at most a minute). Otherwise
/// nothing.
#[cfg(all(not(test), debug_assertions))]
fn hold_slow_step() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HELD: AtomicBool = AtomicBool::new(false);
    let Some(marker) = std::env::var_os(ROTATE_HOLD_TEST_ENV) else {
        return;
    };
    if HELD.swap(true, Ordering::Relaxed) {
        return;
    }
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker);
    if created.is_err() {
        return;
    }
    let started = std::time::Instant::now();
    while std::fs::symlink_metadata(&marker).is_ok() && started.elapsed() < Duration::from_secs(60)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(all(not(test), not(debug_assertions)))]
fn hold_slow_step() {}

#[cfg(test)]
fn settings() -> Settings {
    TEST_SETTINGS.with(|s| s.get())
}

#[cfg(test)]
fn warn(message: &str) {
    TEST_WARNINGS.with(|w| {
        w.borrow_mut()
            .push(format!("warning: run journal: {}", message))
    });
}

#[cfg(test)]
fn rotation_disabled() -> bool {
    TEST_DISABLED.with(|d| d.get())
}

#[cfg(test)]
fn disable_rotation() {
    TEST_DISABLED.with(|d| d.set(true));
}

/// Set this thread's settings, clearing its warnings and the disabled flag.
#[cfg(test)]
pub(crate) fn set_settings_for_test(s: Settings) {
    TEST_SETTINGS.with(|c| c.set(s));
    TEST_WARNINGS.with(|w| w.borrow_mut().clear());
    TEST_DISABLED.with(|d| d.set(false));
}

/// The rotation warnings this thread has printed since the last
/// `set_settings_for_test`.
#[cfg(test)]
pub(crate) fn warnings_for_test() -> Vec<String> {
    TEST_WARNINGS.with(|w| w.borrow().clone())
}

/// Append `lines` to the journal under `root` under one lock, rotating
/// first when they would take a non-empty journal past the configured bound
/// (or it is already at or over it), and flush them
/// to disk when `flush` is set. The size is checked once, under the lock,
/// before anything is written, so a batch is never split across two files.
/// `lock_wait` bounds the wait for the journal's lock over the whole call,
/// as in [`append_bounded_lines_current`]: a writer that gives up before
/// taking the lock has written and rotated nothing, and one that rotated but
/// then can't take the fresh file's lock in time has written nothing.
///
/// The bound covers waiting for the lock and nothing else. A rotation and
/// its retention pass run under the lock, and a slow one (a `sync_data` on
/// a busy disk, a long readers directory) runs to the end: the writers
/// waiting behind it are the ones whose bound runs out. Returns whether it
/// flushed.
pub(crate) fn append(
    root: &Path,
    lines: &[&str],
    max: usize,
    flush: bool,
    lock_wait: Duration,
) -> anyhow::Result<bool> {
    let path = root.join(JOURNAL_FILE);
    let s = settings();
    // What this write adds: each line and its newline.
    let incoming: u64 = lines.iter().map(|l| l.len() as u64 + 1).sum();
    append_bounded_lines_current(
        root,
        &path,
        lines,
        max,
        flush,
        Some(lock_wait),
        &mut |file, size| {
            if s.rotate_bytes == 0 || rotation_disabled() {
                return UnderLock::Write;
            }
            // A second name on the journal is a move cut short between its link
            // and its unlink: finish it now rather than keep writing into a
            // rotated file.
            let interrupted = file.metadata().is_ok_and(|m| m.nlink() > 1);
            // A partial last line gets a newline before the batch: the
            // writer in engine::jsonl_append adds it with the first line, and
            // rotate_locked adds it before a move. Count it so the bound holds.
            let repair = u64::from(size > 0 && !ends_with_newline(file, size));
            let fits = size.saturating_add(repair + incoming) <= s.rotate_bytes;
            if (size == 0 || fits) && !interrupted {
                return UnderLock::Write;
            }
            match rotate_locked(root, &path, file, size) {
                Ok(()) => {
                    retain(root, &s);
                    UnderLock::Reopen
                }
                Err(e) => {
                    warn(&format!(
                        "rotation of {} failed, appending without rotating: {}",
                        path.display(),
                        e
                    ));
                    disable_rotation();
                    UnderLock::Write
                }
            }
        },
    )
}

/// Whether the file's last byte (of `size`) is a newline.
fn ends_with_newline(file: &std::fs::File, size: u64) -> bool {
    use std::os::unix::fs::FileExt;
    let mut last = [0u8; 1];
    file.read_at(&mut last, size - 1).is_ok() && last[0] == b'\n'
}

/// Move the locked journal to the next rotated name. On any failure the
/// journal is left where it was, under its own name.
fn rotate_locked(root: &Path, path: &Path, file: &std::fs::File, size: u64) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::FileExt;

    // A partial last line (a crash mid-write) gets its newline here, so no
    // rotated file ends mid-line and a reader of the next file never glues
    // two lines together.
    let mut last = [0u8; 1];
    if size > 0 && file.read_at(&mut last, size - 1).is_ok() && last[0] != b'\n' {
        let mut f = file;
        f.write_all(b"\n")?;
    }
    // Retention ages a rotated file by its modification time. Stamp it now so
    // the age counts from the rotation, not from the last append: a journal
    // left idle past the retention bound must not have its rotated file
    // removed the moment it rotates.
    file.set_modified(SystemTime::now())?;
    // Records written without a flush (check records) count on the next
    // flush of the journal to make them durable. That flush goes to the new
    // file, so flush this one before it stops being written. This is the
    // slow step of a rotation, and it runs under the lock to the end: the
    // lock wait bounds the writers waiting behind it, not this one.
    hold_slow_step();
    file.sync_data()?;

    // A crash between an earlier rotation's link and its unlink left the
    // journal under a rotated name too. Removing the journal's name finishes
    // that move; linking it again would give one file two rotated names, and
    // a reader would read it twice.
    let held = file.metadata()?;
    let already = rotated_files(root)
        .into_iter()
        .any(|(_, m)| m.dev() == held.dev() && m.ino() == held.ino());
    if already {
        std::fs::remove_file(path)?;
        ensure_readers_dir(root);
        return Ok(());
    }

    let next = root.join(rotated_name(next_sequence(root)?));
    std::fs::hard_link(path, &next)?;
    if let Err(e) = std::fs::remove_file(path) {
        // Leave the file with one name, its old one.
        let _ = std::fs::remove_file(&next);
        return Err(e.into());
    }
    ensure_readers_dir(root);
    Ok(())
}

/// The name of rotated file number `seq`.
pub(crate) fn rotated_name(seq: u64) -> String {
    format!("_run_journal.{:010}.jsonl", seq)
}

/// The sequence number a file name carries, when it is a rotated journal.
pub(crate) fn rotated_sequence(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("_run_journal.")?.strip_suffix(".jsonl")?;
    if digits.len() == 10 && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

/// One more than the highest rotated file's number, or 1 when there is none.
fn next_sequence(root: &Path) -> anyhow::Result<u64> {
    let mut highest = 0;
    for entry in std::fs::read_dir(root)?.flatten() {
        if let Some(seq) = entry.file_name().to_str().and_then(rotated_sequence) {
            highest = highest.max(seq);
        }
    }
    Ok(highest + 1)
}

/// The rotated files under `root`, oldest first.
fn rotated_files(root: &Path) -> Vec<(PathBuf, std::fs::Metadata)> {
    let mut files: Vec<(u64, PathBuf, std::fs::Metadata)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(seq) = entry.file_name().to_str().and_then(rotated_sequence) else {
            continue;
        };
        match std::fs::symlink_metadata(entry.path()) {
            Ok(meta) if meta.file_type().is_file() => files.push((seq, entry.path(), meta)),
            _ => {}
        }
    }
    files.sort_by_key(|(seq, _, _)| *seq);
    files.into_iter().map(|(_, p, m)| (p, m)).collect()
}

fn ensure_readers_dir(root: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    let dir = root.join(READERS_DIR);
    if std::fs::symlink_metadata(&dir).is_err() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    }
}

/// A position a reader recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    dev: u64,
    ino: u64,
    offset: u64,
}

/// Every position in the readers directory that is fresh and parses. Each
/// one that isn't is named in a warning and protects nothing.
fn positions(root: &Path, s: &Settings) -> Vec<Position> {
    let dir = root.join(READERS_DIR);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return Vec::new(),
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let stale_after = Duration::from_secs(s.reader_stale_days.saturating_mul(86_400));
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !valid_reader_id(id) {
            continue;
        }
        let path = entry.path();
        match read_position(&path, stale_after) {
            Ok(p) => out.push(p),
            Err(why) => warn(&format!(
                "reader position {} protects nothing: {}",
                path.display(),
                why
            )),
        }
    }
    out
}

fn valid_reader_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn read_position(path: &Path, stale_after: Duration) -> Result<Position, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() {
        return Err("not a regular file".to_string());
    }
    if meta.len() > MAX_POSITION_BYTES {
        return Err(format!("larger than {} bytes", MAX_POSITION_BYTES));
    }
    let modified = meta.modified().map_err(|e| e.to_string())?;
    if SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > stale_after)
    {
        return Err("not updated within the stale bound".to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("not JSON: {}", e))?;
    let field = |k: &str| value.get(k).and_then(serde_json::Value::as_u64);
    if field("v") != Some(1) {
        return Err("\"v\" is not 1".to_string());
    }
    match (field("dev"), field("inode"), field("offset")) {
        (Some(dev), Some(ino), Some(offset)) => Ok(Position { dev, ino, offset }),
        _ => Err("\"dev\", \"inode\" and \"offset\" must be non-negative integers".to_string()),
    }
}

/// Remove each rotated file that is older than the retention bound and that
/// no recorded position needs, then apply the size cap. A position needs the
/// file it names and every newer one, except that a position at or past a
/// rotated file's end needs only the newer ones.
fn retain(root: &Path, s: &Settings) {
    let needed = retain_by_age(root, s);
    cap_total(root, s, &needed);
}

/// Remove the oldest rotated files, never the newest, until the rotated
/// files plus `rotate_bytes` (room for the fresh journal to fill) fit in
/// `max_total_bytes`. A file a reader position still needs is removed all
/// the same, with a warning: a reader that stops advancing must not hold
/// the journal past its bound. `needed` is the `(dev, inode)` of each
/// rotated file some position still needed.
fn cap_total(root: &Path, s: &Settings, needed: &[(u64, u64)]) {
    if s.max_total_bytes == 0 {
        return;
    }
    let files = rotated_files(root);
    if files.len() < 2 {
        return;
    }
    let budget = s.max_total_bytes.saturating_sub(s.rotate_bytes);
    let mut total: u64 = files.iter().map(|(_, m)| m.len()).sum();
    for (path, meta) in &files[..files.len() - 1] {
        if total <= budget {
            break;
        }
        match std::fs::remove_file(path) {
            Ok(()) => {
                total = total.saturating_sub(meta.len());
                if needed.contains(&(meta.dev(), meta.ino())) {
                    warn(&format!(
                        "removed {} to keep the journal within run_journal.max_total_bytes \
                         ({} bytes), though a reader position still needed it",
                        path.display(),
                        s.max_total_bytes
                    ));
                }
            }
            Err(e) => {
                warn(&format!("could not remove {}: {}", path.display(), e));
                return;
            }
        }
    }
}

/// The age-based pass of [`retain`]. Returns the `(dev, inode)` of each
/// rotated file that a recorded position still needs.
fn retain_by_age(root: &Path, s: &Settings) -> Vec<(u64, u64)> {
    let files = rotated_files(root);
    if files.is_empty() {
        return Vec::new();
    }
    // Index of the oldest rotated file some position still needs.
    let mut needed_from = files.len();
    for p in positions(root, s) {
        match files
            .iter()
            .position(|(_, m)| m.dev() == p.dev && m.ino() == p.ino)
        {
            Some(i) if p.offset >= files[i].1.len() => needed_from = needed_from.min(i + 1),
            Some(i) => needed_from = needed_from.min(i),
            None => {
                let active = std::fs::symlink_metadata(root.join(JOURNAL_FILE))
                    .is_ok_and(|m| m.dev() == p.dev && m.ino() == p.ino);
                if !active {
                    warn(&format!(
                        "a reader position (device {}, inode {}) names no journal file",
                        p.dev, p.ino
                    ));
                }
            }
        }
    }
    let keep_for = Duration::from_secs(s.retain_days.saturating_mul(86_400));
    // The newest rotated file is never removed: the next number is one past
    // the highest that exists, so keeping it is what keeps numbering from
    // restarting, and with it the rule that name order is rotation order.
    let needed: Vec<(u64, u64)> = files[needed_from..]
        .iter()
        .map(|(_, m)| (m.dev(), m.ino()))
        .collect();
    let needed_from = needed_from.min(files.len() - 1);
    for (i, (path, meta)) in files.iter().enumerate() {
        if i >= needed_from {
            break;
        }
        let old_enough = meta
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .is_some_and(|age| age >= keep_for);
        if old_enough {
            if let Err(e) = std::fs::remove_file(path) {
                warn(&format!("could not remove {}: {}", path.display(), e));
            }
        }
    }
    needed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const MAX: usize = 4096;

    /// The lock wait every journal write gets.
    const WAIT: Duration = super::super::JOURNAL_LOCK_WAIT;

    fn on(bytes: u64) -> Settings {
        Settings {
            rotate_bytes: bytes,
            retain_days: 30,
            reader_stale_days: 90,
            max_total_bytes: 0,
        }
    }

    fn capped(bytes: u64, total: u64) -> Settings {
        Settings {
            max_total_bytes: total,
            ..on(bytes)
        }
    }

    /// The bytes of the journal and every rotated file under `root`.
    fn total_bytes(root: &Path) -> u64 {
        let rotated: u64 = rotated_files(root).iter().map(|(_, m)| m.len()).sum();
        rotated + journal(root).len() as u64
    }

    /// Every line across the rotated files, oldest first, then the journal.
    fn all_lines(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for (p, _) in rotated_files(root) {
            out.extend(
                std::fs::read_to_string(p)
                    .unwrap()
                    .lines()
                    .map(str::to_string),
            );
        }
        out.extend(journal(root).lines().map(str::to_string));
        out
    }

    fn journal(root: &Path) -> String {
        std::fs::read_to_string(root.join(JOURNAL_FILE)).unwrap_or_default()
    }

    fn rotated(root: &Path) -> Vec<String> {
        rotated_files(root)
            .into_iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn set_mtime_days_ago(path: &Path, days: u64) {
        let when = SystemTime::now() - Duration::from_secs(days * 86_400);
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(when).unwrap();
    }

    #[test]
    fn rotated_names_order_by_sequence() {
        assert_eq!(rotated_name(1), "_run_journal.0000000001.jsonl");
        assert_eq!(rotated_sequence("_run_journal.0000000010.jsonl"), Some(10));
        assert_eq!(rotated_sequence("_run_journal.jsonl"), None);
        assert_eq!(rotated_sequence("_run_journal.123.jsonl"), None);
        assert!(rotated_name(9) < rotated_name(10));
    }

    #[test]
    fn rotation_off_never_moves_the_journal() {
        let tmp = TempDir::new().unwrap();
        set_settings_for_test(on(0));
        for _ in 0..50 {
            append(tmp.path(), &["{\"kind\":\"x\"}"], MAX, true, WAIT).unwrap();
        }
        assert!(rotated(tmp.path()).is_empty());
        assert_eq!(journal(tmp.path()).lines().count(), 50);
    }

    #[test]
    fn a_write_that_fits_the_bound_stays_and_one_byte_more_rotates() {
        let line = "{\"kind\":\"x\"}"; // 13 bytes with its newline

        // 26 bytes and a 13-byte write against a bound of 39: the write
        // fills the file exactly, so it goes to the same file.
        let fits = TempDir::new().unwrap();
        set_settings_for_test(on(39));
        append(fits.path(), &[line], MAX, true, WAIT).unwrap();
        append(fits.path(), &[line], MAX, true, WAIT).unwrap();
        append(fits.path(), &[line], MAX, true, WAIT).unwrap();
        assert!(rotated(fits.path()).is_empty());
        assert_eq!(journal(fits.path()).len(), 39);

        // Against a bound of 38 the same write would go one byte past it,
        // so the append rotates first.
        let over = TempDir::new().unwrap();
        set_settings_for_test(on(38));
        append(over.path(), &[line], MAX, true, WAIT).unwrap();
        append(over.path(), &[line], MAX, true, WAIT).unwrap();
        assert!(rotated(over.path()).is_empty());
        append(over.path(), &[line], MAX, true, WAIT).unwrap();
        assert_eq!(rotated(over.path()), vec![rotated_name(1)]);
        assert_eq!(journal(over.path()), format!("{line}\n"));

        // A write larger than the bound goes whole into an empty journal.
        let big = TempDir::new().unwrap();
        set_settings_for_test(on(5));
        append(big.path(), &[line], MAX, true, WAIT).unwrap();
        assert!(rotated(big.path()).is_empty());
        assert_eq!(journal(big.path()), format!("{line}\n"));

        // A journal already at or over the bound rotates as before.
        let at = TempDir::new().unwrap();
        set_settings_for_test(on(26));
        append(at.path(), &[line], MAX, true, WAIT).unwrap();
        append(at.path(), &[line], MAX, true, WAIT).unwrap();
        assert!(rotated(at.path()).is_empty());
        append(at.path(), &[line], MAX, true, WAIT).unwrap();
        assert_eq!(rotated(at.path()), vec![rotated_name(1)]);
        let first = std::fs::read_to_string(at.path().join(rotated_name(1))).unwrap();
        assert_eq!(first.len(), 26);
        assert_eq!(journal(at.path()), format!("{line}\n"));
        assert!(at.path().join(READERS_DIR).is_dir());
    }

    /// The record numbers of `lines`, which are `{"n":<n>...`.
    fn numbers(lines: &[String]) -> Vec<u64> {
        lines
            .iter()
            .map(|l| {
                let rest = l.strip_prefix("{\"n\":").expect(l);
                let end = rest.find([',', '}']).unwrap();
                rest[..end].parse().unwrap()
            })
            .collect()
    }

    /// Every record kept is one run, ending with the last one written.
    fn assert_newest_kept(root: &Path, last: u64) {
        let ns = numbers(&all_lines(root));
        let first = ns[0];
        let want: Vec<u64> = (first..=last).collect();
        assert_eq!(ns, want, "kept records are not the newest run");
    }

    #[test]
    fn the_cap_keeps_the_total_within_it_and_the_newest_records() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(capped(100, 400));
        let mut written = 0u64;
        for n in 0..300u64 {
            let line = format!("{{\"n\":{n}}}");
            append(root, &[&line], MAX, true, WAIT).unwrap();
            written += line.len() as u64 + 1;
            assert!(
                total_bytes(root) <= 400,
                "{} bytes after {n}",
                total_bytes(root)
            );
        }
        assert!(written > 4 * 400, "wrote only {written} bytes");
        // Removed from the oldest end: numbering kept going.
        let names = rotated(root);
        assert!(!names.contains(&rotated_name(1)), "{names:?}");
        assert!(names.len() >= 2, "{names:?}");
        assert_newest_kept(root, 299);
        assert!(warnings_for_test().is_empty(), "{:?}", warnings_for_test());
    }

    #[test]
    fn real_defaults_hold_a_long_run_under_256_mib() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let s = Settings::default();
        assert_eq!(s.rotate_bytes, 64 * 1024 * 1024);
        assert_eq!(s.max_total_bytes, 256 * 1024 * 1024);
        set_settings_for_test(s);
        // 64 lines of about 4000 bytes a write, 1500 writes: about 380 MiB.
        let pad = "x".repeat(3980);
        let mut n = 0u64;
        let mut written = 0u64;
        for _ in 0..1500 {
            let batch: Vec<String> = (0..64)
                .map(|_| {
                    n += 1;
                    format!("{{\"n\":{n},\"pad\":\"{pad}\"}}")
                })
                .collect();
            let refs: Vec<&str> = batch.iter().map(String::as_str).collect();
            append(root, &refs, MAX, false, WAIT).unwrap();
            written += batch.iter().map(|l| l.len() as u64 + 1).sum::<u64>();
            assert!(total_bytes(root) <= s.max_total_bytes);
        }
        assert!(written > s.max_total_bytes + s.rotate_bytes, "{written}");
        assert!(!rotated(root).contains(&rotated_name(1)));
        assert_newest_kept(root, n);
    }

    #[test]
    fn a_cap_of_zero_leaves_retention_alone() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(capped(20, 0));
        for n in 0..60u64 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        // Nothing is old enough for the 30-day bound, so every rotated
        // file stays and every record with it.
        assert_eq!(rotated(root)[0], rotated_name(1));
        assert_newest_kept(root, 59);
        assert_eq!(numbers(&all_lines(root))[0], 0);
    }

    #[test]
    fn rotation_off_ignores_the_cap() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(capped(0, 50));
        for n in 0..100u64 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        assert!(rotated(root).is_empty());
        assert!(!root.join(READERS_DIR).exists());
        assert!(journal(root).len() > 50 * 10);
        assert_eq!(numbers(&all_lines(root)), (0..100).collect::<Vec<u64>>());
    }

    #[test]
    fn a_cap_under_twice_the_file_size_still_keeps_the_newest_rotated_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(capped(100, 50));
        for n in 0..200u64 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
            assert!(total_bytes(root) <= 200);
            assert!(rotated(root).len() <= 1);
        }
        assert_newest_kept(root, 199);
    }

    #[test]
    fn the_cap_removes_a_file_a_reader_still_needs_and_says_so() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(capped(20, 60));
        for n in 0..5u64 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        // A reader parked at the start of the oldest rotated file, and
        // refreshing its position, would keep it under retention alone.
        let oldest = rotated(root)[0].clone();
        write_position(root, "parked", &root.join(&oldest), 0);
        for n in 5..40u64 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
            assert!(total_bytes(root) <= 60);
        }
        assert!(!root.join(&oldest).exists());
        let warnings = warnings_for_test();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(&oldest) && w.contains("reader position still needed it")),
            "{warnings:?}"
        );
        assert_newest_kept(root, 39);
    }

    #[test]
    fn a_batch_is_never_split_across_files() {
        let tmp = TempDir::new().unwrap();
        set_settings_for_test(on(5));
        append(tmp.path(), &["{\"n\":1}"], MAX, true, WAIT).unwrap();
        // The journal is already over the bound: the batch goes, whole, to
        // the fresh file.
        append(
            tmp.path(),
            &["{\"n\":2}", "{\"n\":3}", "{\"n\":4}"],
            MAX,
            true,
            WAIT,
        )
        .unwrap();
        let first = std::fs::read_to_string(tmp.path().join(rotated_name(1))).unwrap();
        assert_eq!(first, "{\"n\":1}\n");
        assert_eq!(journal(tmp.path()), "{\"n\":2}\n{\"n\":3}\n{\"n\":4}\n");
    }

    #[test]
    fn a_move_cut_short_after_its_link_is_finished_not_linked_again() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        // A crash after the link left the journal under both names, under
        // the bound.
        std::fs::write(root.join(JOURNAL_FILE), "{\"n\":1}\n").unwrap();
        std::fs::hard_link(root.join(JOURNAL_FILE), root.join(rotated_name(1))).unwrap();
        set_settings_for_test(on(1_000_000));
        append(root, &["{\"n\":2}"], MAX, true, WAIT).unwrap();
        assert_eq!(rotated(root), vec![rotated_name(1)]);
        let first = std::fs::read_to_string(root.join(rotated_name(1))).unwrap();
        assert_eq!(first, "{\"n\":1}\n");
        assert_eq!(journal(root), "{\"n\":2}\n");
    }

    #[test]
    fn an_unflushed_batch_rotates_like_a_flushed_one_and_no_lines_opens_nothing() {
        let tmp = TempDir::new().unwrap();
        set_settings_for_test(on(5));
        assert!(!append(tmp.path(), &["{\"n\":1}", "{\"n\":2}"], MAX, false, WAIT).unwrap());
        assert!(append(tmp.path(), &["{\"n\":3}"], MAX, true, WAIT).unwrap());
        let first = std::fs::read_to_string(tmp.path().join(rotated_name(1))).unwrap();
        assert_eq!(first, "{\"n\":1}\n{\"n\":2}\n");
        assert_eq!(journal(tmp.path()), "{\"n\":3}\n");

        let empty = TempDir::new().unwrap();
        let root = empty.path().join("never-made");
        assert!(!append(&root, &[], MAX, true, WAIT).unwrap());
        assert!(!root.exists());
    }

    #[test]
    fn a_partial_last_line_is_terminated_before_rotating() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join(JOURNAL_FILE), "{\"n\":1}\n{\"tor").unwrap();
        set_settings_for_test(on(5));
        append(tmp.path(), &["{\"n\":2}"], MAX, true, WAIT).unwrap();
        let first = std::fs::read_to_string(tmp.path().join(rotated_name(1))).unwrap();
        assert!(first.ends_with('\n'), "{first:?}");
        assert_eq!(journal(tmp.path()), "{\"n\":2}\n");
    }

    #[test]
    fn non_json_lines_rotate_like_any_other() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join(JOURNAL_FILE), "not json at all\n").unwrap();
        set_settings_for_test(on(5));
        append(tmp.path(), &["also not json"], MAX, true, WAIT).unwrap();
        assert_eq!(rotated(tmp.path()), vec![rotated_name(1)]);
    }

    #[test]
    fn a_failed_move_appends_to_the_unrotated_file_with_one_warning() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root ignores the directory's mode
        }
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("koto");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(JOURNAL_FILE), "{\"n\":1}\n").unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
        set_settings_for_test(on(5));
        let first = append(&root, &["{\"n\":2}"], MAX, true, WAIT);
        let second = append(&root, &["{\"n\":3}"], MAX, true, WAIT);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        first.unwrap();
        second.unwrap();
        assert_eq!(journal(&root), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
        assert!(rotated(&root).is_empty());
        assert_eq!(warnings_for_test().len(), 1, "{:?}", warnings_for_test());
    }

    #[test]
    fn retention_removes_old_files_no_position_needs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(on(5));
        for n in 0..3 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        // Two rotations so far; age the oldest past the bound.
        assert_eq!(rotated(root), vec![rotated_name(1), rotated_name(2)]);
        set_mtime_days_ago(&root.join(rotated_name(1)), 31);
        set_mtime_days_ago(&root.join(rotated_name(2)), 29);
        append(root, &["{\"n\":3}"], MAX, true, WAIT).unwrap();
        // File 1 is gone; file 2 is inside the bound; file 3 is new.
        assert_eq!(rotated(root), vec![rotated_name(2), rotated_name(3)]);
    }

    #[test]
    fn the_newest_rotated_file_is_kept_so_numbering_never_restarts() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(Settings {
            rotate_bytes: 5,
            retain_days: 0,
            reader_stale_days: 90,
            max_total_bytes: 0,
        });
        for n in 0..6 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
            if n > 0 {
                // With a zero-day bound only the newest survives each pass.
                assert_eq!(rotated(root), vec![rotated_name(n)]);
            }
        }
    }

    #[test]
    fn an_idle_journal_keeps_its_rotated_file_when_it_finally_rotates() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(on(5));
        append(root, &["{\"n\":0}"], MAX, true, WAIT).unwrap();
        append(root, &["{\"n\":1}"], MAX, true, WAIT).unwrap();
        // File 1 exists; the active journal then sits idle for 40 days.
        set_mtime_days_ago(&root.join(JOURNAL_FILE), 40);
        set_mtime_days_ago(&root.join(rotated_name(1)), 41);
        append(root, &["{\"n\":2}"], MAX, true, WAIT).unwrap();
        // File 1 is old and goes; file 2 was rotated just now, so it counts
        // as new whatever its last append's age.
        assert_eq!(rotated(root), vec![rotated_name(2)]);
        let age = SystemTime::now()
            .duration_since(
                std::fs::metadata(root.join(rotated_name(2)))
                    .unwrap()
                    .modified()
                    .unwrap(),
            )
            .unwrap();
        assert!(age < Duration::from_secs(60), "{age:?}");
    }

    fn write_position(root: &Path, id: &str, file: &Path, offset: u64) {
        let meta = std::fs::metadata(file).unwrap();
        let dir = root.join(READERS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{id}.json")),
            format!(
                "{{\"v\":1,\"dev\":{},\"inode\":{},\"offset\":{offset}}}",
                meta.dev(),
                meta.ino()
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_position_keeps_its_file_and_newer_ones_past_the_bound() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(on(5));
        for n in 0..4 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        // Rotated 1, 2, 3; a lagging reader mid-way through file 2, a
        // reader at the end of file 2 (which needs only 3 on).
        write_position(root, "lagging", &root.join(rotated_name(2)), 2);
        write_position(root, "caught-up", &root.join(rotated_name(3)), 0);
        for n in 1..=3 {
            set_mtime_days_ago(&root.join(rotated_name(n)), 40);
        }
        append(root, &["{\"n\":4}"], MAX, true, WAIT).unwrap();
        assert_eq!(
            rotated(root),
            vec![rotated_name(2), rotated_name(3), rotated_name(4)]
        );

        // The lagging reader finishes file 2.
        let len = std::fs::metadata(root.join(rotated_name(2))).unwrap().len();
        write_position(root, "lagging", &root.join(rotated_name(2)), len);
        set_mtime_days_ago(&root.join(rotated_name(4)), 40);
        append(root, &["{\"n\":5}"], MAX, true, WAIT).unwrap();
        // File 2 goes; 3 and everything newer stay, 4 included despite its
        // age, because the readers still need file 3 onward.
        assert_eq!(
            rotated(root),
            vec![rotated_name(3), rotated_name(4), rotated_name(5)]
        );
    }

    #[test]
    fn stale_or_broken_positions_protect_nothing_and_are_named() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        set_settings_for_test(on(5));
        for n in 0..2 {
            append(root, &[&format!("{{\"n\":{n}}}")], MAX, true, WAIT).unwrap();
        }
        write_position(root, "stale", &root.join(rotated_name(1)), 0);
        set_mtime_days_ago(&root.join(READERS_DIR).join("stale.json"), 91);
        std::fs::write(root.join(READERS_DIR).join("broken.json"), "{not json").unwrap();
        set_mtime_days_ago(&root.join(rotated_name(1)), 40);
        append(root, &["{\"n\":2}"], MAX, true, WAIT).unwrap();
        assert!(!root.join(rotated_name(1)).exists());
        let warnings = warnings_for_test().join("\n");
        assert!(warnings.contains("stale.json"), "{warnings}");
        assert!(warnings.contains("broken.json"), "{warnings}");
    }

    /// A rotation that is slow under the lock (held here just before the
    /// rotated file's `sync_data`, well past the bound) runs to the end,
    /// while a writer waiting behind it gives up at its own bound, having
    /// written and rotated nothing. The bound covers taking the lock, not
    /// the work done while holding it.
    #[test]
    fn a_slow_rotation_finishes_while_a_writer_behind_it_gives_up_at_its_bound() {
        use std::sync::mpsc;
        use std::time::Instant;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::write(root.join(JOURNAL_FILE), "{\"n\":1}\n").unwrap();
        let bound = Duration::from_millis(50);
        let (inside_tx, inside_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let rotating = {
            let root = root.clone();
            std::thread::spawn(move || {
                set_settings_for_test(on(5));
                hold_next_rotation_for_test(move || {
                    inside_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                });
                let started = Instant::now();
                let result = append(&root, &["{\"n\":2}"], MAX, true, bound);
                (result.map_err(|e| format!("{e:#}")), started.elapsed())
            })
        };
        inside_rx.recv().unwrap();

        // The rotating writer holds the lock inside its slow step.
        set_settings_for_test(on(5));
        let started = Instant::now();
        let err = append(&root, &["{\"n\":3}"], MAX, true, bound).unwrap_err();
        let waited = started.elapsed();
        assert!(
            format!("{err:#}").contains("held by another writer"),
            "{err:#}"
        );
        assert!(waited >= bound, "{waited:?}");
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        assert!(rotated(&root).is_empty());
        assert_eq!(journal(&root), "{\"n\":1}\n");

        // Keep the slow step going past twice the bound, then let it finish.
        std::thread::sleep(bound * 2);
        release_tx.send(()).unwrap();
        let (result, took) = rotating.join().unwrap();
        assert_eq!(result, Ok(true));
        assert!(took >= bound * 3, "{took:?}");
        assert_eq!(rotated(&root), vec![rotated_name(1)]);
        let first = std::fs::read_to_string(root.join(rotated_name(1))).unwrap();
        assert_eq!(first, "{\"n\":1}\n");
        assert_eq!(journal(&root), "{\"n\":2}\n");
    }

    /// A rotation slower than its writer's whole bound still delivers the
    /// batch it rotated for. The rotator holds its slow step past its bound
    /// while a second writer waits behind it with a longer one; once the
    /// rotation lets go, the second writer follows the move to the fresh
    /// file and writes there too, so the two contend for the fresh file's
    /// lock. The rotator's wait for that lock is a fresh one, not what its
    /// slow step left, so both batches land in the fresh file.
    #[test]
    fn a_rotation_slower_than_its_bound_still_writes_its_batch() {
        use std::sync::mpsc;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        // Past a 30-byte bound, so the first write rotates; the fresh file
        // stays under it with both batches in.
        let old = "{\"n\":1,\"pad\":\"xxxxxxxxxxxxxxxxxxxxxxxx\"}\n";
        std::fs::write(root.join(JOURNAL_FILE), old).unwrap();
        let bound = Duration::from_millis(100);
        let (inside_tx, inside_rx) = mpsc::channel::<()>();
        let rotating = {
            let root = root.clone();
            std::thread::spawn(move || {
                set_settings_for_test(on(30));
                hold_next_rotation_for_test(move || {
                    inside_tx.send(()).unwrap();
                    std::thread::sleep(bound * 3);
                });
                append(&root, &["{\"n\":2}"], MAX, true, bound).map_err(|e| format!("{e:#}"))
            })
        };
        inside_rx.recv().unwrap();
        // The second writer, rotation on too, waits out the slow step.
        set_settings_for_test(on(30));
        append(&root, &["{\"n\":3}"], MAX, true, WAIT).unwrap();
        assert_eq!(rotating.join().unwrap(), Ok(true));

        assert_eq!(rotated(&root), vec![rotated_name(1)]);
        let first = std::fs::read_to_string(root.join(rotated_name(1))).unwrap();
        assert_eq!(first, old);
        let mut fresh: Vec<String> = journal(&root).lines().map(str::to_string).collect();
        fresh.sort();
        assert_eq!(fresh, vec!["{\"n\":2}", "{\"n\":3}"]);
    }
}
