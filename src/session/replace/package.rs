//! The package `koto session replace` cuts from a session
//! (DESIGN-session-replace.md, Decision 2): the log read at one point, the
//! context keys its fold leaves added, the decision areas, the entries
//! other sessions recorded aimed at the session's ids, and an index of all
//! of it, `package.json`, whose SHA-256 is the package digest the seal and
//! the absorbed entry name.
//!
//! Every part is checked against the log before it enters the package: a
//! key's file must hash to its last `context_added`, and the compiled
//! template must hash to the header's `template_hash`. A part that doesn't
//! is refused by name, since the remedy (adding the value again, compiling
//! the template again) is the caller's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::copies::{self, Filed, Note, Notes, Recorder};
use super::{ReplaceError, ReplaceErrorCode};
use crate::engine::types::{Event, EventPayload, StateFileHeader};
use crate::session::cloud::CloudBackend;
use crate::session::object_names;

/// The version of `package.json` this build writes.
pub const PACKAGE_VERSION: u32 = 1;

/// The decision areas a package carries verbatim, relative to `ctx/`.
pub const DECISION_AREAS: [&str; 5] = [
    "koto/decisions",
    "koto/aimed",
    "koto/packs",
    "koto/packets",
    "koto/copies",
];

/// N's log, read once: the header line and every event line after it, byte
/// for byte.
#[derive(Debug, Clone)]
pub struct Cut {
    /// The header, parsed as JSON so a successor's can be built from it with
    /// every field it holds.
    pub header: Value,
    /// The header, typed.
    pub typed: StateFileHeader,
    /// Every byte after the header line, each event line ending in `\n`.
    pub event_bytes: Vec<u8>,
    pub events: Vec<Event>,
    /// The last event's sequence number: the cut point.
    pub through_seq: u64,
    /// The whole log as read, header line included.
    pub log_bytes: Vec<u8>,
}

impl Cut {
    pub fn session_id(&self) -> &str {
        &self.typed.session_id
    }
}

/// Read N's log at `path` as a cut. A log that can't be read or parsed, or
/// whose last line isn't terminated (a write torn by a crash), is refused
/// `replace_unreadable`.
pub fn read_cut(path: &Path) -> Result<Cut, ReplaceError> {
    let unreadable = |why: String| {
        ReplaceError::new(
            ReplaceErrorCode::Unreadable,
            format!("the state log {} can't be read: {why}", path.display()),
        )
        .stage("checking")
    };
    let log_bytes = std::fs::read(path).map_err(|e| unreadable(e.to_string()))?;
    let Some(newline) = log_bytes.iter().position(|b| *b == b'\n') else {
        return Err(unreadable("it has no complete header line".to_string()));
    };
    let header: Value = serde_json::from_slice(&log_bytes[..newline])
        .map_err(|e| unreadable(format!("its header isn't JSON: {e}")))?;
    let event_bytes = log_bytes[newline + 1..].to_vec();
    if !event_bytes.is_empty() && event_bytes.last() != Some(&b'\n') {
        return Err(unreadable(
            "its last event line is unterminated, as a crash mid-write leaves it".to_string(),
        ));
    }
    let (typed, events) = crate::engine::persistence::parse_state_log(&log_bytes)
        .map_err(|e| unreadable(format!("{e:#}")))?;
    let through_seq = events.last().map(|e| e.seq).unwrap_or(0);
    Ok(Cut {
        header,
        typed,
        event_bytes,
        events,
        through_seq,
        log_bytes,
    })
}

/// One context key the fold leaves added, with its last add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedKey {
    pub hash: String,
    pub size: u64,
    pub writer: Option<String>,
    /// The timestamp of the last add.
    pub at: String,
}

