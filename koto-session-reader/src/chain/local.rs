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
    is_session_name, Budget, ChainSource, ContinuedBySince, DispatchedByLink, FinishedRecord,
    Forward, LinkKind, LinkRecord, ListedName, NameListing, PeerListing, Pointer, PointerArea,
    PointerListing, ReadError, SessionLog, StoreKind, CONTINUED_BY_SINCE, LINKS_AREA, LISTING_PAGE,
    MAX_OBJECT_BYTES,
};
use crate::decisions::marker::{SupersedeMarker, SUPERSEDED_BY_KEY};
use crate::engine::persistence::{is_template_hash, parse_header_bytes, superseded_by_in_log};
use crate::engine::types::StateFileHeader;
use crate::fs_read::{read_store_file, read_store_first_line, ReadMode};
use crate::session::state_file_name;
use crate::source::{
    read_session_events_capped, LocalDirSource, SessionReadCategory, SessionSource, CTX_DIR,
    STATE_LOG_READ_CAP, TEMPLATE_READ_CAP,
};
use crate::template::types::PathTemplate;

/// A finished record's fields this read uses. Every other field, `result`
/// included, is ignored.
#[derive(Deserialize)]
struct FinishedFields {
    name: String,
    #[serde(default)]
    session_id: Option<String>,
    state: String,
    #[serde(default)]
    state_title: Option<String>,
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

impl LocalDirSource {
    /// `rel`, a path relative to the store, joined onto it.
    fn in_store(&self, rel: &str) -> PathBuf {
        self.sessions_dir().join(rel)
    }

    fn read_object(&self, rel: &str, budget: &Budget) -> Result<Option<Vec<u8>>, ReadError> {
        self.read_capped(rel, MAX_OBJECT_BYTES, budget)
    }

