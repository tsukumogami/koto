//! Files of journal records left by processes that ended before they could
//! write them.
//!
//! A koto command that can't take the journal's lock keeps its records in
//! memory (see [`super::kept`]), and most commands end moments later. So at
//! exit it saves what it still holds to a file of its own in
//! `_run_journal.waiting/` beside the journal, which needs no journal lock,
//! and the next koto process to write to the journal appends the records of
//! those files first ([`take_in`]), oldest file first, and removes them.
//!
//! ## Never half a file
//!
//! A file is written under a `.tmp` name, flushed, then renamed to
//! `<time>-<pid>-<n>.jsonl`, and only that name is ever read. The writer
//! holds an `flock` on the `.tmp` file from before its first byte until the
//! rename, so [`sweep`] can tell a file whose writer is gone (its lock is
//! free) from one still being written, however slowly.
//!
//! ## Never a record twice
//!
//! Appending the lines and removing the file are two steps, and a process
//! can be killed in between. So before the first line is appended, the file
//! is renamed to claim its place: `<time>-<pid>-<n>.<dev>-<ino>-<offset>-<skip>.jsonl`
//! names the journal file (device and inode, in hex), the offset its lines
//! are about to go to, and how many of its lines were in the journal before.
//! The journal's lock is held from the choice of offset to the last line, so
//! nothing else lands there. A process that finds a claimed file compares
//! the bytes at that place with the file's lines: the ones that are there
//! were written, and only the rest are appended. The claims are flushed
//! before the lines and the lines before the files are removed, so this
//! holds after a power loss too. When no journal file with that inode is
//! left, because retention or a person removed it, no journal holds the
//! lines, and all that the claim covers are appended. An inode used again
//! for a new journal is no trouble: its bytes at that place are others.
//!
//! Two processes never take the files in together: the journal's lock is
//! held throughout, and so is an `flock` on the directory, which still
//! holds when the journal was moved or deleted and two processes have
//! locked two different files.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{rotate, JOURNAL_FILE};
use crate::engine::jsonl_append::{append_current_with, ends_mid_line, UnderLock};

/// The directory of waiting files, beside the journal. koto versions that
/// don't know it ignore it, as they do any name that isn't a journal file.
pub(super) const WAITING_DIR: &str = "_run_journal.waiting";

/// The most files, and bytes in them, that may wait. A process that would
/// pass either drops its records and saves only their number, for which
/// twice as much is allowed. Processes that save at the same moment don't
/// see each other's file, so the total can end up over by theirs.
pub(super) const MAX_FILES: usize = 1024;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Where a file's lines were about to be appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Claim {
    dev: u64,
    ino: u64,
    offset: u64,
    /// How many of the file's first lines were in the journal already.
    skip: usize,
}

struct Waiting {
    /// `<time>-<pid>-<n>`, which sorts by time.
    stem: String,
    claim: Option<Claim>,
    path: PathBuf,
    len: u64,
}

/// The stem and claim of a waiting file's name, `None` for any other name.
fn parse_name(name: &str) -> Option<(&str, Option<Claim>)> {
    let mut parts = name.strip_suffix(".jsonl")?.split('.');
    let stem = parts.next()?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if stem.split('-').count() != 3 || !stem.split('-').all(digits) {
        return None;
    }
    let claim = match parts.next() {
        None => None,
        Some(text) => {
            let mut fields = text.split('-');
            let claim = Claim {
                dev: u64::from_str_radix(fields.next()?, 16).ok()?,
                ino: u64::from_str_radix(fields.next()?, 16).ok()?,
                offset: fields.next()?.parse().ok()?,
                skip: fields.next()?.parse().ok()?,
            };
            if fields.next().is_some() {
                return None;
            }
            Some(claim)
        }
    };
    parts.next().is_none().then_some((stem, claim))
}

