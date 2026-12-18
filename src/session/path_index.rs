//! The path index `koto session needed` reads: `<sessions>/.path-index.jsonl`,
//! which says which sessions could be anchored under a path without reading
//! every session's header.
//!
//! One row per line, each tagged with the format version:
//!
//! ```text
//! {"v":1,"t":"built","koto":"<version>","at":"<rfc3339>"}
//! {"v":1,"t":"session","name":"<name>","id":"<id>","kind":"ordinary","anchor":"<dir>"}
//! {"v":1,"t":"unreadable","name":"<name>"}
//! {"v":1,"t":"long","name":"<name>"}
//! {"v":1,"t":"continues","holder":"<name>","peer":"<pred>","peer_id":"<id or null>"}
//! {"v":1,"t":"import","copy":"<name>","from":"<source>","from_id":"<id>"}
//! {"v":1,"t":"witness","name":"<name>","dev":<n>,"ino":<n>,"born":"<ns or null>","ctime":"<ns>","size":<n>}
//! ```
//!
//! A witness is an lstat of a session's state log taken before its header
//! was read. It vouches for the session's fact rows (`session`,
//! `unreadable`, `long`) that come before it. Every write to a state log
//! moves its ctime, size or inode, so a log that differs from its newest
//! witness, a session with no witness, and a session with a fact row after
//! its newest witness are all read, never trusted.
//!
//! The one rule behind every choice here: anything the index can't vouch
//! for is read, and anything that can't be read keeps the path. The index
//! only ever adds sessions to the set `needed` judges; it never removes one
//! the exact scan would have judged as needing the path. An index that is
//! missing, damaged or in a format this build doesn't know, a store on a
//! filesystem whose ctime isn't trusted, and a listing entry that isn't a
//! plain session directory all send the call to the exact scan.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde_json::{json, Value};

use crate::session::hierarchy::{is_session_entry, SessionFacts};
use crate::session::needed::read_header;
use crate::session::state_file_name;
use crate::session::validate::validate_session_id;

/// The index file, in the sessions directory.
pub const INDEX_FILE: &str = ".path-index.jsonl";

/// The lock file a rebuild takes exclusively. The writers and the refresh
/// that take it shared arrive in later steps.
pub const LOCK_FILE: &str = ".path-index.lock";

/// The one format version this build reads and writes.
const FORMAT_VERSION: u64 = 1;

/// A row longer than this is written as `long`: the reader opens that
/// session's header on every call instead.
const MAX_ROW_BYTES: usize = 4096;

/// A witness is written only when the log's ctime is at least this much
/// older than the lstat that observed it (git's rule for racy entries).
const RACY_MARGIN_NS: i128 = 2_000_000_000;

/// How long a rebuild waits for the index lock before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// What a rebuild wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildReport {
    /// Sessions the store listed.
    pub sessions: usize,
    /// Sessions given a witness: those whose log was old enough to trust.
    pub witnessed: usize,
    /// Continues and import rows written.
    pub lineage_rows: usize,
}

/// The sessions `needed` must judge when the index answers.
#[derive(Debug)]
pub struct Candidates {
    /// Sessions the index can't rule out: no witness, a witness that no
    /// longer matches, or anchored (or possibly anchored) under the path.
    pub candidates: Vec<String>,
    /// The candidates and the sessions their lineage reaches, in the order
    /// they sort. A graph over these judges every candidate as the whole
    /// store would.
    pub closure: Vec<String>,
}

/// A fact row, as the index recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fact {
    Session {
        id: Option<String>,
        ordinary: bool,
        anchor: Option<String>,
    },
    Unreadable,
    Long,
}

/// What an lstat of a state log recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Witness {
    dev: u64,
    ino: u64,
    born: Option<String>,
    ctime: String,
    size: u64,
}

/// What the index holds about one session.
#[derive(Debug, Default)]
struct Entry {
    facts: Vec<Fact>,
    /// The newest witness row.
    witness: Option<Witness>,
    /// A fact row came after the newest witness.
    fact_after_witness: bool,
}