    /// Whether `rel` and every directory on the way to it from the store
    /// is there: `Ok(false)` when one is missing. A symlink anywhere on the
    /// way, or something there that isn't a directory, is an error, never
    /// followed.
    fn real_dirs(&self, rel: &str) -> Result<bool, ReadError> {
        let mut dir = self.sessions_dir().to_path_buf();
        for part in rel.split('/') {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(unreadable("a symlink on the way to the listing", rel))
                }
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(unreadable("not a directory", rel)),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                Err(_) => return Err(unreadable("unreadable", rel)),
            }
        }
        Ok(true)
    }

    /// `<name>`'s directory, which must be a real one: `Ok(false)` when
    /// there is none, an error for a symlink or anything that isn't a
    /// directory.
    fn session_dir_is_real(&self, name: &str) -> Result<bool, ReadError> {
        match std::fs::symlink_metadata(self.in_store(name)) {
            Ok(meta) if meta.file_type().is_dir() => Ok(true),
            Ok(_) => Err(unreadable("not a session directory", name)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(_) => Err(unreadable("unreadable", name)),
        }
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

/// Whether `name` is a workspace prefix: 16 lowercase hex digits.
fn is_prefix(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What a listing says an entry is, without following a symlink.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Other,
}

/// Each entry of the directory at `dir`, handed to `each` as its name and
/// kind, or `None` for an entry that can't be read or whose name isn't
/// UTF-8. The caller counts the listing's first page; each page of
/// [`LISTING_PAGE`] entries past it is one more object, named `rel` when
/// the budget refuses it.
fn list_counted(
    dir: &Path,
    budget: &Budget,
    rel: &str,
    mut each: impl FnMut(Option<(String, Kind)>) -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let entries = std::fs::read_dir(dir).map_err(|_| unreadable("unreadable", rel))?;
    for (seen, entry) in entries.enumerate() {
        if seen > 0 && seen % LISTING_PAGE == 0 && budget.open().is_none() {
            return Err(ReadError::over_budget(rel));
        }
        let named = entry.ok().and_then(|entry| {
            let kind = match entry.file_type() {
                Ok(t) if t.is_file() => Kind::File,
                Ok(t) if t.is_dir() => Kind::Dir,
                _ => Kind::Other,
            };
            entry.file_name().into_string().ok().map(|n| (n, kind))
        });
        each(named)?;
    }
    Ok(())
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
        Ok(self.log_and_tail(name, budget)?.map(|(log, _)| log))
    }

    fn log_and_tail(
        &self,
        name: &str,
        budget: &Budget,
    ) -> Result<Option<(SessionLog, bool)>, ReadError> {
        let Some(left) = budget.open() else {
            return Err(ReadError::over_budget(name));
        };
        let within = STATE_LOG_READ_CAP.min(left);
        match read_session_events_capped(self, name, within) {
            Ok(read) => {
                budget.read(read.len);
                let log = SessionLog {
                    header: read.header,
                    events: read.events,
                };
                Ok(Some((log, read.tail_dropped)))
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
        let rel = format!("{name}/{CTX_DIR}/{LINKS_AREA}/{}/{peer}", kind.as_str());
        let Some(bytes) = self.read_object(&rel, budget)? else {
            return Ok(None);
        };
        LinkRecord::parse(&bytes)
            .map(Some)
            .ok_or_else(|| unreadable("malformed", &rel))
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
        if !self.real_dirs(&rel)? {
            return Ok(empty);
        }

        let mut refused = 0u32;
        // The `max + 1` smallest names, so a listing cut at the cap keeps
        // the same entries on every read and the one past them says it was
        // cut. What is kept never grows past the cap, whatever the
        // directory holds. A one-segment area keeps each name with an
        // empty sub-directory; `continued-by` keeps each with the
        // successor's prefix directory it was listed in.
        let mut kept: BTreeSet<(String, String)> = BTreeSet::new();
        let keep = |kept: &mut BTreeSet<(String, String)>, holder: String, sub: String| {
            kept.insert((holder, sub));
            if kept.len() > max.saturating_add(1) {
                kept.pop_last();
            }
        };
        let two_segments = area == PointerArea::ContinuedBy;
        list_counted(&self.in_store(&rel), budget, &rel, |entry| {
            match entry {
                // A dot-name is never a session name or a prefix: koto's
                // own staging files, passed by without counting.
                Some((entry, _)) if entry.starts_with('.') => {}
                Some((holder, _)) if !two_segments && is_session_name(&holder) => {
                    keep(&mut kept, holder, String::new())
                }
                Some((sub, Kind::Dir)) if two_segments && is_prefix(&sub) => {
                    // Each prefix directory is one more listing.
                    let sub_rel = format!("{rel}/{sub}");
                    if budget.open().is_none() {
                        return Err(ReadError::over_budget(&sub_rel));
                    }
                    list_counted(&self.in_store(&sub_rel), budget, &sub_rel, |entry| {
                        match entry {
                            Some((holder, _)) if holder.starts_with('.') => {}
                            Some((holder, _)) if is_session_name(&holder) => {
                                keep(&mut kept, holder, sub.clone())
                            }
                            _ => refused = refused.saturating_add(1),
                        }
                        Ok(())
                    })?;
                }
                _ => refused = refused.saturating_add(1),
            }
            Ok(())
        })?;
        let complete = kept.len() <= max;

        let mut pointers = Vec::with_capacity(kept.len().min(max));
        for (holder, sub) in kept.into_iter().take(max) {
            let path = if sub.is_empty() {
                format!("{rel}/{holder}")
            } else {
                format!("{rel}/{sub}/{holder}")
            };
            let pointer = match self.read_object(&path, budget) {
                // Gone since the listing: nothing to refuse.
                Ok(None) => continue,
                Ok(Some(bytes)) => Pointer::parse(&holder, &bytes),
                Err(_) if budget.spent() => return Err(ReadError::over_budget(&path)),
                Err(_) => None,
            };
            match pointer {
                Some(pointer) => pointers.push(pointer),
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
            state_title: body.state_title,
            finished_at: body.finished_at,
        }))
    }

    /// The first line of the state log alone, in 8 KiB blocks, however
    /// long the log behind it is. The session's directory is looked at
    /// first: none is `None`, and a symlink or a file there is an error,
    /// as is a directory with no state log in it. One object.
    fn header(&self, name: &str, budget: &Budget) -> Result<Option<StateFileHeader>, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        if budget.open().is_none() {
            return Err(ReadError::over_budget(name));
        }
        if !self.session_dir_is_real(name)? {
            return Ok(None);
        }
        let path = self.session_dir(name).join(state_file_name(name));
        let root = self.sessions_dir();
        let line =
            match read_store_first_line(&path, STATE_LOG_READ_CAP, ReadMode::InStore { root }) {
                Ok(line) => line,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Err(unreadable("state log not found", name))
                }
                Err(e) => return Err(unreadable(object_category(&e), name)),
            };
        if !budget.read(line.len() as u64) {
            return Err(ReadError::over_budget(name));
        }
        parse_header_bytes(&line)
            .map(Some)
            .map_err(|_| unreadable("header malformed", name))
    }

    /// One listing of `ctx/koto/links/<kind>/`, passing `<peer>.lock` by.
    fn link_peers(
        &self,
        name: &str,
        kind: LinkKind,
        budget: &Budget,
    ) -> Result<PeerListing, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/{LINKS_AREA}/{}", kind.as_str());
        if budget.open().is_none() {
            return Err(ReadError::over_budget(&rel));
        }
        let mut listing = PeerListing::default();
        if !self.real_dirs(&rel)? {
            return Ok(listing);
        }
        list_counted(&self.in_store(&rel), budget, &rel, |entry| {
            match entry {
                // The per-key lock the local store keeps beside a key.
                Some((n, _)) if n.ends_with(".lock") => {}
                Some((n, Kind::File)) if is_session_name(&n) => listing.peers.push(n),
                _ => listing.refused = listing.refused.saturating_add(1),
            }
            Ok(())
        })?;
        listing.peers.sort();
        Ok(listing)
    }

    fn dispatched_by(
        &self,
        name: &str,
        peer: &str,
        budget: &Budget,
    ) -> Result<Option<DispatchedByLink>, ReadError> {
        if !is_session_name(name) || !is_session_name(peer) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!(
            "{name}/{CTX_DIR}/{LINKS_AREA}/{}/{peer}",
            LinkKind::DispatchedBy.as_str()
        );
        let Some(bytes) = self.read_object(&rel, budget)? else {
            return Ok(None);
        };
        DispatchedByLink::parse(&bytes)
            .map(Some)
            .ok_or_else(|| unreadable("malformed", &rel))
    }

    /// The marker through the hardened read, which counts one object
    /// whether it is there or not; a marker reached through a symlinked
    /// `ctx` or `ctx/koto` isn't the session's own and is refused. With no
    /// marker, the log's raw bytes, one more object, searched for the
    /// fence line by line: no log parse, so a log the strict parse refuses
    /// still yields its fence.
    fn forward_record(&self, name: &str, budget: &Budget) -> Result<Option<Forward>, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let marker = format!("{name}/{CTX_DIR}/{SUPERSEDED_BY_KEY}");
        if let Some(bytes) = self.read_object(&marker, budget)? {
            let koto = format!("{name}/{CTX_DIR}/koto");
            if !matches!(self.real_dirs(&koto), Ok(true)) {
                return Err(unreadable("a symlink on the way to the marker", &marker));
            }
            let parsed =
                SupersedeMarker::parse(&bytes).map_err(|_| unreadable("malformed", &marker))?;
            return Ok(Some(Forward {
                name: parsed.successor.name,
                session_id: Some(parsed.successor.id),
            }));
        }

        let rel = format!("{name}/{}", state_file_name(name));
        let Some(left) = budget.open() else {
            return Err(ReadError::over_budget(&rel));
        };
        let within = STATE_LOG_READ_CAP.min(left);
        let root = self.sessions_dir();
        let bytes = match read_store_file(&self.in_store(&rel), within, ReadMode::InStore { root })
        {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::InvalidData && within < STATE_LOG_READ_CAP => {
                budget.exhaust();
                return Err(ReadError::over_budget(&rel));
            }
            Err(e) => return Err(unreadable(object_category(&e), &rel)),
        };
        budget.read(bytes.len() as u64);
        let content = std::str::from_utf8(&bytes).map_err(|_| unreadable("not UTF-8", &rel))?;
        // A fence a restart wrote (`replaced`) names the run that replaced
        // the session, not a successor.
        Ok(superseded_by_in_log(content)
            .filter(|fence| !fence.replaced)
            .map(|fence| Forward {
                name: fence.by,
                session_id: Some(fence.by_session_id),
            }))
    }

    /// Whether the area and every directory on the way to it are real
    /// directories. A symlink or a file on the way reads as no area, as a
    /// missing one does.
    fn area_exists(&self, name: &str, area: PointerArea) -> Result<bool, ReadError> {
        if !is_session_name(name) {
            return Err(unreadable("not a session name", name));
        }
        let rel = format!("{name}/{CTX_DIR}/{}", area.key());
        let mut dir = self.sessions_dir().to_path_buf();
        for part in rel.split('/') {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_dir() => {}
                Ok(_) => return Ok(false),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                Err(_) => return Err(unreadable("unreadable", &rel)),
            }
        }
        Ok(true)
    }

    /// One listing of the sessions directory, keeping each real directory
    /// whose name is a session name starting with `prefix` and holds a
    /// state log, which one `stat` tells. No file is opened.
    fn names_with_prefix(&self, prefix: &str, budget: &Budget) -> Result<NameListing, ReadError> {
        const REL: &str = ".";
        if budget.open().is_none() {
            return Err(ReadError::over_budget(REL));
        }
        let dir = self.sessions_dir();
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() || meta.file_type().is_symlink() => {}
            Ok(_) => return Err(unreadable("not a directory", REL)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(NameListing {
                    names: Vec::new(),
                    complete: true,
                })
            }
            Err(_) => return Err(unreadable("unreadable", REL)),
        }
        let mut names = Vec::new();
        list_counted(dir, budget, REL, |entry| {
            if let Some((name, Kind::Dir)) = entry {
                if name.starts_with(prefix) && is_session_name(&name) {
                    let log = dir.join(&name).join(state_file_name(&name));
                    if std::fs::symlink_metadata(&log).is_ok_and(|m| m.is_file()) {
                        names.push(name);
                    }
                }
            }
            Ok(())
        })?;
        names.sort();
        Ok(NameListing {
            names: names
                .into_iter()
                .map(|name| ListedName { name, prefix: None })
                .collect(),
            complete: true,
        })
    }

    /// `<sessions>/.continued-by-since`, the one file outside a session
    /// directory a chain read opens.
    fn continued_by_since(&self, budget: &Budget) -> Result<Option<ContinuedBySince>, ReadError> {
        let Some(bytes) = self.read_object(CONTINUED_BY_SINCE, budget)? else {
            return Ok(None);
        };
        ContinuedBySince::parse(&bytes)
            .map(Some)
            .ok_or_else(|| unreadable("malformed", CONTINUED_BY_SINCE))
    }
}
