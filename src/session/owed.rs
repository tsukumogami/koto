//! What a cloud session's bucket hasn't confirmed: the owed record
//! (DESIGN-koto-cloud-write-integrity, Decision 4).
//!
//! `cloud-owed.json` ([`OWED_RECORD_FILE`]) in the session's local
//! directory holds the owed object classes other than context keys, which
//! keep their own record (`cloud-ctx-owed.json`,
//! [`crate::session::sync_stamp::OwedKeys`]). A class is marked before the
//! local write that makes it owed, so a process stopped between the write
//! and its push leaves it listed, and cleared once the bucket's response to
//! a push confirms the object. [`owed`] is the one reader: it unions this
//! record, the context keys, the summary flag
//! ([`crate::session::sync_stamp::SUMMARY_OWED_FILE`]) and an open batch.
//!
//! The record is host-local bookkeeping, like the sync stamps beside it:
//! every push names the objects it uploads, so nothing ever uploads it, and
//! no pull or import writes it.
//!
//! Each mark carries a fresh number. A push reads the number before it
//! reads the bytes it sends ([`pending`]) and clears the class only when
//! the number is still the one it read ([`confirm`]): a write marked by
//! another process after the push read its bytes stays owed, since those
//! bytes didn't carry it.
//!
//! A record that can't be parsed reads as every required class owed, so
//! damage to it can make koto push again or refuse, but never skip.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::session::object_names;

/// File name of the owed record inside a session's local directory.
pub const OWED_RECORD_FILE: &str = "cloud-owed.json";

/// File name of the lock every change of [`OWED_RECORD_FILE`] is made
/// under: several koto processes on one host can write one session at once.
pub const OWED_RECORD_LOCK_FILE: &str = "cloud-owed.lock";

/// File name of the lock every writing command holds on the session for as
/// long as it runs ([`hold_writer`]): shared while it writes and pushes,
/// exclusive while it settles what an earlier command left owed.
pub const WRITERS_LOCK_FILE: &str = "cloud-writers.lock";

/// The writers lock of a session, held until it is dropped.
#[derive(Debug)]
pub struct WriterHold {
    #[cfg(unix)]
    file: std::fs::File,
}

impl WriterHold {
    /// Go on holding the lock shared, so other writers of the session run
    /// beside this one and only a settle waits for it.
    pub fn share(&self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // A failed conversion leaves the lock as it was: exclusive, which
            // makes other writers wait for this command, and loses nothing.
            let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_SH) };
        }
    }
}

/// Take the writers lock of the session in `dir` for a writing command,
/// and say whether no other writing command of the session is running on
/// this host. `Some((hold, true))`: the lock is held exclusive, so what the
/// record lists owed was left by a command that has ended, and this one may
/// settle it before calling [`WriterHold::share`]. `Some((hold, false))`:
/// another writer is running and holds marks of its own that it is still
/// pushing, so this command settles nothing; the lock is held shared. `None`
/// when the lock can't be taken (no directory, say), which reads as alone,
/// as every command did before the lock existed.
pub fn hold_writer(dir: &Path) -> Option<(WriterHold, bool)> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if !dir.is_dir() {
            return None;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(WRITERS_LOCK_FILE))
            .ok()?;
        let fd = file.as_raw_fd();
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some((WriterHold { file }, true));
        }
        // Held by another writer, or by a settle, which this waits out.
        if unsafe { libc::flock(fd, libc::LOCK_SH) } == 0 {
            return Some((WriterHold { file }, false));
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// A class of object a cloud session pushes. The first five are required:
/// a session isn't in the bucket until each is confirmed. The rest are
/// optional and may stay owed without failing a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwedClass {
    StateLog,
    Template,
    Context,
    ContextManifest,
    VersionRecord,
    Summary,
    NameIndex,
    /// Pointers and pin records.
    Pointers,
}

impl OwedClass {
    /// Every required class, in the order a push sends them.
    pub const REQUIRED: [OwedClass; 5] = [
        OwedClass::StateLog,
        OwedClass::Template,
        OwedClass::Context,
        OwedClass::ContextManifest,
        OwedClass::VersionRecord,
    ];

