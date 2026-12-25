//! The write-ahead spool for decision copies
//! (DESIGN-teardown-handoff.md, Decision 1, Chosen).
//!
//! A copy is spooled before the record it copies is committed, at
//! `<koto root>/fleet/owed-copies/<D-session-id>/<record-id>`, so a crash
//! anywhere after the commit leaves the copy owed rather than lost. The
//! file's first line is the target as checked segments ([`Head`]); the
//! rest is the copy's exact bytes. Nothing in the file names a key that is
//! put as is: the target is rebuilt from the segments through the same
//! builders a first write uses, and a spool whose rebuilt key, position or
//! path disagrees with what it holds is refused.
//!
//! The file is opened create-new with `O_NOFOLLOW` and mode 0600, synced,
//! and its directory synced, before the commit step runs.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{parse_bundle, Holder, Kind, Target, MAX_ENVELOPE_BYTES};
use crate::decisions::is_decision_id;
use crate::decisions::route::Place;
use crate::decisions::store::is_target_id;
use crate::session::local::LocalBackend;

/// The spool's directory under the koto root.
const ROOT: [&str; 2] = ["fleet", "owed-copies"];

/// The spool head's format version.
const HEAD_VERSION: u32 = 1;

/// The most bytes a spool's head line may hold.
const MAX_HEAD_BYTES: usize = 4096;

/// Why a carried envelope has no spool: the carrier's own area entry is its
/// durable source, and its carry mark says what went ([`super::carry`]).
const NOT_SPOOLED: &str = "a carried copy is never spooled: its carrier's area holds it";

/// A spooled copy's target, as segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    v: u32,
    kind: Kind,
    receiver_prefix: String,
    receiver_name: String,
    /// The position the bundle was sent from.
    holder: Holder,
    decider_session_id: String,
    record_id: String,
    key: String,
}

/// A copy read back from the spool, its target rebuilt and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spooled {
    pub target: Target,
    pub bytes: Vec<u8>,
    pub holder: Holder,
    pub decider_session_id: String,
    pub record_id: String,
}

/// The koto root the session store `local` sits in.
pub(super) fn koto_root(local: &LocalBackend) -> PathBuf {
    local
        .base_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| local.base_dir().to_path_buf())
}

/// The directory every session's spool directory sits in.
pub(crate) fn root(local: &LocalBackend) -> PathBuf {
    let mut p = koto_root(local);
    for part in ROOT {
        p.push(part);
    }
    p
}

/// The directory `decider`'s spooled copies sit in.
pub(crate) fn dir(local: &LocalBackend, decider: &str) -> PathBuf {
    root(local).join(decider)
}

/// The spool file of `decider`'s record `record`.
pub(crate) fn path(local: &LocalBackend, decider: &str, record: &str) -> PathBuf {
    dir(local, decider).join(record)
}

