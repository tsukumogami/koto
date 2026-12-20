//! The owner-chain record a child keeps beside its state file, outside
//! `ctx/`, and the session entry it lists.
//!
//! The record names the sessions above the child at its last copy write,
//! nearest first. This module holds the entry type and the read, and
//! depends on no other decisions module. The copy writer is the record's
//! only writer; routing reads it to find the session responsible for the
//! child past a gone session. Nothing here writes.

use std::io::Read;
use std::path::{Path, PathBuf};

use koto_session_reader::decisions::entry::is_target_id;
use serde::{Deserialize, Serialize};

use crate::session::fleet::{is_session_name, is_workspace_prefix};
use crate::session::local::LocalBackend;
use crate::session::SessionBackend;

/// The record's file, in the child's session directory.
const FILE: &str = "children-owner-chain.json";

/// The largest record read.
const MAX_BYTES: u64 = 16 * 1024;

/// One session in an owner chain, a bundle or an envelope: its workspace
/// prefix (16 lowercase hex digits), its name and its session id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Holder {
    pub prefix: String,
    pub name: String,
    pub session_id: String,
}

impl Holder {
    /// Why this holder can't name a key segment, or `None` when it can.
    pub fn problem(&self) -> Option<&'static str> {
        if !is_workspace_prefix(&self.prefix) {
            Some("a prefix isn't 16 lowercase hex digits")
        } else if !is_session_name(&self.name) {
            Some("a session name fails the session-name rule")
        } else if !is_target_id(&self.session_id) {
            Some("a session id can't name a key segment")
        } else {
            None
        }
    }
}

/// The path of `session`'s owner-chain record.
pub(crate) fn path(local: &LocalBackend, session: &str) -> PathBuf {
    SessionBackend::session_dir(local, session).join(FILE)
}

/// `session`'s recorded owner chain, nearest first: empty when it has no
/// record. `Err` when a record is there but can't be read or parsed.
pub fn read(local: &LocalBackend, session: &str) -> Result<Vec<Holder>, String> {
    let path = path(local, session);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => {}
    }
    let bytes = read_bounded(&path, MAX_BYTES).map_err(|e| format!("the owner chain {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("the owner chain doesn't parse: {e}"))
}

/// Read a regular file at `path` without following a symlink, refusing
/// more than `max` bytes.
pub(crate) fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    read_bounded_core(path, max).map_err(|e| match e {
        Bounded::Missing(e) => format!("can't be opened as a regular file: {e}"),
        Bounded::Refused(e) => e,
    })
}

/// [`read_bounded`], with nothing at `path` when it is opened as its own
/// answer, `Ok(None)`. Anything else there that isn't a readable regular
/// file within `max` bytes, a symlink included, is still an error.
pub(crate) fn read_bounded_if_present(path: &Path, max: u64) -> Result<Option<Vec<u8>>, String> {
    match read_bounded_core(path, max) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(Bounded::Missing(_)) => Ok(None),
        Err(Bounded::Refused(e)) => Err(e),
    }
}

/// Why [`read_bounded_core`] read nothing.
enum Bounded {
    /// Nothing was at the path when it was opened.
    Missing(std::io::Error),
    /// Something was, and it isn't a readable regular file within the cap.
    Refused(String),
}

fn read_bounded_core(path: &Path, max: u64) -> Result<Vec<u8>, Bounded> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Bounded::Missing(e)
        } else {
            Bounded::Refused(format!("can't be opened as a regular file: {e}"))
        }
    })?;
    let refused = Bounded::Refused;
    let meta = file
        .metadata()
        .map_err(|e| refused(format!("can't be read: {e}")))?;
    if !meta.is_file() {
        return Err(refused("isn't a regular file".to_string()));
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| refused(format!("can't be read: {e}")))?;
    if bytes.len() as u64 > max {
        return Err(refused(format!("is larger than {max} bytes")));
    }
    Ok(bytes)
}
