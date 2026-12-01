//! A sessions directory as a [`ChainSource`]: koto's local store, or the
//! cloud backend's local mirror of it.
//!
//! Every file goes through the crate's hardened read (`fs_read`): a log,
//! link or pointer must be a regular file inside the store and not a
//! symlink, and a template is read the way the dashboard reads one. Links
//! and pointers are capped at [`MAX_OBJECT_BYTES`]. A name from a listing
//! is checked against the session-name grammar before it is joined into a
//! path.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{
    ChainSource, FinishedRecord, LinkKind, LinkRecord, Pointer, PointerArea, PointerListing,
    ReadError, SessionLog, StoreKind, MAX_OBJECT_BYTES,
};
use crate::engine::persistence::resolve_template_path_in_session;
use crate::fs_read::{read_store_file, ReadMode};
use crate::session::validate::validate_session_id;
use crate::source::{
    read_session_events, LocalDirSource, SessionReadCategory, SessionSource, CTX_DIR,
    TEMPLATE_READ_CAP,
};
use crate::template::types::PathTemplate;

/// A link body's fields this read uses. Every other field is ignored.
#[derive(Deserialize)]
struct LinkFields {
    v: u32,
    session: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    at: Option<String>,
}

/// A pointer body: `{"v": 1, "holder_session_id": ..., "at": ...}`.
#[derive(Deserialize)]
struct PointerFields {
    #[allow(dead_code)]
    v: u32,
    holder_session_id: String,
    #[serde(default)]
    at: Option<String>,
}

/// A finished record's fields this read uses. Every other field, `result`
/// included, is ignored.
#[derive(Deserialize)]
struct FinishedFields {
    name: String,
    #[serde(default)]
    session_id: Option<String>,
    state: String,
    finished_at: String,
}

/// Where koto keeps a removed session's finished record, under the
/// sessions directory.
const FINISHED_DIR: &str = ".finished";

/// The cap on a finished record, the cap koto writes it under.
const MAX_FINISHED_BYTES: u64 = 64 * 1024;

fn unreadable(category: &str, path: &str) -> ReadError {
    ReadError::Unreadable {
        category: category.to_string(),
        path: path.to_string(),
    }
}

/// A fixed category for a refused read of a link or pointer.
fn object_category(err: &std::io::Error) -> &'static str {
    // The hardened open refuses a symlink with ELOOP.
    #[cfg(unix)]
    let symlink = err.raw_os_error() == Some(libc::ELOOP);
    #[cfg(not(unix))]
    let symlink = false;
    if symlink {
        return "a symlink";
    }
    match err.kind() {
        ErrorKind::InvalidInput => "not a regular file",
        ErrorKind::InvalidData => "over its size cap",
        ErrorKind::PermissionDenied => "not readable",
        _ => "unreadable",
    }
}

/// Whether `name` can name a session: the session-name grammar, and no
/// `~`, which marks a directory koto set aside.
fn is_session_name(name: &str) -> bool {
    validate_session_id(name).is_ok() && !name.contains('~')
}

impl LocalDirSource {
    /// `rel`, a path relative to the store, joined onto it.
    fn in_store(&self, rel: &str) -> PathBuf {
        self.sessions_dir().join(rel)
    }

    fn read_object(&self, rel: &str) -> Result<Option<Vec<u8>>, ReadError> {
        self.read_capped(rel, MAX_OBJECT_BYTES)
    }

    /// The regular file at `rel` in the store, at most `cap` bytes, or
    /// `None` when there is none.
    fn read_capped(&self, rel: &str, cap: u64) -> Result<Option<Vec<u8>>, ReadError> {
        match read_store_file(
            &self.in_store(rel),
            cap,
            ReadMode::InStore {
                root: self.sessions_dir(),
            },
        ) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unreadable(object_category(&e), rel)),
        }
    }
}

impl ChainSource for LocalDirSource {
    fn store(&self) -> StoreKind {
        if self.is_mirror() {
            StoreKind::LocalMirror
        } else {
            StoreKind::Local
        }
    }

