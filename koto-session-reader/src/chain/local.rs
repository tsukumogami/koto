//! A sessions directory as a [`ChainSource`]: koto's local store, or the
//! cloud backend's local mirror of it.
//!
//! Every file goes through the crate's hardened read (`fs_read`): a log,
//! link, pointer, record or template must be a regular file inside its
//! root and not a symlink. Links and pointers are capped at
//! [`MAX_OBJECT_BYTES`]. A name from a listing is checked against the
//! session-name grammar before it is joined into a path.
//!
//! Each file is counted against the read's [`Budget`]: the open's `fstat`
//! refuses one longer than the bytes left before any of it is read, and
//! that spends the budget.
//!
//! A template's recorded path is opened only inside koto's template cache
//! ([`LocalDirSource::template_cache`]), or as the session's own copy of
//! the template, `<session>/<64 hex>.json`, which an inline or imported
//! session keeps. Any other recorded path is never opened.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::{
    Budget, ChainSource, FinishedRecord, LinkKind, LinkRecord, Pointer, PointerArea,
    PointerListing, ReadError, SessionLog, StoreKind, LISTING_PAGE, MAX_OBJECT_BYTES,
};
use crate::engine::persistence::is_template_hash;
use crate::fs_read::{read_store_file, ReadMode};
use crate::session::validate::validate_session_id;
use crate::source::{
    read_session_events_capped, LocalDirSource, SessionReadCategory, SessionSource, CTX_DIR,
    STATE_LOG_READ_CAP, TEMPLATE_READ_CAP,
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

    fn read_object(&self, rel: &str, budget: &Budget) -> Result<Option<Vec<u8>>, ReadError> {
        self.read_capped(rel, MAX_OBJECT_BYTES, budget)
    }

    /// The regular file at `rel` in the store, at most `cap` bytes, or
    /// `None` when there is none.
    fn read_capped(
        &self,
        rel: &str,
        cap: u64,
        budget: &Budget,
    ) -> Result<Option<Vec<u8>>, ReadError> {
        read_counted(&self.in_store(rel), self.sessions_dir(), cap, budget, rel)
    }

    /// Where a template's recorded `path` may be opened, in order: the
    /// path itself when it sits in koto's template cache, then the
    /// session's own copy when its file name is a content hash. Each comes
    /// with the root the open must stay inside. A path with a `..`
    /// component gets none.
    fn template_places(&self, name: &str, path: &str) -> Vec<(PathBuf, PathBuf)> {
        let recorded = Path::new(path);
        if path.is_empty()
            || recorded
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Vec::new();
        }
        let mut places = Vec::new();
        if let Some(cache) = self.template_cache() {
            // The cache as koto names it, or as the OS resolves it, which
            // is how a path recorded under a symlinked parent reads.
            let inside = recorded.is_absolute()
                && (recorded.starts_with(cache)
                    || std::fs::canonicalize(cache).is_ok_and(|c| recorded.starts_with(c)));
            if inside {
                places.push((recorded.to_path_buf(), cache.to_path_buf()));
            }
        }
        let hashed = recorded
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.strip_suffix(".json").is_some_and(is_template_hash));
        if let Some(file) = hashed {
            if is_session_name(name) {
                places.push((
                    self.session_dir(name).join(file),
                    self.sessions_dir().to_path_buf(),
                ));
            }
        }
        places
    }
}