#[derive(Debug, Default)]
struct Index {
    sessions: BTreeMap<String, Entry>,
    /// `(holder, peer, peer_id)`
    continues: Vec<(String, String, Option<String>)>,
    /// `(copy, from, from_id)`
    imports: Vec<(String, String, String)>,
}

/// Whether the header's `execution_dir` string `anchor` is at or under
/// `target`, by whole path components. The one test both routes use: the
/// index stores the header's string byte for byte, so the fast path asks
/// what the exact scan asks.
pub fn anchor_under(anchor: &str, target: &Path) -> bool {
    crate::session::inventory::under_dir(Path::new(anchor), target)
}

// ---------------------------------------------------------------------------
// Witnesses
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn witness_of(meta: &fs::Metadata) -> Witness {
    use std::os::unix::fs::MetadataExt;
    let ctime = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
    let born = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string());
    Witness {
        dev: meta.dev(),
        ino: meta.ino(),
        born,
        ctime: ctime.to_string(),
        size: meta.len(),
    }
}

#[cfg(not(unix))]
fn witness_of(meta: &fs::Metadata) -> Witness {
    Witness {
        dev: 0,
        ino: 0,
        born: None,
        ctime: "0".to_string(),
        size: meta.len(),
    }
}

/// Whether `w`'s ctime is old enough, against `observed_at`, to vouch for.
fn witness_is_settled(w: &Witness, observed_at: SystemTime) -> bool {
    let Ok(ctime) = w.ctime.parse::<i128>() else {
        return false;
    };
    let Ok(now) = observed_at.duration_since(UNIX_EPOCH) else {
        return false;
    };
    now.as_nanos() as i128 - ctime >= RACY_MARGIN_NS
}

// ---------------------------------------------------------------------------
// Reading the index
// ---------------------------------------------------------------------------

fn str_field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

/// Fold one parsed row into `index`. `Err` names why the row can't be read,
/// which sends the call to the exact scan.
fn fold_row(index: &mut Index, row: &Value) -> Result<(), String> {
    if row.get("v").and_then(Value::as_u64) != Some(FORMAT_VERSION) {
        return Err("the index's format version isn't one this build reads".to_string());
    }
    let bad = || "a row of the index is malformed".to_string();
    match str_field(row, "t") {
        Some("built") => {}
        Some("session") => {
            let name = str_field(row, "name").ok_or_else(bad)?;
            let anchor = match row.get("anchor") {
                Some(Value::Null) => None,
                Some(Value::String(a)) => Some(a.clone()),
                _ => return Err(bad()),
            };
            let entry = index.sessions.entry(name.to_string()).or_default();
            entry.facts.push(Fact::Session {
                id: str_field(row, "id").map(str::to_string),
                ordinary: str_field(row, "kind") == Some("ordinary"),
                anchor,
            });
            entry.fact_after_witness = true;
        }
        Some(kind @ ("unreadable" | "long")) => {
            let name = str_field(row, "name").ok_or_else(bad)?;
            let entry = index.sessions.entry(name.to_string()).or_default();
            entry.facts.push(if kind == "long" {
                Fact::Long
            } else {
                Fact::Unreadable
            });
            entry.fact_after_witness = true;
        }
        Some("continues") => {
            index.continues.push((
                str_field(row, "holder").ok_or_else(bad)?.to_string(),
                str_field(row, "peer").ok_or_else(bad)?.to_string(),
                str_field(row, "peer_id").map(str::to_string),
            ));
        }
        Some("import") => {
            index.imports.push((
                str_field(row, "copy").ok_or_else(bad)?.to_string(),
                str_field(row, "from").ok_or_else(bad)?.to_string(),
                str_field(row, "from_id").unwrap_or_default().to_string(),
            ));
        }
        Some("witness") => {
            let name = str_field(row, "name").ok_or_else(bad)?;
            let witness = Witness {
                dev: row.get("dev").and_then(Value::as_u64).ok_or_else(bad)?,
                ino: row.get("ino").and_then(Value::as_u64).ok_or_else(bad)?,
                born: str_field(row, "born").map(str::to_string),
                ctime: str_field(row, "ctime").ok_or_else(bad)?.to_string(),
                size: row.get("size").and_then(Value::as_u64).ok_or_else(bad)?,
            };
            let entry = index.sessions.entry(name.to_string()).or_default();
            entry.witness = Some(witness);
            entry.fact_after_witness = false;
        }
        _ => return Err("the index holds a row type this build doesn't know".to_string()),
    }
    Ok(())
}