/// The context keys `events` leave added: each `context_added` not removed
/// by a later `context_removed` or `context_cleared`, with its last add.
pub fn fold_keys(events: &[Event]) -> BTreeMap<String, FoldedKey> {
    let mut live = BTreeMap::new();
    for e in events {
        match &e.payload {
            EventPayload::ContextAdded {
                key,
                hash,
                size,
                writer,
                ..
            } => {
                live.insert(
                    key.clone(),
                    FoldedKey {
                        hash: hash.clone(),
                        size: *size,
                        writer: writer.clone(),
                        at: e.timestamp.clone(),
                    },
                );
            }
            EventPayload::ContextRemoved { key, .. } => {
                live.remove(key);
            }
            EventPayload::ContextCleared { keys, .. } => {
                for key in keys {
                    live.remove(key);
                }
            }
            _ => {}
        }
    }
    live
}

/// Whether a replace carries `key` into the successor. Everything local to
/// a host or a place is left behind and worked out again there: host-local
/// keys, the anchor keys, the `continues` and `closes` links, the
/// supersede-carry marker, and an earlier import's record, which becomes an
/// absorbed entry of kind `imported` instead.
pub fn carries_key(key: &str) -> bool {
    !crate::session::context::is_host_local_key(key)
        && !crate::session::import_links::dropped_on_import(key)
        && key != crate::session::CARRY_COMPLETE_KEY
        && !key.starts_with("koto/anchor")
}

/// The prefix, under a session's `ctx`, every uncarried area starts with.
pub const UNCARRIED_PREFIX: &str = "koto/children";

/// The areas a successor's start-copy and a parent's carry-up write into a
/// session's store without a log line, which neither [`gather`] nor the
/// cloud copy reads: replacing a session that holds any of them would leave
/// its decision copies, or the record that they arrived, behind.
const UNCARRIED: [(&str, &str); 3] = [
    (
        crate::decisions::children::start_copy::OWED_AREA,
        "its predecessor's start-copy into it is still owed; wait for it to finish (its next \
         tick or `koto session ensure` finishes it), or run the `koto init --continues \
         --supersede` that made it again",
    ),
    (
        crate::decisions::children::start_copy::COMPLETE_AREA,
        "it holds the completion marker of its predecessor's start-copy, which a replace \
         doesn't carry yet; it can't be replaced until a replace carries it",
    ),
    (
        crate::decisions::children::AREA,
        "it holds decision copies in its children's area (a start-copy's or a carry-up's), \
         which a replace doesn't carry yet; it can't be replaced until a replace carries them",
    ),
];

/// One `copies` tie for each uncarried area that holds anything, given the
/// session's store paths relative to its `ctx` (`/`-separated).
pub fn uncarried_ties<'a>(name: &str, rels: impl IntoIterator<Item = &'a str>) -> Vec<Value> {
    let mut held = [false; 3];
    for rel in rels {
        for (i, (area, _)) in UNCARRIED.iter().enumerate() {
            if rel.len() > area.len() && rel.starts_with(area) && rel[area.len()..].starts_with('/')
            {
                held[i] = true;
            }
        }
    }
    UNCARRIED
        .iter()
        .zip(held)
        .filter(|(_, h)| *h)
        .map(|((area, why), _)| {
            json!({
                "kind": "copies",
                "session": name,
                "area": area,
                "detail": format!("'{name}': {why}"),
            })
        })
        .collect()
}

/// Every file under `ctx_dir`'s uncarried areas, as `ctx`-relative paths.
/// An area that can't be read counts as held, so a replace never drops what
/// it couldn't look at.
pub fn uncarried_local(ctx_dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) -> bool {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let child = format!("{rel}/{}", entry.file_name().to_string_lossy());
            match entry.file_type() {
                Ok(t) if t.is_dir() => {
                    if !walk(&entry.path(), &child, out) {
                        return false;
                    }
                }
                Ok(_) => out.push(child),
                Err(_) => return false,
            }
        }
        true
    }
    let mut out = Vec::new();
    for (area, _) in UNCARRIED {
        let dir = crate::decisions::store::key_path(ctx_dir, area);
        if !walk(&dir, area, &mut out) {
            out.push(format!("{area}/unreadable"));
        }
    }
    out
}