    /// Whether the session isn't in the bucket until this class is
    /// confirmed.
    pub fn required(self) -> bool {
        Self::REQUIRED.contains(&self)
    }
}

/// One owed object: a class, and for `context` the key.
///
/// Serializes as `{"object": "<class>"}`, or `{"object": "context", "key":
/// "<key>"}` for a context key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OwedObject {
    pub object: OwedClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl OwedObject {
    /// The object of a class other than `context`.
    pub fn class(object: OwedClass) -> Self {
        Self { object, key: None }
    }

    /// Context key `key`.
    pub fn context(key: &str) -> Self {
        Self {
            object: OwedClass::Context,
            key: Some(key.to_string()),
        }
    }
}

/// The record as stored: each owed class with the number of its last mark.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    owed: BTreeMap<OwedClass, u64>,
}

impl Record {
    /// The record in `dir`: empty when there is none, `Err` when it can't be
    /// read or doesn't parse.
    fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(OWED_RECORD_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} doesn't parse", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// [`Record::load`], with a record that can't be read standing for
    /// every required class owed.
    fn load_or_all_required(dir: &Path) -> Self {
        Self::load(dir).unwrap_or_else(|_| Self {
            owed: OwedClass::REQUIRED
                .iter()
                .filter(|c| **c != OwedClass::Context)
                .map(|c| (*c, fresh_mark()))
                .collect(),
        })
    }
}

/// A number no earlier mark of the session's record carries: the clock in
/// nanoseconds, mixed with the process id so two processes marking in the
/// same nanosecond differ.
fn fresh_mark() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    nanos ^ (u64::from(std::process::id()) << 40)
}

/// Record `class` owed in the session directory `dir`, before the local
/// write that makes it so. An error when the record can't be written or
/// `dir` doesn't exist: the write it precedes must not go on.
///
/// `context` keys are recorded in their own file
/// ([`crate::session::sync_stamp::mark_owed`]); marking the class here
/// records nothing.
///
/// The write is this process's own, and is noted as one
/// ([`crate::session::store_context::note_own_write`]) once the mark is
/// recorded: a mark that fails stops the write, so there is none to note.
/// [`mark_for_push`] marks a class and notes nothing.
pub fn mark(dir: &Path, class: OwedClass) -> anyhow::Result<()> {
    mark_for_push(dir, class)?;
    crate::session::store_context::note_own_write(dir);
    Ok(())
}

/// [`mark`] without noting a write: for an object owed because a push of it
/// failed, for a push of what this host already holds, and before a write
/// that notes itself when it is made.
pub fn mark_for_push(dir: &Path, class: OwedClass) -> anyhow::Result<()> {
    mark_new(dir, class).map(|_| ())
}

/// [`mark_for_push`], returning the mark it made when `class` wasn't owed
/// before, for a write that fails to take back with [`confirm`]: that leaves
/// a mark another writer set after this one. `None` when the class was owed
/// already, which a failed write changes nothing about.
pub fn mark_new(dir: &Path, class: OwedClass) -> anyhow::Result<Option<u64>> {
    if class == OwedClass::Context {
        return Ok(None);
    }
    let mut made = None;
    change(dir, |record| {
        let mark = fresh_mark();
        if record.owed.insert(class, mark).is_none() {
            made = Some(mark);
        }
    })?;
    Ok(made)
}

/// [`mark`] after a push that failed, which has its own error to report: a
/// record that can't be written is a warning.
pub fn mark_failed(dir: &Path, class: OwedClass) {
    if !dir.is_dir() {
        return;
    }
    if let Err(e) = mark_for_push(dir, class) {
        eprintln!("warning: cloud sync: recording what the bucket is owed failed: {e:#}");
    }
}

/// Remove `class` from the record in `dir` whatever its mark: the bucket
/// confirmed an object no later write can have changed. With no record
/// there is nothing to clear, and no lock is taken.
pub fn clear(dir: &Path, class: OwedClass) -> anyhow::Result<()> {
    if !dir.join(OWED_RECORD_FILE).exists() {
        return Ok(());
    }
    change(dir, |record| {
        record.owed.remove(&class);
    })
}