/// Parse the index at `base`. Missing, an unknown version, an unknown row
/// type or any line that doesn't parse is `Err` with the reason, except a
/// final line with no newline, which is a crashed append and is skipped.
fn read_index(base: &Path) -> Result<Index, String> {
    let path = base.join(INDEX_FILE);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("there is no path index".to_string())
        }
        Err(e) => return Err(format!("the path index can't be read: {e}")),
    };
    let mut index = Index::default();
    let mut rest = bytes.as_slice();
    while !rest.is_empty() {
        let (line, complete, next) = match rest.iter().position(|b| *b == b'\n') {
            Some(i) => (&rest[..i], true, &rest[i + 1..]),
            None => (rest, false, &rest[rest.len()..]),
        };
        rest = next;
        let parsed: Result<Value, _> = serde_json::from_slice(line);
        match parsed {
            Ok(row) if row.is_object() => fold_row(&mut index, &row)?,
            // A crashed append leaves a last line with no newline.
            _ if !complete => {}
            _ => return Err("a line of the path index doesn't parse".to_string()),
        }
    }
    Ok(index)
}

// ---------------------------------------------------------------------------
// The filesystem type check
// ---------------------------------------------------------------------------

/// Whether the filesystem holding `path` keeps ctime in the kernel: APFS,
/// HFS+, ext2/3/4, XFS and Btrfs. Any other type, and a `statfs` that
/// fails, is not trusted. A debug build reads `KOTO_TEST_PATH_INDEX_FSTYPE`
/// as the type name, so tests don't depend on what the temporary directory
/// sits on; a release build compiles it out.
#[cfg(unix)]
fn fs_trusted(path: &Path) -> bool {
    #[cfg(debug_assertions)]
    {
        if let Ok(faked) = std::env::var("KOTO_TEST_PATH_INDEX_FSTYPE") {
            return matches!(faked.as_str(), "apfs" | "hfs" | "ext4" | "xfs" | "btrfs");
        }
    }
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `st` is a plain-data struct statfs fills in; `c_path` is a
    // NUL-terminated string that lives across the call.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let name: Vec<u8> = st
            .f_fstypename
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        matches!(name.as_slice(), b"apfs" | b"hfs")
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        const EXT: u64 = 0xEF53;
        const XFS: u64 = 0x5846_5342;
        const BTRFS: u64 = 0x9123_683E;
        matches!((st.f_type as u64) & 0xFFFF_FFFF, EXT | XFS | BTRFS)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let _ = st;
        false
    }
}