/// [`uncarried_ties`] over the bucket's copy of `name` at `prefix`: one
/// listing under the areas' shared prefix. A listing that fails refuses
/// rather than reading as empty; `undone` is what the caller hasn't done
/// yet ("written", "sealed"), for the message.
pub(crate) fn uncarried_in_bucket(
    cloud: &CloudBackend,
    prefix: &str,
    name: &str,
    undone: &str,
) -> Result<Vec<Value>, ReplaceError> {
    let ctx = format!("{prefix}/{name}/ctx/");
    let listed = cloud
        .replace_list(&format!("{ctx}{UNCARRIED_PREFIX}"))
        .map_err(|e| {
            let mut refusal = ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!(
                    "whether '{name}' holds decision copies a replace doesn't carry can't be \
                     read from the bucket: {e:#}; nothing was {undone}"
                ),
            );
            refusal.network = crate::session::cloud::is_network_failure(&e);
            refusal
        })?;
    Ok(uncarried_ties(
        name,
        listed.iter().filter_map(|o| o.key.strip_prefix(&ctx)),
    ))
}

/// The refusal of a session with `ties`; `undone` as in
/// [`uncarried_in_bucket`].
pub(crate) fn not_alone(name: &str, ties: Vec<Value>, undone: &str) -> ReplaceError {
    let mut e = ReplaceError::new(
        ReplaceErrorCode::NotAlone,
        format!(
            "'{name}' doesn't stand alone, so it can't be replaced; nothing was {undone}. \
             Settle each tie listed in `ties` and run the replace again"
        ),
    );
    e.listed = ties;
    e
}

/// One file of the package, by its path under the session directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Relative to the session directory, `/`-separated.
    pub rel: String,
    /// Where the bytes come from.
    pub from: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// What a package holds besides the log.
#[derive(Debug, Clone, Default)]
pub struct Contents {
    /// The carried keys, with their last add.
    pub keys: BTreeMap<String, FoldedKey>,
    /// Every file placed in the successor but its log and manifest: key
    /// contents, decision-area files and copies of other sessions' entries.
    pub parts: Vec<Part>,
    /// Keys the source held through the import it was built by
    /// (`koto/imported-from`), as `(from_session, from_session_id)`.
    pub imported_from: Option<(String, String)>,
    /// What to say of the other sessions' entries.
    pub(super) notes: Notes,
}

fn sha256_file(path: &Path) -> std::io::Result<(String, u64, Vec<u8>)> {
    let bytes = std::fs::read(path)?;
    Ok((
        crate::session::sync_stamp::sha256_hex(&bytes),
        bytes.len() as u64,
        bytes,
    ))
}

