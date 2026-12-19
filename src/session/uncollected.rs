//! Uncollected records: a batch child that finished and was removed by
//! `koto session cleanup` before its parent could record its result
//! (DESIGN-parent-child-list.md, Decision 4).
//!
//! Cleanup collects a finished child into its parent's log before removing
//! it. When the parent's log can't be written, the removal still goes
//! ahead, and this record is what survives it: one file per child name at
//! `<sessions base>/.uncollected/<name>.json`, naming the child's session
//! id and its parent. The parent's `children-complete` gate reads it when
//! it finds no session at a registered child's name, and reports the child
//! with `result_lost` instead of as a child that never finished. The record
//! is matched on the registered id, so one left behind for an earlier
//! child of the same name never answers for a later one.
//!
//! These are kept apart from the finished records (`session::finished`):
//! those make `koto status` answer for a removed name, and a person's
//! removal leaves none. Like them, these live beside the store's sessions
//! and never sync. The directory is created mode 0700 and refused when it
//! is a symlink; a record is written mode 0600 to a temporary file and
//! renamed into place.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The directory under the sessions base that holds the records.
pub const UNCOLLECTED_DIR: &str = ".uncollected";

/// The record format version.
pub const RECORD_VERSION: u32 = 1;

/// One child removed before its parent recorded its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncollectedRecord {
    pub v: u32,
    /// The child's session name.
    pub name: String,
    /// The child's session id, as its parent registered it.
    pub session_id: String,
    /// The parent whose log couldn't be written.
    pub parent: String,
    /// The task the parent registered the child under.
    pub task_name: String,
    /// When cleanup wrote the record, just before the removal.
    pub removed_at: String,
}

fn dir_of(base: &Path) -> PathBuf {
    base.join(UNCOLLECTED_DIR)
}

fn record_path(base: &Path, name: &str) -> PathBuf {
    dir_of(base).join(format!("{name}.json"))
}

/// The records directory, refused when it is anything but a real directory.
/// `Ok(None)` when it doesn't exist.
fn checked_dir(base: &Path) -> Result<Option<PathBuf>> {
    let dir = dir_of(base);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(Some(dir)),
        Ok(_) => anyhow::bail!("{} isn't a directory", dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", dir.display())),
    }
}

/// Write `record` under the store at `base`, replacing any earlier record
/// for its name.
#[cfg(unix)]
pub fn write(base: &Path, record: &UncollectedRecord) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    crate::session::validate::validate_session_id(&record.name)?;
    let dir = match checked_dir(base)? {
        Some(dir) => dir,
        None => {
            let dir = dir_of(base);
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .or_else(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => Ok(()),
                    _ => Err(e),
                })
                .with_context(|| format!("failed to create {}", dir.display()))?;
            checked_dir(base)?.context("the records directory vanished")?
        }
    };
    let bytes = serde_json::to_vec(record)?;
    let tmp = dir.join(format!(".{}.{}.tmp", record.name, std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        file.write_all(&bytes)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.sync_data()
            .with_context(|| format!("failed to flush {}", tmp.display()))?;
        std::fs::rename(&tmp, record_path(base, &record.name))
            .with_context(|| format!("failed to move {} into place", tmp.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Read the record for `name` under the store at `base`. `Ok(None)` when
/// there is none. A symlinked record, or one naming another session, is an
/// error.
pub fn read(base: &Path, name: &str) -> Result<Option<UncollectedRecord>> {
    if crate::session::validate::validate_session_id(name).is_err() {
        return Ok(None);
    }
    if checked_dir(base)?.is_none() {
        return Ok(None);
    }
    let path = record_path(base, name);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => anyhow::bail!("{} isn't a regular file", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
    let bytes =
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let record: UncollectedRecord = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    if record.name != name {
        anyhow::bail!(
            "{} names session '{}', not '{}'",
            path.display(),
            record.name,
            name
        );
    }
    Ok(Some(record))
}

/// Delete the record for `name` under the store at `base`, if there is one.
pub fn remove(base: &Path, name: &str) -> Result<()> {
    crate::session::validate::validate_session_id(name)?;
    if checked_dir(base)?.is_none() {
        return Ok(());
    }
    match std::fs::remove_file(record_path(base, name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to remove the record for {name}")),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn record(name: &str) -> UncollectedRecord {
        UncollectedRecord {
            v: RECORD_VERSION,
            name: name.to_string(),
            session_id: "id-1".to_string(),
            parent: "parent".to_string(),
            task_name: "alpha".to_string(),
            removed_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn a_record_reads_back_and_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(read(tmp.path(), "parent.alpha").unwrap(), None);
        write(tmp.path(), &record("parent.alpha")).unwrap();
        assert_eq!(
            read(tmp.path(), "parent.alpha").unwrap(),
            Some(record("parent.alpha"))
        );
        remove(tmp.path(), "parent.alpha").unwrap();
        assert_eq!(read(tmp.path(), "parent.alpha").unwrap(), None);
    }

    #[test]
    fn a_record_naming_another_session_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), &record("parent.alpha")).unwrap();
        std::fs::rename(
            record_path(tmp.path(), "parent.alpha"),
            record_path(tmp.path(), "parent.beta"),
        )
        .unwrap();
        assert!(read(tmp.path(), "parent.beta").is_err());
    }
}