#[cfg(not(unix))]
fn fs_trusted(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn device_of(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.dev()
}

#[cfg(not(unix))]
fn device_of(_meta: &fs::Metadata) -> u64 {
    0
}

// ---------------------------------------------------------------------------
// The read path
// ---------------------------------------------------------------------------

/// Pick the sessions `needed` must judge for `target`, from the index.
/// `Err` is the reason the index can't be trusted, which sends the call to
/// the exact scan.
pub fn candidates(base: &Path, target: &Path) -> Result<Candidates, String> {
    if cfg!(not(unix)) {
        return Err("this platform keeps no trusted change time".to_string());
    }
    let base_meta =
        fs::metadata(base).map_err(|e| format!("the sessions directory can't be read: {e}"))?;
    let base_dev = device_of(&base_meta);
    let mut devices: HashMap<u64, bool> = HashMap::new();
    if !fs_trusted(base) {
        return Err(
            "the sessions directory is on a filesystem whose change time isn't trusted".to_string(),
        );
    }
    devices.insert(base_dev, true);

    let index = read_index(base)?;

    // One listing: only names that could be sessions, and only plain
    // directories (a symlinked session directory is today's answer 2, so the
    // exact scan answers it).
    let mut listed: Vec<String> = Vec::new();
    let entries =
        fs::read_dir(base).map_err(|e| format!("the sessions directory can't be listed: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("the sessions directory can't be listed: {e}"))?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') || validate_session_id(&name).is_err() {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() => listed.push(name),
            _ => return Err("a session entry is a symlink or not a directory".to_string()),
        }
    }
    listed.sort();

    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for name in &listed {
        let log = base.join(name).join(state_file_name(name));
        let witness_now = match fs::symlink_metadata(&log) {
            Ok(meta) if meta.file_type().is_file() => {
                let dev = device_of(&meta);
                let trusted = match devices.get(&dev) {
                    Some(t) => *t,
                    None => {
                        let t = fs_trusted(&log);
                        devices.insert(dev, t);
                        t
                    }
                };
                if !trusted {
                    return Err(
                        "a state log is on a filesystem whose change time isn't trusted"
                            .to_string(),
                    );
                }
                Some(witness_of(&meta))
            }
            _ => None,
        };
        let vouched = match (index.sessions.get(name), &witness_now) {
            (Some(entry), Some(now)) => {
                entry.witness.as_ref() == Some(now)
                    && !entry.fact_after_witness
                    && now.dev == base_dev
            }
            _ => false,
        };
        if !vouched {
            candidates.insert(name.clone());
            continue;
        }
        let entry = &index.sessions[name];
        let under = entry.facts.iter().any(|fact| match fact {
            Fact::Unreadable | Fact::Long => true,
            Fact::Session {
                ordinary, anchor, ..
            } => *ordinary && anchor.as_deref().is_none_or(|a| anchor_under(a, target)),
        });
        // A session with a witness but no fact row is unvouched in effect.
        if under || entry.facts.is_empty() {
            candidates.insert(name.clone());
        }
    }
    // The same entry test the exact scan makes before it counts a session.
    candidates.retain(|name| is_session_entry(base, name));

    let closure = close_over_lineage(base, &index, &listed, &candidates);
    Ok(Candidates {
        candidates: candidates.into_iter().collect(),
        closure,
    })
}

/// The candidates plus every session their lineage reaches: the holders of
/// continues links that name a member (by name, or by the member's id), the
/// local copies an import made of one, and the sessions a holder's link
/// names by id. Lineage is read from the holders' and copies' own files by
/// the judgment; the rows only say whom to read.
fn close_over_lineage(
    base: &Path,
    index: &Index,
    listed: &[String],
    candidates: &BTreeSet<String>,
) -> Vec<String> {
    let listed: BTreeSet<&str> = listed.iter().map(String::as_str).collect();
    // Ids by name: the index's rows, replaced by the real header's for every
    // candidate, whose header is read anyway.
    let mut ids: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (name, entry) in &index.sessions {
        for fact in &entry.facts {
            if let Fact::Session { id: Some(id), .. } = fact {
                ids.entry(name.as_str()).or_default().insert(id.clone());
            }
        }
    }
    let mut real: BTreeMap<String, String> = BTreeMap::new();
    for name in candidates {
        if let Ok(header) = read_header(base, name) {
            if let Some(id) = header.get("session_id").and_then(Value::as_str) {
                real.insert(name.clone(), id.to_string());
            }
        }
    }
    let mut names_by_id: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for (name, set) in &ids {
        if real.contains_key(*name) {
            continue;
        }
        for id in set {
            names_by_id.entry(id.clone()).or_default().insert(name);
        }
    }
    for (name, id) in &real {
        names_by_id
            .entry(id.clone())
            .or_default()
            .insert(name.as_str());
    }
    let ids_of = |name: &str| -> BTreeSet<String> {
        match real.get(name) {
            Some(id) => BTreeSet::from([id.clone()]),
            None => ids.get(name).cloned().unwrap_or_default(),
        }
    };

    let mut included: BTreeSet<String> = candidates.clone();
    let mut queue: Vec<String> = candidates.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        let my_ids = ids_of(&name);
        let mut reached: BTreeSet<&str> = BTreeSet::new();
        for (holder, peer, peer_id) in &index.continues {
            let names_me = *peer == name || peer_id.as_ref().is_some_and(|id| my_ids.contains(id));
            if !names_me {
                continue;
            }
            reached.insert(holder.as_str());
            // The session the holder's link resolves to by id, if another.
            if let Some(id) = peer_id {
                if let Some(named) = names_by_id.get(id) {
                    reached.extend(named.iter().copied());
                }
            }
        }
        for (copy, from, from_id) in &index.imports {
            if *from == name || (!from_id.is_empty() && my_ids.contains(from_id)) {
                reached.insert(copy.as_str());
            }
        }
        for other in reached {
            if listed.contains(other)
                && is_session_entry(base, other)
                && included.insert(other.to_string())
            {
                queue.push(other.to_string());
            }
        }
    }
    included.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Rebuild
// ---------------------------------------------------------------------------

/// Take the index lock exclusively within [`LOCK_WAIT`].
#[cfg(unix)]
fn lock_exclusive(base: &Path) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = base.join(LOCK_FILE);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    match crate::session::tick_lock::flock_within(&file, LOCK_WAIT, Instant::now())? {
        Some(_) => Ok(file),
        None => {
            anyhow::bail!("the path index is locked by another koto process; try again in a moment")
        }
    }
}