/// Gather N's carried keys and decision areas from `session_dir`, checking
/// each key's file against its last add in `cut`, and the entries the
/// sessions in `others` recorded aimed at any of `own_ids`.
///
/// `others` is each other session.
pub fn gather(
    session_dir: &Path,
    cut: &Cut,
    own_ids: &[String],
    others: &[Recorder],
) -> Result<Contents, ReplaceError> {
    let ctx = session_dir.join("ctx");
    let mut contents = Contents::default();

    for (key, last) in fold_keys(&cut.events) {
        if key == crate::session::import_links::IMPORTED_FROM_KEY {
            if let Ok(bytes) = std::fs::read(ctx.join(&key)) {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if let (Some(s), Some(id)) =
                        (v["from_session"].as_str(), v["from_session_id"].as_str())
                    {
                        contents.imported_from = Some((s.to_string(), id.to_string()));
                    }
                }
            }
        }
        if !carries_key(&key) {
            continue;
        }
        // The key comes from the log, so it is checked before it is a path.
        let session = &cut.typed.workflow;
        let path = object_names::context_path(session, &ctx, &key).map_err(|_| {
            ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!(
                    "session '{session}': its log names the key {}, which can't be a file in the \
                     session's folder, so koto didn't read it and nothing was written. Leave the \
                     session as it is, start a new one for the work, and check who can write to \
                     the store",
                    crate::session::validate::shown_name(&key)
                ),
            )
            .stage("copying")
        })?;
        let unreadable = |why: &str| {
            ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!(
                    "session '{session}': key '{key}' {why}; nothing was written. Add the value \
                     again with `koto context add` and run the replace again"
                ),
            )
            .stage("copying")
        };
        let (sha256, size, _) = match sha256_file(&path) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(unreadable("is in the log but its file is missing"))
            }
            Err(e) => return Err(unreadable(&format!("can't be read: {e}"))),
        };
        if sha256 != last.hash || size != last.size {
            return Err(unreadable(
                "doesn't match the log's last add: its file was changed since",
            ));
        }
        contents.parts.push(Part {
            rel: format!("ctx/{key}"),
            from: path,
            sha256,
            size,
        });
        contents.keys.insert(key, last);
    }

    for area in DECISION_AREAS {
        let root = ctx.join(area);
        let mut files = Vec::new();
        walk_files(&root, &mut files, &mut Vec::new()).map_err(|e| {
            ReplaceError::new(
                ReplaceErrorCode::Unreadable,
                format!("the decision area {area} can't be listed: {e}"),
            )
            .stage("copying")
        })?;
        for file in files {
            let rel_in = file.strip_prefix(&ctx).unwrap_or(&file);
            let rel = format!("ctx/{}", rel_in.to_string_lossy());
            let (sha256, size, _) = sha256_file(&file).map_err(|e| {
                ReplaceError::new(
                    ReplaceErrorCode::Unreadable,
                    format!("{rel} can't be read: {e}"),
                )
                .stage("copying")
            })?;
            contents.parts.push(Part {
                rel,
                from: file,
                sha256,
                size,
            });
        }
    }

    // Entries other sessions recorded aimed at any of N's ids go to the
    // successor's copies area, under the session id each names.
    let mut parts: BTreeMap<String, Part> = BTreeMap::new();
    for part in std::mem::take(&mut contents.parts) {
        parts.entry(part.rel.clone()).or_insert(part);
    }
    let held: Vec<String> = own_ids
        .iter()
        .cloned()
        .chain(contents.imported_from.iter().map(|(_, id)| id.clone()))
        .collect();
    let mut notes = Notes::default();
    // That a record couldn't be checked is true whatever comes of this run,
    // so it is said at once: a run that finishes this one won't look at the
    // earlier ids again.
    let unchecked = |notes: &mut Notes, again: bool, note: Note| {
        if again {
            notes.present.push(note);
        } else {
            note.say("");
        }
    };
    for recorder in others {
        if recorder.id.is_empty() {
            continue;
        }
        for (id, at) in &recorder.missed {
            let again = own_ids.first() == Some(id);
            unchecked(&mut notes, again, Note::unchecked(&recorder.name, at));
        }
        let at_of = |path: &Path| {
            let rel = path.strip_prefix(&recorder.dir).unwrap_or(path);
            rel.display().to_string()
        };
        let mut own = None;
        for id in own_ids.iter().filter(|id| !id.is_empty()) {
            let aimed = crate::session::local::LocalBackend::recorded_path(
                &cut.typed.workflow,
                "session id",
                &recorder.dir.join("ctx/koto/aimed"),
                id,
            )
            .map_err(|e| {
                ReplaceError::new(ReplaceErrorCode::Unreadable, e.to_string()).stage("copying")
            })?;
            // Records aimed at the source's present id are gone through
            // again after the seal.
            let again = own_ids.first() == Some(id);
            let mut files = Vec::new();
            let mut odd = Vec::new();
            if walk_files(&aimed, &mut files, &mut odd).is_err() {
                odd.push(aimed);
            }
            for file in files {
                let Some(record) = file.file_name().map(|n| n.to_string_lossy().into_owned())
                else {
                    continue;
                };
                let (sha256, size, bytes) = match sha256_file(&file) {
                    Ok(read) => read,
                    Err(_) => {
                        odd.push(file);
                        continue;
                    }
                };
                let own = own.get_or_insert_with(|| recorder.own_ids());
                let place = copies::place(&recorder.id, own, id, &record, &bytes, &held);
                let there = |rel: &str| {
                    parts
                        .get(rel)
                        .map(|part| std::fs::read(&part.from))
                        .transpose()
                };
                let at = at_of(&file);
                let (filed, note) = copies::file(&recorder.name, &at, &place, &bytes, &held, there)
                    .map_err(|e| {
                        ReplaceError::new(
                            ReplaceErrorCode::Unreadable,
                            format!("{} can't be read: {e}", place.rel()),
                        )
                        .stage("copying")
                    })?;
                copies::moved(&mut notes.earlier, &place.rel(), &filed);
                copies::moved(&mut notes.present, &place.rel(), &filed);
                if let Some(note) = note {
                    if note.is_unchecked() {
                        unchecked(&mut notes, again, note);
                    } else if again {
                        notes.present.push(note);
                    } else {
                        notes.earlier.push(note);
                    }
                }
                let rel = match filed {
                    Filed::Held => continue,
                    Filed::At(rel) => rel,
                    Filed::Swap(moved) => {
                        if let Some(mut part) = parts.remove(&place.rel()) {
                            part.rel = moved.clone();
                            parts.insert(moved, part);
                        }
                        place.rel()
                    }
                };
                parts.insert(
                    rel.clone(),
                    Part {
                        rel,
                        from: file,
                        sha256,
                        size,
                    },
                );
            }
            for path in odd {
                let note = Note::unchecked(&recorder.name, &at_of(&path));
                unchecked(&mut notes, again, note);
            }
        }
    }
    contents.notes = notes;
    contents.parts = parts.into_values().collect();
    Ok(contents)
}

