//! A copy of koto's decision-area listing and its integrity checks.
//!
//! Copied from koto's `src/decisions/store.rs` (`list_local` and its
//! helpers), `src/decisions/read.rs` (`read_listed_as`, `imported_from_id`)
//! and `src/decisions/marker.rs` (`read`, `parse`), local store only. One
//! change: [`list_local`] reads the bytes only of the files `wanted` names,
//! and lists the rest without opening them, so a session holding one aimed
//! entry costs its area listings and that entry, never its other decisions.
//! A whole-session problem is found exactly as koto finds it, so a session
//! koto reads as unreadable reads unreadable here too.
//! `tests/session_questions_pin_test.rs` fails when a copied region of koto
//! changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::body::{is_decision_id, valid_workflow_name, DecisionBody, FORMAT_VERSION};
use crate::engine::types::SupersedeActor;
use crate::fs_read::{read_store_file, ReadMode};

pub const DECISIONS_AREA: &str = "koto/decisions";
pub const AIMED_AREA: &str = "koto/aimed";
pub const PACKS_AREA: &str = "koto/packs";
pub const MAX_AREA_ENTRIES: usize = 100_000;
const MAX_BODY_BYTES: u64 = super::body::MAX_BODY_BYTES as u64;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    Decisions,
    Aimed(String),
}

/// One file found in a session's areas. `bytes` is `None` for a file the
/// read didn't ask for.
#[derive(Debug, Clone)]
pub struct Found {
    pub area: Area,
    pub name: String,
    pub path: PathBuf,
    pub bytes: Option<Result<Vec<u8>, String>>,
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub found: Vec<Found>,
    pub problem: Option<String>,
}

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
        }
    }
}

pub fn is_target_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

pub fn key_path(ctx_dir: &Path, key: &str) -> PathBuf {
    key.split('/').fold(ctx_dir.to_path_buf(), |p, c| p.join(c))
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
/// directory every open must stay inside.
pub fn list_local(root: &Path, ctx_dir: &Path, wanted: &Wanted<'_>) -> Listing {
    let mut listing = Listing::default();
    if let Err(e) = real_dir(&ctx_dir.join("koto")) {
        listing.problem = Some(e);
        return listing;
    }
    let read_area = |area: Area, dir: &Path, listing: &mut Listing| -> Result<(), String> {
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
                path,
                bytes,
            });
        }
        Ok(())
    };

    let decisions = key_path(ctx_dir, DECISIONS_AREA);
    match real_dir(&decisions) {
        Ok(Some(())) => {
            if let Err(e) = read_area(Area::Decisions, &decisions, &mut listing) {
                listing.problem = Some(e);
                return listing;
            }
        }
        Ok(None) => {}
        Err(e) => {
            listing.problem = Some(e);
            return listing;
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
                        return listing;
                    }
                    if !is_target_id(&target) {
                        listing.problem =
                            Some(format!("aimed target '{target}' isn't a session id"));
                        return listing;
                    }
                    if let Err(e) = read_area(Area::Aimed(target), &path, &mut listing) {
                        listing.problem = Some(e);
                        return listing;
                    }
                }
            }
            Err(e) => {
                listing.problem = Some(e);
                return listing;
            }
        },
        Ok(None) => {}
        Err(e) => {
            listing.problem = Some(e);
            return listing;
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
    listing
}