    fn log(&self, name: &str) -> Result<Option<SessionLog>, ReadError> {
        match read_session_events(self, name) {
            Ok((header, events)) => Ok(Some(SessionLog { header, events })),
            Err(e) if e.category == SessionReadCategory::NotFound => Ok(None),
            Err(e) => Err(unreadable(&e.category.to_string(), name)),
        }
    }

    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
    ) -> Result<Option<LinkRecord>, ReadError> {
        if !is_session_name(name) || !is_session_name(peer) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/koto/links/{}/{peer}", kind.as_str());
        let Some(bytes) = self.read_object(&rel)? else {
            return Ok(None);
        };
        let body: LinkFields =
            serde_json::from_slice(&bytes).map_err(|_| unreadable("malformed", &rel))?;
        Ok(Some(LinkRecord {
            v: body.v,
            peer: body.session,
            peer_session_id: body.session_id,
            at: body.at,
        }))
    }

    fn pointers(
        &self,
        name: &str,
        area: PointerArea,
        max: usize,
    ) -> Result<PointerListing, ReadError> {
        let empty = PointerListing {
            complete: true,
            ..PointerListing::default()
        };
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/{}", area.key());

        // The session's directory and each one below it on the way to the
        // area must be a real directory: a symlink anywhere on the way is
        // refused, never followed.
        let mut dir = self.sessions_dir().to_path_buf();
        for part in rel.split('/') {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(unreadable("a symlink on the way to the listing", &rel))
                }
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(unreadable("not a directory", &rel)),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(empty),
                Err(_) => return Err(unreadable("unreadable", &rel)),
            }
        }

        let entries = std::fs::read_dir(&dir).map_err(|_| unreadable("unreadable", &rel))?;
        let mut refused = 0u32;
        let mut names = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                refused = refused.saturating_add(1);
                continue;
            };
            match entry.file_name().into_string() {
                // A dot-name is never a session name: koto's own staging
                // files, passed by without counting.
                Ok(holder) if holder.starts_with('.') => {}
                Ok(holder) if is_session_name(&holder) => names.push(holder),
                _ => refused = refused.saturating_add(1),
            }
        }
        // Sorted, so a listing cut at the cap keeps the same entries on
        // every read.
        names.sort();
        let complete = names.len() <= max;
        names.truncate(max);

        let mut pointers = Vec::with_capacity(names.len());
        for holder in names {
            let body = match self.read_object(&format!("{rel}/{holder}")) {
                // Gone since the listing: nothing to refuse.
                Ok(None) => continue,
                Ok(Some(bytes)) => serde_json::from_slice::<PointerFields>(&bytes).ok(),
                Err(_) => None,
            };
            match body {
                Some(body) => pointers.push(Pointer {
                    holder,
                    holder_session_id: body.holder_session_id,
                    at: body.at,
                }),
                None => refused = refused.saturating_add(1),
            }
        }
        Ok(PointerListing {
            pointers,
            complete,
            refused,
        })
    }

    fn template(&self, name: &str, path: &str) -> Result<PathTemplate, ReadError> {
        let resolved = resolve_template_path_in_session(path, &self.session_dir(name));
        let bytes = read_store_file(Path::new(&resolved), TEMPLATE_READ_CAP, ReadMode::Template)
            .map_err(|_| unreadable("template unreadable", name))?;
        PathTemplate::parse(&bytes).ok_or_else(|| unreadable("template malformed", name))
    }

    fn finished(&self, name: &str) -> Result<Option<FinishedRecord>, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        // koto refuses a symlinked records directory; so does this read.
        match std::fs::symlink_metadata(self.in_store(FINISHED_DIR)) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(unreadable(
                    "a symlink on the way to the record",
                    FINISHED_DIR,
                ))
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(unreadable("not a directory", FINISHED_DIR)),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unreadable("unreadable", FINISHED_DIR)),
        }
        let rel = format!("{FINISHED_DIR}/{name}.json");
        let Some(bytes) = self.read_capped(&rel, MAX_FINISHED_BYTES)? else {
            return Ok(None);
        };
        let body: FinishedFields =
            serde_json::from_slice(&bytes).map_err(|_| unreadable("malformed", &rel))?;
        if body.name != name {
            return Err(unreadable("names another session", &rel));
        }
        Ok(Some(FinishedRecord {
            name: body.name,
            session_id: body.session_id,
            state: body.state,
            finished_at: body.finished_at,
        }))
    }
}
