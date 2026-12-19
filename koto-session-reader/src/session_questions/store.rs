//! The reader's listing of a session's decision areas, and the marker and
//! import reads the question rules need.
//!
//! The listing types, the integrity checks and the marker body are koto's
//! own, from [`crate::decisions`]. The file reads here follow koto's
//! `src/decisions/store.rs` (`list_local` and its helpers),
//! `src/decisions/read.rs` (`imported_from_id`) and
//! `src/decisions/marker.rs` (`read`), local store only. One change:
//! [`list_local`] reads the bytes only of the files `wanted` names, and
//! lists the rest without opening them, so a session holding one aimed
//! entry costs its area listings and that entry, never its other
//! decisions. A whole-session problem is found exactly as koto finds it, so
//! a session koto reads as unreadable reads unreadable here too.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::decisions::entry::{Area, Found, Listing};
use crate::decisions::{MAX_AREA_ENTRIES, PACKS_AREA};
use crate::fs_read::{read_store_file, ReadMode};

pub use crate::decisions::entry::{is_target_id, key_path, read_listed_owned, Entry};
pub use crate::decisions::marker::{SupersedeMarker, SUPERSEDED_BY_KEY};
pub use crate::decisions::{AIMED_AREA, DECISIONS_AREA};

use crate::decisions::marker::MAX_MARKER_BYTES;

const MAX_BODY_BYTES: u64 = crate::decisions::body::MAX_BODY_BYTES as u64;

/// Which files a listing reads: every decision file, or only those in the
/// aimed areas of the named targets.
#[derive(Debug, Clone)]
pub enum Wanted<'a> {
    All,
    Aimed(&'a [String]),
}

impl Wanted<'_> {
    fn wants(&self, area: &Area) -> bool {
        match (self, area) {
            (Wanted::All, _) => true,
            (Wanted::Aimed(ts), Area::Aimed(t)) => ts.contains(t),
            (Wanted::Aimed(_), Area::Decisions) => false,
            // A copied record is aimed at one of the session's own ids, never
            // at a target another session holds.
            (Wanted::Aimed(_), Area::Copies(_)) => false,
        }
    }
}

fn real_dir(path: &Path) -> Result<Option<()>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} can't be read: {e}", path.display())),
        Ok(m) if m.file_type().is_symlink() => Err(format!("{} is a symlink", path.display())),
        Ok(m) if !m.is_dir() => Err(format!("{} isn't a directory", path.display())),
        Ok(_) => Ok(Some(())),
    }
}

/// koto's `read_file`, through the crate's hardened open: no symlink
/// followed, a FIFO never blocks, a regular file only, at most
/// [`MAX_BODY_BYTES`].
pub fn read_file(root: &Path, path: &Path) -> Result<Vec<u8>, String> {
    read_store_file(path, MAX_BODY_BYTES, ReadMode::InStore { root }).map_err(|e| match e.kind() {
        _ if e.raw_os_error() == Some(libc::ELOOP) => "is a symlink".to_string(),
        std::io::ErrorKind::InvalidInput => "isn't a regular file".to_string(),
        std::io::ErrorKind::InvalidData => format!("is larger than {MAX_BODY_BYTES} bytes"),
        _ => "can't be read".to_string(),
    })
}

fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for entry in
        std::fs::read_dir(dir).map_err(|e| format!("{} can't be listed: {e}", dir.display()))?
    {
        let entry = entry.map_err(|e| format!("{} can't be listed: {e}", dir.display()))?;
        out.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
        if out.len() > MAX_AREA_ENTRIES {
            return Err(format!(
                "{} holds more than {MAX_AREA_ENTRIES} entries",
                dir.display()
            ));
        }
    }
    out.sort();
    Ok(out)
}