/// A decision as the read found it.
#[derive(Debug, Clone)]
pub enum Entry {
    Decision(Box<DecisionBody>),
    Unreadable {
        session: String,
        id: Option<String>,
        reason: String,
    },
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

/// koto's `read_listed_as`: every decision the listing read, after the
/// integrity checks. A file the listing didn't read is left out.
pub fn read_listed_as(
    session: &str,
    listing: Listing,
    own_id: impl FnOnce() -> Option<String>,
    imported_id: impl FnOnce() -> Option<String>,
) -> Vec<Entry> {
    let unreadable = |id: Option<String>, reason: String| Entry::Unreadable {
        session: session.to_string(),
        id,
        reason,
    };
    if let Some(problem) = listing.problem {
        return vec![unreadable(None, problem)];
    }
    if listing.found.is_empty() {
        return Vec::new();
    }
    let own_id = own_id();
    let imported_id = imported_id();

    let mut seen_in: BTreeMap<String, Vec<Area>> = BTreeMap::new();
    for f in &listing.found {
        seen_in
            .entry(f.name.clone())
            .or_default()
            .push(f.area.clone());
    }

    let mut out = Vec::new();
    for f in listing.found {
        let Some(bytes) = f.bytes else { continue };
        if !is_decision_id(&f.name) {
            out.push(unreadable(
                None,
                format!(
                    "'{}' in {:?} isn't a decision id",
                    sanitize(&f.name),
                    f.area
                ),
            ));
            continue;
        }
        if seen_in.get(&f.name).is_some_and(|areas| areas.len() > 1) {
            if seen_in[&f.name].first() == Some(&f.area) {
                out.push(unreadable(
                    Some(f.name.clone()),
                    "the id appears in more than one area".to_string(),
                ));
            }
            continue;
        }
        let checked = bytes
            .and_then(|bytes| DecisionBody::parse(&bytes))
            .and_then(|body| {
                if body.id != f.name {
                    return Err("the body's id isn't its file name".to_string());
                }
                let carried = imported_id.as_deref() == Some(body.session.id.as_str());
                if body.session.name != session && !carried {
                    return Err("the body names another session".to_string());
                }
                if !carried && own_id.as_deref().is_some_and(|id| id != body.session.id) {
                    return Err("the body's session id isn't the session's".to_string());
                }
                match &f.area {
                    Area::Aimed(target) => {
                        let what = match body.kind.as_str() {
                            "reverse" => "reversal",
                            "answer" => "answer",
                            "readdress" => "pass-up",
                            _ => {
                                return Err("an aimed decision is neither a reversal, an \
                                            answer nor a pass-up"
                                    .to_string())
                            }
                        };
                        if body.target.as_ref().is_none_or(|t| &t.id != target) {
                            return Err(format!(
                                "the {what}'s target isn't the session it is filed under"
                            ));
                        }
                    }
                    Area::Decisions if body.kind == "reverse" => {
                        return Err("a reversal sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "answer" => {
                        return Err("an answer sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions if body.kind == "readdress" => {
                        return Err("a pass-up sits outside koto/aimed/".to_string());
                    }
                    Area::Decisions => {}
                }
                Ok(body)
            });
        match checked {
            Ok(body) => out.push(Entry::Decision(Box::new(body))),
            Err(reason) => out.push(unreadable(Some(f.name.clone()), reason)),
        }
    }
    out
}

fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(64).collect()
}

// ---- koto src/decisions/marker.rs ----

pub const SUPERSEDED_BY_KEY: &str = "koto/superseded-by";
pub const MAX_MARKER_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Successor {
    pub name: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupersedeMarker {
    pub v: u32,
    pub successor: Successor,
    pub actor: SupersedeActor,
    pub time: String,
    pub decisions_through: Option<String>,
}

impl SupersedeMarker {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_MARKER_BYTES {
            return Err(format!("is larger than {MAX_MARKER_BYTES} bytes"));
        }
        let marker: SupersedeMarker =
            serde_json::from_slice(bytes).map_err(|e| format!("doesn't parse: {e}"))?;
        if marker.v != FORMAT_VERSION {
            return Err(format!("has version {}, not {FORMAT_VERSION}", marker.v));
        }
        if !valid_workflow_name(&marker.successor.name) {
            return Err("names an invalid successor".to_string());
        }
        if !is_target_id(&marker.successor.id) {
            return Err("names an invalid successor session id".to_string());
        }
        if marker.time.is_empty() {
            return Err("records no time".to_string());
        }
        if let Some(through) = &marker.decisions_through {
            if !is_decision_id(through) {
                return Err(format!("'{through}' isn't a decision id"));
            }
        }
        Ok(marker)
    }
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