/// Every regular file under `dir`, depth first; nothing when `dir` is
/// missing. Lock files and temporary files are skipped: they hold no
/// record. What isn't a regular file goes to `odd`, a directory too.
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>, odd: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<_> = entries.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            odd.push(entry.path());
            walk_files(&entry.path(), out, odd)?;
        } else if name.ends_with(".lock") || name.starts_with('.') {
            continue;
        } else if kind.is_file() {
            out.push(entry.path());
        } else {
            odd.push(entry.path());
        }
    }
    Ok(())
}

/// The compiled template `cut` runs under: its path, from the first
/// `workflow_initialized`, checked to hash to the header's
/// `template_hash`.
pub fn checked_template(cut: &Cut) -> Result<(PathBuf, Vec<u8>), ReplaceError> {
    // Quoted by it: the header can come from a bucket.
    let name = crate::session::validate::shown_name(&cut.typed.workflow);
    let refuse =
        |why: String| ReplaceError::new(ReplaceErrorCode::Unreadable, why).stage("copying");
    let path = cut
        .events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::WorkflowInitialized { template_path, .. } => {
                Some(PathBuf::from(template_path))
            }
            _ => None,
        })
        .ok_or_else(|| {
            refuse(format!(
                "session {name}: its log names no compiled template"
            ))
        })?;
    if crate::engine::persistence::usable_template_path(&path.to_string_lossy()).is_none() {
        return Err(refuse(format!(
            "session {name}: its log names {path:?} as its compiled template, which isn't in \
             the template cache, so koto didn't read it. {}",
            crate::engine::persistence::TEMPLATE_ELSEWHERE
        )));
    }
    let bytes = std::fs::read(&path).map_err(|e| {
        refuse(format!(
            "session {name}: the compiled template its log names, {path:?}, can't be read \
             ({e}). If this machine's template cache was cleared, `koto template compile` on the \
             template you started the session from puts it back. Otherwise leave the session as \
             it is, start a new one for the work, and check who can write to the store"
        ))
    })?;
    let hash = crate::session::sync_stamp::sha256_hex(&bytes);
    if hash != cut.typed.template_hash {
        return Err(refuse(format!(
            "session {name}: the compiled template its log names, {path:?}, hashes to {hash}, \
             not the session's template_hash {}",
            cut.typed.template_hash
        )));
    }
    Ok((path, bytes))
}