#[cfg(not(unix))]
fn lock_exclusive(_base: &Path) -> Result<fs::File> {
    anyhow::bail!("the path index needs flock, which this platform lacks")
}

fn row(t: &str, mut fields: Value) -> String {
    let object = fields.as_object_mut().expect("a row is an object");
    object.insert("v".to_string(), json!(FORMAT_VERSION));
    object.insert("t".to_string(), json!(t));
    let mut line = serde_json::to_string(&fields).expect("a row serializes");
    line.push('\n');
    line
}

/// A fact row, or `long` when it wouldn't fit [`MAX_ROW_BYTES`].
fn fact_row(name: &str, session_row: String) -> String {
    if session_row.len() > MAX_ROW_BYTES {
        row("long", json!({ "name": name }))
    } else {
        session_row
    }
}

/// Rebuild the index of the sessions directory `base` from scratch and
/// rename it into place. Every session's state log is lstatted before its
/// header is read, and the witness follows its fact rows, as the read path
/// requires.
pub fn rebuild(base: &Path) -> Result<RebuildReport> {
    fs::create_dir_all(base).with_context(|| format!("failed to create {}", base.display()))?;
    let _lock = lock_exclusive(base)?;
    let names = crate::session::hierarchy::session_names(base)?;

    let mut out = row(
        "built",
        json!({ "koto": env!("CARGO_PKG_VERSION"), "at": crate::engine::types::now_iso8601() }),
    );
    let mut report = RebuildReport {
        sessions: names.len(),
        witnessed: 0,
        lineage_rows: 0,
    };
    let mut lineage = String::new();
    for name in &names {
        let log = base.join(name).join(state_file_name(name));
        // The lstat comes first: a write between it and the header read
        // leaves a witness that no longer matches, never a wrong answer.
        let observed_at = SystemTime::now();
        let witness = fs::symlink_metadata(&log)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| witness_of(&m));
        match read_header(base, name) {
            Err(_) => out.push_str(&row("unreadable", json!({ "name": name }))),
            Ok(header) => {
                let anchor = match header.get("execution_dir") {
                    None | Some(Value::Null) => Some(Value::Null),
                    Some(Value::String(dir)) => Some(Value::String(dir.clone())),
                    Some(_) => None,
                };
                match anchor {
                    // An anchor that isn't a path reads as unreadable.
                    None => out.push_str(&row("unreadable", json!({ "name": name }))),
                    Some(anchor) => {
                        let kind = match header.get("kind").and_then(Value::as_str) {
                            Some("anchor") => "anchor",
                            Some("anchor-close") => "anchor-close",
                            _ => "ordinary",
                        };
                        let id = header.get("session_id").and_then(Value::as_str);
                        out.push_str(&fact_row(
                            name,
                            row(
                                "session",
                                json!({ "name": name, "id": id, "kind": kind, "anchor": anchor }),
                            ),
                        ));
                    }
                }
            }
        }
        if let Some(w) = witness.filter(|w| witness_is_settled(w, observed_at)) {
            out.push_str(&row(
                "witness",
                json!({
                    "name": name, "dev": w.dev, "ino": w.ino, "born": w.born,
                    "ctime": w.ctime, "size": w.size,
                }),
            ));
            report.witnessed += 1;
        }

        let facts = SessionFacts::read(base, name);
        for c in &facts.continues {
            let peer_id = match &c.body {
                Ok(id) => id.clone(),
                Err(_) => None,
            };
            lineage.push_str(&row(
                "continues",
                json!({ "holder": name, "peer": c.peer, "peer_id": peer_id }),
            ));
            report.lineage_rows += 1;
        }
        if let Some(from) = &facts.imported_from {
            lineage.push_str(&row(
                "import",
                json!({
                    "copy": name, "from": from.from_session, "from_id": from.from_session_id,
                }),
            ));
            report.lineage_rows += 1;
        }
    }
    out.push_str(&lineage);

    let tmp = base.join(format!("{INDEX_FILE}.tmp-{}", std::process::id()));
    let written = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        file.write_all(out.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, base.join(INDEX_FILE))
            .with_context(|| format!("failed to replace {}", base.join(INDEX_FILE).display()))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_torn_final_line_is_skipped_and_a_torn_middle_line_is_not() {
        let tmp = tempfile::TempDir::new().unwrap();
        let built = row("built", json!({ "koto": "x", "at": "y" }));
        fs::write(
            tmp.path().join(INDEX_FILE),
            format!("{built}{{\"v\":1,\"t\":\"sess"),
        )
        .unwrap();
        assert!(read_index(tmp.path()).is_ok());
        fs::write(
            tmp.path().join(INDEX_FILE),
            format!("{built}{{\"v\":1,\"t\":\"sess\n{built}"),
        )
        .unwrap();
        assert!(read_index(tmp.path()).is_err());
    }

    #[test]
    fn an_unknown_version_or_row_type_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join(INDEX_FILE), "{\"v\":2,\"t\":\"built\"}\n").unwrap();
        assert!(read_index(tmp.path()).is_err());
        fs::write(tmp.path().join(INDEX_FILE), "{\"v\":1,\"t\":\"mystery\"}\n").unwrap();
        assert!(read_index(tmp.path()).is_err());
    }

    #[test]
    fn a_fact_row_after_the_witness_unvouches_it() {
        let mut index = Index::default();
        let session = |anchor: &str| json!({"v":1,"t":"session","name":"s","id":"i","kind":"ordinary","anchor":anchor});
        let witness = json!({"v":1,"t":"witness","name":"s","dev":1,"ino":2,"born":null,"ctime":"3","size":4});
        fold_row(&mut index, &session("/a")).unwrap();
        fold_row(&mut index, &witness).unwrap();
        assert!(!index.sessions["s"].fact_after_witness);
        fold_row(&mut index, &session("/b")).unwrap();
        assert!(index.sessions["s"].fact_after_witness);
    }

    #[test]
    fn anchors_are_compared_as_the_exact_scan_compares_them() {
        let target = Path::new("/w/instance");
        assert!(anchor_under("/w/instance", target));
        assert!(anchor_under("/w/instance/sub", target));
        assert!(!anchor_under("/w/instance-two", target));
        assert!(!anchor_under("/w", target));
        assert!(!anchor_under("", target));
    }
}