/// The mark `class` carries in `dir` before a push reads what it sends, to
/// hand to [`confirm`] once the bucket took it. `None` when the class isn't
/// owed, or the record can't be read: a push that began with nothing owed,
/// or with a damaged record, clears nothing.
pub fn pending(dir: &Path, class: OwedClass) -> Option<u64> {
    Record::load(dir).ok()?.owed.get(&class).copied()
}

/// Clear `class` from the record in `dir` once the bucket confirmed what a
/// push read after [`pending`] returned `seen`: only when the class still
/// carries that mark. A record that can't be changed is a warning; the
/// class stays owed, which costs a later push and loses nothing.
pub fn confirm(dir: &Path, class: OwedClass, seen: Option<u64>) {
    let Some(seen) = seen else {
        return;
    };
    let result = change(dir, |record| {
        if record.owed.get(&class) == Some(&seen) {
            record.owed.remove(&class);
        }
    });
    if let Err(e) = result {
        eprintln!("warning: cloud sync: recording what the bucket confirmed failed: {e:#}");
    }
}

/// Read, change and write back the record in `dir` under its lock. A
/// record that doesn't parse is changed as every required class owed. An
/// empty record is removed rather than written.
fn change(dir: &Path, f: impl FnOnce(&mut Record)) -> anyhow::Result<()> {
    if !dir.is_dir() {
        anyhow::bail!("session directory {} does not exist", dir.display());
    }
    #[cfg(unix)]
    let _lock =
        crate::session::local::LocalBackend::acquire_flock(&dir.join(OWED_RECORD_LOCK_FILE))?;
    let loaded = Record::load(dir);
    let damaged = loaded.is_err();
    let mut record = loaded.unwrap_or_else(|_| Record::load_or_all_required(dir));
    let before = record.clone();
    f(&mut record);
    if record == before && !damaged {
        return Ok(());
    }
    let path = dir.join(OWED_RECORD_FILE);
    if record.owed.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(&record).context("serializing the owed record")?;
    let tmp = dir.join(format!(".{}.{}.tmp", OWED_RECORD_FILE, std::process::id()));
    std::fs::write(&tmp, &bytes)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("writing {}", path.display()))
}

/// Rewrite a record in `dir` that can't be read as the one it stands for:
/// every required class owed, under fresh marks a push can confirm. Since
/// neither damaged record can say which context keys are owed, each of
/// `keys` (key, SHA-256 of this host's copy) is then listed owed, so a
/// settle pushes every key the session holds. Returns whether a record was
/// damaged; records that read are left as they are.
pub fn rewrite_damaged(dir: &Path, keys: &[(String, String)]) -> anyhow::Result<bool> {
    let record_damaged = dir.join(OWED_RECORD_FILE).exists() && Record::load(dir).is_err();
    let keys_damaged = crate::session::sync_stamp::OwedKeys::load(dir).is_err();
    if !record_damaged && !keys_damaged {
        return Ok(false);
    }
    // `change` writes a damaged record back as every required class.
    change(dir, |_| {})?;
    if keys_damaged {
        let path = dir.join(crate::session::sync_stamp::OWED_FILE);
        std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    }
    for (key, hash) in keys {
        crate::session::sync_stamp::mark_owed_for_push(dir, key, hash)?;
    }
    // The manifest that lists them goes up after them.
    mark_for_push(dir, OwedClass::ContextManifest)?;
    Ok(true)
}

/// Whether `owed` lists a required class: what fails a writing command.
pub fn any_required(owed: &[OwedObject]) -> bool {
    owed.iter().any(|o| o.object.required())
}