/// The waiting files in `dir`, oldest first, and the `.tmp` files. Links,
/// directories and names koto doesn't write are left out. No directory is
/// no files.
fn list(dir: &Path) -> (Vec<Waiting>, Vec<PathBuf>) {
    let (mut files, mut unfinished) = (Vec::new(), Vec::new());
    // A link in the directory's place is never followed.
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir()) {
        return (files, unfinished);
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        // `DirEntry::metadata` doesn't follow a link either.
        let Some(meta) = entry.metadata().ok().filter(|m| m.is_file()) else {
            continue;
        };
        if name.ends_with(".tmp") {
            unfinished.push(entry.path());
        } else if let Some((stem, claim)) = parse_name(name) {
            files.push(Waiting {
                stem: stem.to_string(),
                claim,
                path: entry.path(),
                len: meta.len(),
            });
        }
    }
    files.sort_by(|a, b| a.stem.cmp(&b.stem));
    (files, unfinished)
}

/// Take `file`'s `flock` without waiting.
fn try_lock(file: &File) -> bool {
    // SAFETY: flock on a descriptor borrowed for the call.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Whether `path` still names `file`.
fn still_at(path: &Path, file: &File) -> bool {
    match (std::fs::symlink_metadata(path), file.metadata()) {
        (Ok(p), Ok(f)) => p.dev() == f.dev() && p.ino() == f.ino(),
        _ => false,
    }
}

fn open_no_follow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Remove the unfinished files whose writer is gone. A writer holds its
/// file's lock until the file has its final name, so a free lock means it
/// died; one that hasn't taken the lock yet finds its file gone when it has,
/// and starts another.
fn sweep(unfinished: &[PathBuf]) {
    for path in unfinished {
        if let Ok(file) = open_no_follow(path) {
            if try_lock(&file) && still_at(path, &file) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Save `lines` to a waiting file for the journal under `root`. With
/// `marks_only`, the lines say how many records were dropped, and twice the
/// usual total is allowed.
pub(super) fn save(root: &Path, lines: &[String], marks_only: bool) -> io::Result<()> {
    let dir = root.join(WAITING_DIR);
    std::fs::create_dir_all(root)?;
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if !std::fs::symlink_metadata(&dir)?.file_type().is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let (files, _) = list(&dir);
    let allowed = if marks_only { 2 } else { 1 };
    let bytes = files.iter().map(|f| f.len).sum::<u64>() + text.len() as u64;
    if files.len() >= allowed * MAX_FILES || bytes > allowed as u64 * MAX_BYTES {
        return Err(io::Error::other(format!("{} is full", dir.display())));
    }

    // Another process's sweep can remove a file in the moment before its
    // lock is taken, and then this one starts over.
    for n in 0..8 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let stem = format!("{nanos:020}-{}-{n}", std::process::id());
        let tmp = dir.join(format!("{stem}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        if !try_lock(&file) || !still_at(&tmp, &file) {
            continue;
        }
        let (first, rest) = text.split_at(text.len() / 2);
        let saved = file
            .write_all(first.as_bytes())
            .and_then(|()| {
                hold("saving");
                file.write_all(rest.as_bytes())
            })
            .and_then(|()| file.sync_data())
            .and_then(|()| std::fs::rename(&tmp, dir.join(format!("{stem}.jsonl"))));
        if saved.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return saved;
    }
    Err(io::Error::other(format!(
        "files keep disappearing from {}",
        dir.display()
    )))
}

/// Append the records of every waiting file to the journal under `root` and
/// remove the files, waiting at most `lock_wait` for the journal's lock.
/// Returns how long it waited for that lock, not counting the work done
/// while holding it; with no files the lock isn't asked for. An error leaves
/// every file that isn't wholly in the journal for the next write, which
/// appends only what is missing.
///
/// The records go to the file at the journal's path, whatever its size: the
/// caller's own append, which follows, is the one that rotates. That holds
/// for a file whose move a crash cut short too: these are the last lines it
/// gets before the caller finishes the move.
pub(super) fn take_in(root: &Path, max: usize, lock_wait: Duration) -> anyhow::Result<Duration> {
    let dir = root.join(WAITING_DIR);
    let (files, unfinished) = list(&dir);
    sweep(&unfinished);
    if files.is_empty() {
        return Ok(Duration::ZERO);
    }
    let started = std::time::Instant::now();
    append_current_with(
        root,
        &root.join(JOURNAL_FILE),
        Some(lock_wait),
        &mut |_, _| UnderLock::Write,
        &mut |journal| {
            let waited = started.elapsed();
            append_files(root, &dir, max, journal)?;
            Ok(waited)
        },
    )
}

/// [`take_in`]'s work under the journal's lock.
fn append_files(root: &Path, dir: &Path, max: usize, journal: &mut File) -> io::Result<()> {
    let guard = open_no_follow(dir)?;
    if !try_lock(&guard) {
        // Another process is taking them in, through a journal file that
        // has since been moved or deleted.
        return Ok(());
    }
    let meta = journal.metadata()?;
    let mut end = meta.len();
    if ends_mid_line(journal, end) {
        journal.write_all(b"\n")?;
        end += 1;
    }

    let mut finished = Vec::new();
    let mut texts = Vec::new();
    // Listed again, since another process may have taken some in while this
    // one waited for the lock.
    for file in list(dir).0 {
        let Some(lines) = read_lines(&file.path, max) else {
            continue;
        };
        let mut skip = 0;
        if let Some(claim) = file.claim {
            skip = claim.skip.min(lines.len());
            skip += written_at(root, journal, &claim, &lines[skip..]);
        }
        let text = lines[skip..].concat();
        if text.is_empty() {
            finished.push(file.path);
            continue;
        }
        let claimed = dir.join(format!(
            "{}.{:x}-{:x}-{end}-{skip}.jsonl",
            file.stem,
            meta.dev(),
            meta.ino()
        ));
        // Not claimed, not appended: it couldn't be removed either.
        if std::fs::rename(&file.path, &claimed).is_ok() {
            end += text.len() as u64;
            texts.push(text);
            finished.push(claimed);
        }
    }
    if finished.is_empty() {
        return Ok(());
    }
    // Not every filesystem flushes a directory; one that doesn't only
    // weakens the claim against a power loss.
    let _ = guard.sync_all();
    hold("claimed");
    for line in texts.iter().flat_map(|t| t.split_inclusive('\n')) {
        journal.write_all(line.as_bytes())?;
    }
    journal.sync_data()?;
    hold("appended");
    for path in finished {
        // One that stays is claimed, so it is recognised next time.
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// The lines of a waiting file, each with its newline. A line that isn't a
/// whole JSON object within `max` was not written by koto and is left out.
/// `None` when the file can't be read.
fn read_lines(path: &Path, max: usize) -> Option<Vec<String>> {
    let mut bytes = Vec::new();
    open_no_follow(path)
        .ok()?
        .take(2 * MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = |line: &str| {
        line.ends_with('\n')
            && line.len() <= max
            && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(line).is_ok()
    };
    Some(
        String::from_utf8_lossy(&bytes)
            .split_inclusive('\n')
            .filter(|line| whole(line))
            .map(str::to_string)
            .collect(),
    )
}

/// How many of `lines` are in the journal, one after the other, from the
/// place `claim` names. The file it names is `journal`, or a rotated one
/// under `root`. None when it is neither: then no journal file holds them.
fn written_at(root: &Path, journal: &File, claim: &Claim, lines: &[String]) -> usize {
    let is_claimed = |m: &std::fs::Metadata| m.dev() == claim.dev && m.ino() == claim.ino;
    let rotated;
    let file = if journal.metadata().is_ok_and(|m| is_claimed(&m)) {
        journal
    } else {
        let found = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_str()
                    .and_then(rotate::rotated_sequence)
                    .is_some()
                    && e.metadata().is_ok_and(|m| is_claimed(&m))
            });
        match found.and_then(|e| open_no_follow(&e.path()).ok()) {
            Some(f) => {
                rotated = f;
                &rotated
            }
            None => return 0,
        }
    };
    let mut offset = claim.offset;
    let mut there = Vec::new();
    lines
        .iter()
        .take_while(|line| {
            there.resize(line.len(), 0);
            let same = file.read_exact_at(&mut there, offset).is_ok() && there == line.as_bytes();
            offset += line.len() as u64;
            same
        })
        .count()
}

/// `<step>:<path>`: in a debug build, the process stops at that step of
/// saving or taking in files, so the binary's tests can kill it there or
/// run another beside it. It creates the file at `<path>` and goes on when
/// the test removes it, or after a minute. Release builds don't read it.
#[cfg(all(not(test), debug_assertions))]
const HOLD_TEST_ENV: &str = "KOTO_TEST_JOURNAL_WAITING_HOLD";

#[cfg(all(not(test), debug_assertions))]
fn hold(step: &str) {
    let Ok(value) = std::env::var(HOLD_TEST_ENV) else {
        return;
    };
    let Some(marker) = value
        .strip_prefix(step)
        .and_then(|rest| rest.strip_prefix(':'))
    else {
        return;
    };
    if File::create_new(marker).is_err() {
        return;
    }
    let started = std::time::Instant::now();
    while Path::new(marker).exists() && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(any(test, not(debug_assertions)))]
fn hold(_step: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(200);
    const MAX: usize = 4096;

    fn line(n: usize) -> String {
        format!("{{\"n\":{n}}}")
    }

    fn journal(root: &Path) -> String {
        std::fs::read_to_string(root.join(JOURNAL_FILE)).unwrap_or_default()
    }

    fn names(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root.join(WAITING_DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Give the one waiting file under `root` a claim on `offset` of the
    /// file at `journal`, as a process killed after claiming it leaves it.
    fn claim(root: &Path, journal: &Path, offset: usize, skip: usize) {
        let dir = root.join(WAITING_DIR);
        let name = names(root).remove(0);
        let (stem, _) = parse_name(&name).unwrap();
        let meta = std::fs::metadata(journal).unwrap();
        let claimed = format!(
            "{stem}.{:x}-{:x}-{offset}-{skip}.jsonl",
            meta.dev(),
            meta.ino()
        );
        std::fs::rename(dir.join(&name), dir.join(claimed)).unwrap();
    }

    #[test]
    fn names_parse_with_and_without_a_claim() {
        assert_eq!(parse_name("01-2-0.jsonl"), Some(("01-2-0", None)));
        let claim = Claim {
            dev: 0x1f,
            ino: 0xa0,
            offset: 12,
            skip: 3,
        };
        assert_eq!(
            parse_name("01-2-0.1f-a0-12-3.jsonl"),
            Some(("01-2-0", Some(claim)))
        );
        for other in [
            "01-2-0.tmp",
            "01-2.jsonl",
            "notes.jsonl",
            "01-2-x.jsonl",
            "01-2-0.1f-a0-12.jsonl",
            "01-2-0.1f-a0-12-3-4.jsonl",
            "01-2-0.1f-a0-12-3.x.jsonl",
        ] {
            assert_eq!(parse_name(other), None, "{other}");
        }
    }

    #[test]
    fn files_are_taken_in_oldest_first_and_removed() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        assert_eq!(take_in(root, MAX, WAIT).unwrap(), Duration::ZERO);
        assert!(!root.join(JOURNAL_FILE).exists());
        save(root, &[line(1), line(2)], false).unwrap();
        save(root, &[line(3)], false).unwrap();
        let dir = std::fs::metadata(root.join(WAITING_DIR)).unwrap();
        assert_eq!(dir.mode() & 0o777, 0o700);
        for name in names(root) {
            let file = std::fs::metadata(root.join(WAITING_DIR).join(name)).unwrap();
            assert_eq!(file.mode() & 0o777, 0o600);
        }
        take_in(root, MAX, WAIT).unwrap();
        assert_eq!(journal(root), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
        assert!(names(root).is_empty());
    }

    /// Every point a taker can be killed at after its claim: with none,
    /// some, part of one, or all of the lines appended.
    #[test]
    fn a_claimed_file_is_finished_without_repeating_a_line() {
        let whole = "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n";
        for (there, expected) in [
            ("", format!("old\n{whole}")),
            ("{\"n\":1}\n", format!("old\n{whole}")),
            (
                "{\"n\":1}\n{\"n\"",
                "old\n{\"n\":1}\n{\"n\"\n{\"n\":2}\n{\"n\":3}\n".to_string(),
            ),
            (whole, format!("old\n{whole}")),
        ] {
            // The journal goes on after the kill, and may be rotated.
            for rotated in [false, true] {
                let at = tempfile::tempdir().unwrap();
                let root = at.path();
                let path = root.join(JOURNAL_FILE);
                std::fs::write(&path, format!("old\n{there}")).unwrap();
                save(root, &[line(1), line(2), line(3)], false).unwrap();
                claim(root, &path, 4, 0);
                let mut before = String::new();
                if rotated {
                    let to = root.join(rotate::rotated_name(1));
                    std::fs::rename(&path, &to).unwrap();
                    before = std::fs::read_to_string(to).unwrap();
                    if !before.ends_with('\n') {
                        before.push('\n');
                    }
                }
                take_in(root, MAX, WAIT).unwrap();
                assert_eq!(before + &journal(root), expected, "{there:?} {rotated}");
                assert!(names(root).is_empty());
            }
        }
    }

    #[test]
    fn a_second_claim_counts_the_lines_the_first_one_wrote() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        let path = root.join(JOURNAL_FILE);
        std::fs::write(&path, "{\"n\":1}\nother\n{\"n\":2}\n").unwrap();
        save(root, &[line(1), line(2), line(3)], false).unwrap();
        claim(root, &path, 14, 1);
        take_in(root, MAX, WAIT).unwrap();
        assert_eq!(journal(root), "{\"n\":1}\nother\n{\"n\":2}\n{\"n\":3}\n");
    }

    /// The journal a file was claimed against can be gone by the next write,
    /// and the new one can have its inode. No journal has the lines then.
    #[test]
    fn a_claim_on_a_journal_that_is_gone_writes_every_line() {
        for reused in [false, true] {
            let at = tempfile::tempdir().unwrap();
            let root = at.path();
            let path = root.join(JOURNAL_FILE);
            std::fs::write(&path, "old\n{\"n\":1}\n{\"n\":2}\n").unwrap();
            save(root, &[line(1), line(2)], false).unwrap();
            claim(root, &path, 4, 0);
            let mut start = "";
            if reused {
                start = "{\"another\":\"journal\"}\n";
                std::fs::write(&path, start).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
                // Something else takes the inode, if anything does.
                std::fs::write(root.join("other"), "").unwrap();
            }
            take_in(root, MAX, WAIT).unwrap();
            assert_eq!(journal(root), format!("{start}{{\"n\":1}}\n{{\"n\":2}}\n"));
            assert!(names(root).is_empty());
        }
    }

    /// Takers that find the same files write each line once between them,
    /// also when the journal is moved and they lock different files.
    #[test]
    fn takers_that_find_the_same_files_write_each_line_once() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        for n in 0..40 {
            save(root, &[line(n)], false).unwrap();
        }
        let start = std::sync::Barrier::new(5);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    start.wait();
                    take_in(root, MAX, Duration::from_secs(30)).unwrap();
                });
            }
            start.wait();
            let _ = std::fs::rename(root.join(JOURNAL_FILE), root.join(rotate::rotated_name(1)));
        });
        // A taker that found the directory in use left its files to others.
        take_in(root, MAX, WAIT).unwrap();
        let moved = std::fs::read_to_string(root.join(rotate::rotated_name(1)));
        let all = moved.unwrap_or_default() + &journal(root);
        let expected: Vec<String> = (0..40).map(line).collect();
        assert_eq!(all.lines().collect::<Vec<_>>(), expected);
        assert!(names(root).is_empty());
    }

    /// One that finds another at work on the files leaves them alone.
    #[test]
    fn files_another_process_is_taking_in_are_left_to_it() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        save(root, &[line(1)], false).unwrap();
        let other = File::open(root.join(WAITING_DIR)).unwrap();
        assert!(try_lock(&other));
        take_in(root, MAX, WAIT).unwrap();
        assert_eq!((journal(root).as_str(), names(root).len()), ("", 1));
        drop(other);
        take_in(root, MAX, WAIT).unwrap();
        assert_eq!(journal(root), "{\"n\":1}\n");
    }

    #[test]
    fn an_unfinished_file_is_never_read_and_goes_once_its_writer_has() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        save(root, &[line(1)], false).unwrap();
        let tmp = root.join(WAITING_DIR).join("01-2-0.tmp");
        std::fs::write(&tmp, "{\"n\":9}\n{\"n\"").unwrap();
        let writer = File::open(&tmp).unwrap();
        assert!(try_lock(&writer));
        take_in(root, MAX, WAIT).unwrap();
        assert!(tmp.exists(), "its writer still holds it");
        drop(writer);
        take_in(root, MAX, WAIT).unwrap();
        assert!(!tmp.exists());
        assert_eq!(journal(root), "{\"n\":1}\n");
    }

    #[test]
    fn links_and_foreign_files_are_left_alone() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        save(root, &[line(1)], false).unwrap();
        let dir = root.join(WAITING_DIR);
        let target = root.join("target");
        std::fs::write(&target, "{\"n\":9}\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("01-2-0.jsonl")).unwrap();
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        // A file of the right name with lines that aren't records.
        std::fs::write(
            dir.join("01-2-1.jsonl"),
            "[1]\nnot json\n{\"n\":2}\n{\"n\":3",
        )
        .unwrap();
        take_in(root, MAX, WAIT).unwrap();
        assert_eq!(journal(root), "{\"n\":2}\n{\"n\":1}\n");
        assert_eq!(names(root), ["01-2-0.jsonl", "notes.txt"]);
        assert!(target.exists());
    }

    #[test]
    fn a_link_in_the_directorys_place_is_refused() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path().join("home");
        let elsewhere = at.path().join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(WAITING_DIR)).unwrap();
        assert!(save(&root, &[line(1)], false).is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        std::fs::write(elsewhere.join("01-2-0.jsonl"), "{\"n\":1}\n").unwrap();
        take_in(&root, MAX, WAIT).unwrap();
        assert!(!root.join(JOURNAL_FILE).exists());
    }

    #[test]
    fn the_number_of_files_and_their_bytes_are_bounded() {
        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        save(root, &[line(0)], false).unwrap();
        let dir = root.join(WAITING_DIR);
        for n in 1..MAX_FILES {
            std::fs::write(dir.join(format!("01-2-{n}.jsonl")), "").unwrap();
        }
        let e = save(root, &[line(1)], false).unwrap_err();
        assert!(e.to_string().ends_with("is full"), "{e}");
        save(root, &[line(1)], true).unwrap();

        let at = tempfile::tempdir().unwrap();
        let root = at.path();
        save(root, &[line(0)], false).unwrap();
        let big = File::create(root.join(WAITING_DIR).join("01-2-1.jsonl")).unwrap();
        big.set_len(MAX_BYTES).unwrap();
        assert!(save(root, &[line(1)], false).is_err());
        save(root, &[line(1)], true).unwrap();
        big.set_len(2 * MAX_BYTES).unwrap();
        assert!(save(root, &[line(1)], true).is_err());
    }
}