/// List the decision areas under the local `ctx_dir` as koto does,
/// reading the bytes of the files `wanted` names. `root` is the sessions
/// directory every open must stay inside. The paths come back beside the
/// listing, one per entry of `found` and in its order.
pub fn list_local(root: &Path, ctx_dir: &Path, wanted: &Wanted<'_>) -> (Listing, Vec<PathBuf>) {
    let mut listing = Listing::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Err(e) = real_dir(&ctx_dir.join("koto")) {
        listing.problem = Some(e);
        return (listing, paths);
    }
    let read_area = |area: Area,
                     dir: &Path,
                     listing: &mut Listing,
                     paths: &mut Vec<PathBuf>|
     -> Result<(), String> {
        let read = wanted.wants(&area);
        for (name, path) in entries(dir)? {
            let bytes = read.then(|| match std::fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => Err("is a symlink".to_string()),
                Ok(m) if !m.is_file() => Err("isn't a regular file".to_string()),
                Ok(_) => read_file(root, &path),
                Err(e) => Err(format!("can't be read: {e}")),
            });
            listing.found.push(Found {
                area: area.clone(),
                name,
                bytes,
            });
            paths.push(path);
        }
        Ok(())
    };

    let decisions = key_path(ctx_dir, DECISIONS_AREA);
    match real_dir(&decisions) {
        Ok(Some(())) => {
            if let Err(e) = read_area(Area::Decisions, &decisions, &mut listing, &mut paths) {
                listing.problem = Some(e);
                return (listing, paths);
            }
        }
        Ok(None) => {}
        Err(e) => {
            listing.problem = Some(e);
            return (listing, paths);
        }
    }

    let aimed = key_path(ctx_dir, AIMED_AREA);
    match real_dir(&aimed) {
        Ok(Some(())) => match entries(&aimed) {
            Ok(targets) => {
                for (target, path) in targets {
                    if let Err(e) = real_dir(&path)
                        .and_then(|d| d.ok_or_else(|| format!("{} vanished", path.display())))
                    {
                        listing.problem = Some(e);
                        return (listing, paths);
                    }
                    if !is_target_id(&target) {
                        listing.problem =
                            Some(format!("aimed target '{target}' isn't a session id"));
                        return (listing, paths);
                    }
                    if let Err(e) = read_area(Area::Aimed(target), &path, &mut listing, &mut paths)
                    {
                        listing.problem = Some(e);
                        return (listing, paths);
                    }
                }
            }
            Err(e) => {
                listing.problem = Some(e);
                return (listing, paths);
            }
        },
        Ok(None) => {}
        Err(e) => {
            listing.problem = Some(e);
            return (listing, paths);
        }
    }

    let packs = key_path(ctx_dir, PACKS_AREA);
    match real_dir(&packs) {
        Ok(None) => {}
        Ok(Some(())) => {
            if entries(&packs).map(|e| !e.is_empty()).unwrap_or(true) {
                listing.problem = Some(format!("{PACKS_AREA}/ is reserved and holds entries"));
            }
        }
        Err(e) => listing.problem = Some(e),
    }
    (listing, paths)
}

#[derive(Deserialize)]
struct ImportedFrom {
    #[allow(dead_code)]
    from_session: String,
    from_session_id: String,
}

const IMPORTED_FROM_KEY: &str = "koto/imported-from";

pub fn imported_from_id(root: &Path, session_dir: &Path) -> Option<String> {
    let path = session_dir.join("ctx").join(IMPORTED_FROM_KEY);
    let bytes = read_store_file(&path, 64 * 1024, ReadMode::InStore { root }).ok()?;
    let record: ImportedFrom = serde_json::from_slice(&bytes).ok()?;
    Some(record.from_session_id).filter(|id| !id.is_empty())
}

/// koto's `marker::read`: the session's supersede marker, `None` when it
/// has none, `Err` when it can't be trusted.
pub fn read_marker(root: &Path, ctx_dir: &Path) -> Result<Option<SupersedeMarker>, String> {
    let path = ctx_dir.join(SUPERSEDED_BY_KEY);
    let meta = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("its supersede marker can't be read: {e}")),
        Ok(meta) => meta,
    };
    if meta.file_type().is_symlink() {
        return Err("its supersede marker is a symlink".to_string());
    }
    if !meta.is_file() {
        return Err("its supersede marker isn't a regular file".to_string());
    }
    if std::fs::symlink_metadata(ctx_dir.join("koto")).map_or(true, |m| !m.is_dir()) {
        return Err("its ctx/koto directory is a symlink or not a directory".to_string());
    }
    if meta.len() > MAX_MARKER_BYTES as u64 {
        return Err(format!(
            "its supersede marker is larger than {MAX_MARKER_BYTES} bytes"
        ));
    }
    let bytes = read_store_file(&path, MAX_MARKER_BYTES as u64, ReadMode::InStore { root })
        .map_err(|e| format!("its supersede marker can't be read: {e}"))?;
    SupersedeMarker::parse(&bytes)
        .map(Some)
        .map_err(|e| format!("its supersede marker {e}"))
}