/// The package index, `package.json`: what the package holds and the hash
/// of each part, so the receiving side can be checked against it.
pub fn index(name: &str, cut: &Cut, contents: &Contents, restart: bool) -> Value {
    let parts: serde_json::Map<String, Value> = contents
        .parts
        .iter()
        .map(|p| (p.rel.clone(), json!({"sha256": p.sha256, "size": p.size})))
        .collect();
    json!({
        "v": PACKAGE_VERSION,
        "source": {"name": name, "session_id": cut.session_id()},
        "through_seq": cut.through_seq,
        "events": {
            "count": cut.events.len(),
            "size": cut.event_bytes.len(),
            "sha256": crate::session::sync_stamp::sha256_hex(&cut.event_bytes),
        },
        "template_hash": cut.typed.template_hash,
        "keys": contents.keys.keys().collect::<Vec<_>>(),
        "parts": parts,
        "restart": restart,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(lines: &[&str]) -> Vec<Event> {
        let mut log = String::from(
            r#"{"schema_version":1,"workflow":"n","template_hash":"h","created_at":"t"}"#,
        );
        log.push('\n');
        for l in lines {
            log.push_str(l);
            log.push('\n');
        }
        crate::engine::persistence::parse_state_log(log.as_bytes())
            .unwrap()
            .1
    }

    #[test]
    fn a_cleared_key_is_not_carried_and_a_key_added_again_is() {
        let events = events(&[
            r#"{"seq":1,"timestamp":"t1","type":"context_added","payload":{"key":"a","hash":"h1","size":1}}"#,
            r#"{"seq":2,"timestamp":"t2","type":"context_added","payload":{"key":"b","hash":"h2","size":2}}"#,
            r#"{"seq":3,"timestamp":"t3","type":"context_cleared","payload":{"state":"s","keys":["a","b"],"entry_seq":2}}"#,
            r#"{"seq":4,"timestamp":"t4","type":"context_added","payload":{"key":"b","hash":"h4","size":4}}"#,
            r#"{"seq":5,"timestamp":"t5","type":"context_added","payload":{"key":"c","hash":"h5","size":5}}"#,
            r#"{"seq":6,"timestamp":"t6","type":"context_removed","payload":{"key":"c"}}"#,
        ]);
        let live = fold_keys(&events);
        assert_eq!(live.keys().collect::<Vec<_>>(), vec!["b"]);
        assert_eq!(live["b"].hash, "h4");
        assert_eq!(live["b"].at, "t4");
    }

    /// A template outside the cache is refused with the session's name and
    /// what to do, and never with a call to replace again.
    #[test]
    fn a_template_outside_the_cache_is_refused_with_the_session_named() {
        let dir = tempfile::TempDir::new().unwrap();
        let outside = dir.path().join("t.json");
        std::fs::write(&outside, "{}").unwrap();
        let log = [
            json!({"schema_version": 1, "workflow": "one", "template_hash": "h", "created_at": "t"}),
            json!({"seq": 1, "timestamp": "t1", "type": "workflow_initialized",
                "payload": {"template_path": outside, "variables": {}}}),
        ];
        let log: String = log.iter().map(|l| format!("{l}\n")).collect();
        let path = dir.path().join("log");
        std::fs::write(&path, log).unwrap();
        let said = checked_template(&read_cut(&path).unwrap())
            .unwrap_err()
            .message;
        assert!(said.contains("session 'one'"), "{said}");
        assert!(said.contains("check who can write to the store"), "{said}");
        assert!(!said.contains("replace again"), "{said}");
    }

    #[test]
    fn host_and_place_keys_stay_behind() {
        assert!(carries_key("notes/a"));
        assert!(carries_key("koto/links/held-by/anchor-x"));
        assert!(!carries_key("workflows/publish-location"));
        assert!(!carries_key("koto/links/continues/old"));
        assert!(!carries_key("koto/links/closes/x"));
        assert!(!carries_key("koto/imported-from"));
        assert!(!carries_key("koto/superseded-carry-complete"));
        assert!(!carries_key("koto/anchor/observed"));
    }
}