/// Everything the bucket hasn't confirmed of the session whose local
/// directory is `dir`, read from local files only, in class order:
///
/// - the classes in [`OWED_RECORD_FILE`], every required one when it
///   doesn't parse;
/// - each context key in `cloud-ctx-owed.json`, every required class when
///   that doesn't parse;
/// - `summary` when the summary flag is there;
/// - `state_log`, and with any key the batch wrote `context_manifest` and
///   each such key still on this host, while a batch is open: its writes
///   are in the local copy only until it is flushed.
///
/// `version_record` is listed whenever any other required class is, since
/// the version record describes them.
pub fn owed(dir: &Path) -> Vec<OwedObject> {
    use crate::session::sync_stamp::{summary_owed, OwedKeys};
    let mut all: std::collections::BTreeSet<OwedObject> = Record::load_or_all_required(dir)
        .owed
        .into_keys()
        .map(OwedObject::class)
        .collect();
    match OwedKeys::load(dir) {
        Ok(keys) => all.extend(keys.keys.keys().map(|k| OwedObject::context(k))),
        // Which keys are owed is unknown, so every required class is.
        Err(_) => all.extend(
            OwedClass::REQUIRED
                .iter()
                .filter(|c| **c != OwedClass::Context)
                .map(|c| OwedObject::class(*c)),
        ),
    }
    if summary_owed(dir) {
        all.insert(OwedObject::class(OwedClass::Summary));
    }
    let journal = crate::session::batch::Journal::new(dir);
    if journal.is_open() {
        all.insert(OwedObject::class(OwedClass::StateLog));
        // A journal that doesn't parse names no key here; the state log and
        // the version record listed for the batch are what a push must
        // settle either way.
        if let Ok(Some(batch)) = journal.pending() {
            if !batch.keys.is_empty() {
                all.insert(OwedObject::class(OwedClass::ContextManifest));
            }
            for key in batch.keys {
                // One that can't be a key of the session's fails the push
                // that settles the batch, which names it.
                if object_names::context_path("", &dir.join("ctx"), &key)
                    .is_ok_and(|path| path.is_file())
                    && !crate::session::context::is_host_local_key(&key)
                {
                    all.insert(OwedObject::context(&key));
                }
            }
        }
    }
    if all
        .iter()
        .any(|o| o.object.required() && o.object != OwedClass::VersionRecord)
    {
        all.insert(OwedObject::class(OwedClass::VersionRecord));
    }
    all.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(dir: &Path) -> Vec<OwedObject> {
        owed(dir)
    }

    #[test]
    fn nothing_is_owed_without_a_record() {
        let dir = tempfile::tempdir().unwrap();
        assert!(classes(dir.path()).is_empty());
    }

    #[test]
    fn a_marked_class_is_listed_with_the_version_record_until_cleared() {
        let dir = tempfile::tempdir().unwrap();
        mark(dir.path(), OwedClass::Template).unwrap();
        assert_eq!(
            classes(dir.path()),
            vec![
                OwedObject::class(OwedClass::Template),
                OwedObject::class(OwedClass::VersionRecord),
            ]
        );
        clear(dir.path(), OwedClass::Template).unwrap();
        assert!(classes(dir.path()).is_empty());
        assert!(!dir.path().join(OWED_RECORD_FILE).exists());
    }

    #[test]
    fn an_optional_class_alone_brings_no_version_record() {
        let dir = tempfile::tempdir().unwrap();
        mark(dir.path(), OwedClass::NameIndex).unwrap();
        mark(dir.path(), OwedClass::Pointers).unwrap();
        assert_eq!(
            classes(dir.path()),
            vec![
                OwedObject::class(OwedClass::NameIndex),
                OwedObject::class(OwedClass::Pointers),
            ]
        );
    }

    #[test]
    fn a_confirm_clears_only_the_mark_the_push_read() {
        let dir = tempfile::tempdir().unwrap();
        mark(dir.path(), OwedClass::StateLog).unwrap();
        let seen = pending(dir.path(), OwedClass::StateLog);
        assert!(seen.is_some());
        // Another write marked the class after the push read its bytes.
        std::thread::sleep(std::time::Duration::from_millis(2));
        mark(dir.path(), OwedClass::StateLog).unwrap();
        confirm(dir.path(), OwedClass::StateLog, seen);
        assert!(classes(dir.path()).contains(&OwedObject::class(OwedClass::StateLog)));
        let seen = pending(dir.path(), OwedClass::StateLog);
        confirm(dir.path(), OwedClass::StateLog, seen);
        assert!(classes(dir.path()).is_empty());
        // A push that began with nothing owed clears nothing marked since.
        mark(dir.path(), OwedClass::StateLog).unwrap();
        confirm(dir.path(), OwedClass::StateLog, None);
        assert!(!classes(dir.path()).is_empty());
    }

    #[test]
    fn a_record_that_does_not_parse_owes_every_required_class() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(OWED_RECORD_FILE), b"{not json").unwrap();
        let got = classes(dir.path());
        for class in [
            OwedClass::StateLog,
            OwedClass::Template,
            OwedClass::ContextManifest,
            OwedClass::VersionRecord,
        ] {
            assert!(
                got.contains(&OwedObject::class(class)),
                "{class:?}: {got:?}"
            );
        }
        assert!(got.iter().all(|o| o.object.required()), "{got:?}");
        // A damaged record is never read as cleared: a confirm leaves it.
        confirm(
            dir.path(),
            OwedClass::Template,
            pending(dir.path(), OwedClass::Template),
        );
        assert_eq!(classes(dir.path()), got);
        // Clearing one class rewrites it as the others still owed.
        clear(dir.path(), OwedClass::Template).unwrap();
        let after = classes(dir.path());
        assert!(!after.contains(&OwedObject::class(OwedClass::Template)));
        assert!(after.contains(&OwedObject::class(OwedClass::StateLog)));
    }

    #[test]
    fn a_context_record_that_does_not_parse_owes_every_required_class() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::session::sync_stamp::OWED_FILE),
            b"{not json",
        )
        .unwrap();
        let got = classes(dir.path());
        assert!(
            got.contains(&OwedObject::class(OwedClass::StateLog)),
            "{got:?}"
        );
        assert!(got.contains(&OwedObject::class(OwedClass::VersionRecord)));
    }

    /// v0.50.0 wrote `cloud-ctx-owed.json` and no owed record; its keys
    /// read as owed context, with the version record beside them.
    #[test]
    fn context_keys_a_v0_50_0_host_left_owed_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::session::sync_stamp::OWED_FILE),
            br#"{"keys":{"notes/a":"00ff","plan":"11ee"}}"#,
        )
        .unwrap();
        assert_eq!(
            classes(dir.path()),
            vec![
                OwedObject::context("notes/a"),
                OwedObject::context("plan"),
                OwedObject::class(OwedClass::VersionRecord),
            ]
        );
    }

    #[test]
    fn the_summary_flag_reads_as_the_optional_summary_class() {
        let dir = tempfile::tempdir().unwrap();
        crate::session::sync_stamp::mark_summary_owed(dir.path());
        assert_eq!(
            classes(dir.path()),
            vec![OwedObject::class(OwedClass::Summary)]
        );
    }

    #[test]
    fn owed_objects_serialize_as_the_error_object_lists_them() {
        assert_eq!(
            serde_json::to_value(OwedObject::class(OwedClass::StateLog)).unwrap(),
            serde_json::json!({"object": "state_log"})
        );
        assert_eq!(
            serde_json::to_value(OwedObject::context("k")).unwrap(),
            serde_json::json!({"object": "context", "key": "k"})
        );
        assert_eq!(
            serde_json::to_value(OwedObject::class(OwedClass::VersionRecord)).unwrap(),
            serde_json::json!({"object": "version_record"})
        );
    }

    #[test]
    fn a_mark_into_a_missing_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(mark(&dir.path().join("gone"), OwedClass::StateLog).is_err());
    }

    /// A mark precedes a write of this process's own; what a push marks
    /// again, or a repaired record stands for, is somebody's older write.
    #[test]
    fn only_a_mark_before_a_write_is_noted_as_one() {
        use crate::session::store_context::{forget_own_writes_for_test, own_writes_for_test};
        let dir = tempfile::tempdir().unwrap();
        forget_own_writes_for_test();
        mark_for_push(dir.path(), OwedClass::StateLog).unwrap();
        mark_failed(dir.path(), OwedClass::Template);
        std::fs::write(dir.path().join(OWED_RECORD_FILE), b"{not json").unwrap();
        let held = [("a.md".to_string(), "h".to_string())];
        assert!(rewrite_damaged(dir.path(), &held).unwrap());
        assert!(any_required(&owed(dir.path())));
        assert_eq!(own_writes_for_test(dir.path()), (0, false));
        mark(dir.path(), OwedClass::StateLog).unwrap();
        assert_eq!(own_writes_for_test(dir.path()), (1, false));
    }
}