/// The regular file at `path`, inside `root`, at most `cap` bytes, or
/// `None` when there is none; counted against `budget`, and named `rel` in
/// an error.
///
/// The open is capped at what is left of the budget too, so its `fstat`
/// refuses a file over it before the body is read. A file refused only
/// because the budget is short spends the budget.
fn read_counted(
    path: &Path,
    root: &Path,
    cap: u64,
    budget: &Budget,
    rel: &str,
) -> Result<Option<Vec<u8>>, ReadError> {
    let Some(left) = budget.open() else {
        return Err(ReadError::over_budget(rel));
    };
    let within = cap.min(left);
    match read_store_file(path, within, ReadMode::InStore { root }) {
        Ok(bytes) => {
            budget.read(bytes.len() as u64);
            Ok(Some(bytes))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == ErrorKind::InvalidData && within < cap => {
            budget.exhaust();
            Err(ReadError::over_budget(rel))
        }
        Err(e) => Err(unreadable(object_category(&e), rel)),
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

    fn log(&self, name: &str, budget: &Budget) -> Result<Option<SessionLog>, ReadError> {
        let Some(left) = budget.open() else {
            return Err(ReadError::over_budget(name));
        };
        let within = STATE_LOG_READ_CAP.min(left);
        match read_session_events_capped(self, name, within) {
            Ok((header, events, len)) => {
                budget.read(len);
                Ok(Some(SessionLog { header, events }))
            }
            Err(e) if e.category == SessionReadCategory::NotFound => Ok(None),
            Err(e)
                if e.category == SessionReadCategory::TooLarge && within < STATE_LOG_READ_CAP =>
            {
                budget.exhaust();
                Err(ReadError::over_budget(name))
            }
            Err(e) => Err(unreadable(&e.category.to_string(), name)),
        }
    }

    fn link(
        &self,
        name: &str,
        kind: LinkKind,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<LinkRecord>, ReadError> {
        if !is_session_name(name) || !is_session_name(peer) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/koto/links/{}/{peer}", kind.as_str());
        let Some(bytes) = self.read_object(&rel, budget)? else {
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
        budget: &Budget,
    ) -> Result<PointerListing, ReadError> {
        let empty = PointerListing {
            complete: true,
            ..PointerListing::default()
        };
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/{}", area.key());
        // The listing's first page is one object, of no bytes, whether it
        // is there or not.
        if budget.open().is_none() {
            return Err(ReadError::over_budget(&rel));
        }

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
        // The `max + 1` smallest names, so a listing cut at the cap keeps
        // the same entries on every read and the one past them says it was
        // cut. What is kept never grows past the cap, whatever the
        // directory holds.
        let mut kept: BTreeSet<String> = BTreeSet::new();
        for (seen, entry) in entries.enumerate() {
            // Each page past the first is one more object.
            if seen > 0 && seen % LISTING_PAGE == 0 && budget.open().is_none() {
                return Err(ReadError::over_budget(&rel));
            }
            let Ok(entry) = entry else {
                refused = refused.saturating_add(1);
                continue;
            };
            match entry.file_name().into_string() {
                // A dot-name is never a session name: koto's own staging
                // files, passed by without counting.
                Ok(holder) if holder.starts_with('.') => {}
                Ok(holder) if is_session_name(&holder) => {
                    kept.insert(holder);
                    if kept.len() > max.saturating_add(1) {
                        kept.pop_last();
                    }
                }
                _ => refused = refused.saturating_add(1),
            }
        }
        let complete = kept.len() <= max;
        let names: Vec<String> = kept.into_iter().take(max).collect();

        let mut pointers = Vec::with_capacity(names.len());
        for holder in names {
            let path = format!("{rel}/{holder}");
            let body = match self.read_object(&path, budget) {
                // Gone since the listing: nothing to refuse.
                Ok(None) => continue,
                Ok(Some(bytes)) => serde_json::from_slice::<PointerFields>(&bytes).ok(),
                Err(_) if budget.spent() => return Err(ReadError::over_budget(&path)),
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

    fn template(&self, name: &str, path: &str, budget: &Budget) -> Result<PathTemplate, ReadError> {
        // Errors name the session, never the recorded path.
        for (place, root) in self.template_places(name, path) {
            let found = read_counted(&place, &root, TEMPLATE_READ_CAP, budget, name).map_err(
                |e| match e {
                    e if budget.spent() => e,
                    _ => unreadable("template unreadable", name),
                },
            )?;
            if let Some(bytes) = found {
                return PathTemplate::parse(&bytes)
                    .ok_or_else(|| unreadable("template malformed", name));
            }
        }
        Err(unreadable("template not in koto's template cache", name))
    }

    fn finished(&self, name: &str, budget: &Budget) -> Result<Option<FinishedRecord>, ReadError> {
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
        let Some(bytes) = self.read_capped(&rel, MAX_FINISHED_BYTES, budget)? else {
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