/// Make `path` a private directory if it is missing, refusing a symlink.
pub(super) fn private_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => Err(std::io::Error::other(format!(
            "{} isn't a directory",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            match b.create(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => private_dir(path),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

fn head_of(target: &Target, decider: &str, bytes: &[u8]) -> Result<Head, String> {
    let record = target
        .key()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let holder = match target.kind() {
        Kind::Bundle => parse_bundle(bytes)?.position,
        Kind::Envelope => return Err(NOT_SPOOLED.to_string()),
    };
    let head = Head {
        v: HEAD_VERSION,
        kind: target.kind(),
        receiver_prefix: target.receiver().prefix.clone(),
        receiver_name: target.receiver().name.clone(),
        holder,
        decider_session_id: decider.to_string(),
        record_id: record,
        key: target.key().to_string(),
    };
    rebuild(&head)?;
    Ok(head)
}

/// The target `head` names, rebuilt from its segments, or why it can't be.
fn rebuild(head: &Head) -> Result<Target, String> {
    if head.v != HEAD_VERSION {
        return Err(format!(
            "the spool's version {} isn't {HEAD_VERSION}",
            head.v
        ));
    }
    let receiver = Place::new(head.receiver_prefix.clone(), head.receiver_name.clone());
    let target = match head.kind {
        Kind::Bundle => Target::copy(
            receiver,
            &head.holder,
            &head.decider_session_id,
            &head.record_id,
        ),
        Kind::Envelope => return Err(NOT_SPOOLED.to_string()),
    }
    .ok_or("a segment of the spooled target doesn't check out")?;
    if target.key() != head.key {
        return Err("the spooled key disagrees with its segments".to_string());
    }
    Ok(target)
}

/// Spool `bytes` for `target`, before the record is committed: a new file,
/// never following a symlink, mode 0600, synced with its directory.
pub(crate) fn write(
    local: &LocalBackend,
    decider: &str,
    target: &Target,
    bytes: &[u8],
) -> Result<(), String> {
    write_unsynced(local, decider, target, bytes)?;
    sync_dir(local, decider);
    Ok(())
}

/// Sync `decider`'s spool directory, so the spool files written or removed
/// in it since are durable.
pub(crate) fn sync_dir(local: &LocalBackend, decider: &str) {
    if let Ok(d) = std::fs::File::open(dir(local, decider)) {
        let _ = d.sync_all();
    }
}

/// [`write`] with the file synced and its directory not: a caller spooling
/// several copies runs [`sync_dir`] once, before it puts any of them.
pub(crate) fn write_unsynced(
    local: &LocalBackend,
    decider: &str,
    target: &Target,
    bytes: &[u8],
) -> Result<(), String> {
    if !is_target_id(decider) {
        return Err("the deciding session's id can't name a spool".to_string());
    }
    let head = head_of(target, decider, bytes)?;
    let mut line =
        serde_json::to_vec(&head).map_err(|e| format!("the spool can't be serialized: {e}"))?;
    if line.len() > MAX_HEAD_BYTES {
        return Err("the spool's head is too large".to_string());
    }
    line.push(b'\n');
    let mut parent = koto_root(local);
    private_dir(&parent).map_err(|e| e.to_string())?;
    for part in ROOT {
        parent.push(part);
        private_dir(&parent).map_err(|e| e.to_string())?;
    }
    let d = dir(local, decider);
    private_dir(&d).map_err(|e| e.to_string())?;
    let p = d.join(&head.record_id);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&p)
        .map_err(|e| format!("{} can't be created: {e}", p.display()))?;
    file.write_all(&line)
        .and_then(|_| file.write_all(bytes))
        .and_then(|_| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&p);
            format!("{} can't be written: {e}", p.display())
        })?;
    Ok(())
}

/// Remove the spool of `decider`'s record `record`, once its copy is put or
/// discarded.
pub(crate) fn remove(local: &LocalBackend, decider: &str, record: &str) {
    if remove_unsynced(local, decider, record) {
        sync_dir(local, decider);
    }
}

/// [`remove`] without the directory's sync; whether a file was removed. A
/// removal lost to a crash leaves a spool whose copy is already put, which
/// the next retry finds in place and clears.
pub(crate) fn remove_unsynced(local: &LocalBackend, decider: &str, record: &str) -> bool {
    is_target_id(decider)
        && is_decision_id(record)
        && std::fs::remove_file(path(local, decider, record)).is_ok()
}

/// Read one spool file: its head checked and its target rebuilt, its bytes
/// parsed as the target's kind, and its path's segments matching the head.
/// `Ok(None)` when nothing is at its path any more: every place that
/// removes a spool does so once its copy is settled (put, discarded with a
/// record that never committed, or refused and recorded), so a file listed
/// and then gone was removed by another command and isn't owed. Anything
/// else there that can't be read or checked, a symlink included, is an
/// error, so a damaged or tampered file is never dropped silently.
pub(crate) fn read(
    local: &LocalBackend,
    decider: &str,
    record: &str,
) -> Result<Option<Spooled>, String> {
    if !is_target_id(decider) {
        return Err("the deciding session's id can't name a spool".to_string());
    }
    let p = path(local, decider, record);
    let Some(raw) =
        super::read_bounded_if_present(&p, (MAX_HEAD_BYTES + 1 + MAX_ENVELOPE_BYTES) as u64)
            .map_err(|e| format!("the spool {} {e}", p.display()))?
    else {
        return Ok(None);
    };
    let cut = raw
        .iter()
        .position(|b| *b == b'\n')
        .ok_or("the spool has no head line")?;
    let head: Head = serde_json::from_slice(&raw[..cut])
        .map_err(|e| format!("the spool's head doesn't parse: {e}"))?;
    if head.decider_session_id != decider || head.record_id != record {
        return Err("the spool's head disagrees with its path".to_string());
    }
    let target = rebuild(&head)?;
    let bytes = raw[cut + 1..].to_vec();
    match head.kind {
        Kind::Bundle => {
            let bundle = parse_bundle(&bytes)?;
            if bundle.position != head.holder {
                return Err("the spooled copy's position disagrees with its key".to_string());
            }
            if bundle.decider.session_id != decider || bundle.record.id != record {
                return Err("the spooled copy's record disagrees with its key".to_string());
            }
        }
        // `rebuild` refused it above.
        Kind::Envelope => return Err(NOT_SPOOLED.to_string()),
    }
    Ok(Some(Spooled {
        target,
        bytes,
        holder: head.holder,
        decider_session_id: head.decider_session_id,
        record_id: head.record_id,
    }))
}

/// The record ids `decider` has spooled, in order. Names that aren't
/// decision ids are left out. A `decider` that can't name a spool has none:
/// it comes from a session's header.
pub(crate) fn list(local: &LocalBackend, decider: &str) -> Vec<String> {
    if !is_target_id(decider) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir(local, decider)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_decision_id(n))
        .collect();
    ids.sort();
    ids
}

#[cfg(test)]
/// Whether anything at all sits at `decider`'s spool path for `record`,
/// whatever it is.
pub(crate) fn exists(local: &LocalBackend, decider: &str, record: &str) -> bool {
    std::fs::symlink_metadata(path(local, decider, record)).is_ok()
}

/// Read a whole small file, for tests.
#[cfg(test)]
pub(crate) fn raw(local: &LocalBackend, decider: &str, record: &str) -> Option<Vec<u8>> {
    std::fs::read(path(local, decider, record)).ok()
}

#[cfg(test)]
mod tests;
