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
//! {"v":1,"t":"witness","name":"<name>","dev":<n>,"ino":<n>,"born":"<ns or null>","ctime":"<ns>","size":<n>,"waits":true}
//! {"v":1,"t":"waits","raiser":"<name>","raiser_id":"<id>","decision":"<id>","recipient":"<name>"}
//! ```
//!
//! A witness is an lstat of a session's state log taken before its header
//! was read. It vouches for the session's fact rows (`session`,
//! `unreadable`, `long`) that come before it. Every write to a state log
//! moves its ctime, size or inode, so a log that differs from its newest
//! witness, a session with no witness, and a session with a fact row after
//! its newest witness are all read, never trusted.
//!
//! The rule behind every choice here: anything the index can't vouch for is
//! read, and anything that can't be read keeps the path. A session is read
//! unless its witness still matches its log, and a vouched session's
//! lineage reaches the answer only through the `continues` and `import`
//! rows. Those rows are best effort, so a writer whose row didn't land
//! touches the holder's state log (see [`LineageGuard`]), which moves its
//! ctime and makes the session a candidate that is read.
//!
//! A `waits` row says session `raiser` raised a question to session
//! `recipient`, whose directory the question keeps while it is open. The
//! raise appends it when there is an index. A rebuild, and a refresh that
//! vouches for the raiser again, work the rows out from the raiser's own
//! decision records, and give no witness to a session whose records can't
//! all be read, so it is read on every call.
//!
//! A witness carries `"waits": true` when the session's questions were read
//! before it was written. One without it is an older koto's, which vouched
//! for the session without reading them, so it counts as no witness. The
//! mark is a field and not a row of its own because an older koto skips a
//! field it doesn't know and refuses a row it doesn't: it keeps using the
//! index, and copies the `waits` rows forward when it rebuilds.
//!
//! An index that is missing, damaged or in a format this build doesn't
//! know, a store on a filesystem whose ctime isn't trusted, and a listing
//! entry that isn't a plain session directory all send the call to the
//! exact scan.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde_json::{json, Value};

use crate::decisions::body::{DecisionBody, Recipient};
use crate::decisions::questions;
use crate::decisions::read::Entry as DecisionEntry;
use crate::session::hierarchy::{directory_unreadable, is_session_entry, SessionFacts};
use crate::session::local::LocalBackend;
use crate::session::needed::read_header;
use crate::session::state_file_name;
use crate::session::validate::validate_session_id;
use crate::session::Backend;

/// The index file, in the sessions directory.
pub const INDEX_FILE: &str = ".path-index.jsonl";

/// The lock file a rebuild takes exclusively. The lineage writers and the
/// refresh take it shared, and its mtime is the refresh clock.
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

/// How long the housekeeping pass of `koto next` waits for the index lock:
/// a tick never stalls on the index, it tries again at the next window.
const HOUSEKEEPING_LOCK_WAIT: Duration = Duration::from_millis(250);

/// How long a writer waits for the shared lock before it goes on without
/// appending its row (the writer then touches the holder's log instead).
const WRITER_LOCK_WAIT: Duration = Duration::from_secs(2);

/// How many threads a rebuild reads the sessions on.
const REBUILD_THREADS: usize = 8;

/// The refresh runs at most this often: the lock file's mtime is the clock.
const REFRESH_INTERVAL: Duration = Duration::from_secs(600);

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
    /// The candidates, the sessions their lineage reaches and the sessions
    /// holding a decision on a question asked of or by a candidate, in the
    /// order they sort. A graph over these judges every candidate as the whole
    /// store would.
    pub closure: Vec<String>,
    /// The `waits` rows whose raiser the store still lists: questions that
    /// may wait on a session under the path. A raiser whose row wasn't
    /// written is unvouched instead, so it is among the candidates.
    pub waits: Vec<Wait>,
}

/// A fact row, as the index recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fact {
    Session {
        id: Option<String>,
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

/// The newest `built` row: which koto rebuilt the index, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub koto: Option<String>,
    pub at: Option<String>,
}

#[derive(Debug, Default)]
struct Index {
    /// The file it was read from.
    file: Option<(u64, u64)>,
    /// The last rebuild.
    built: Option<Built>,
    sessions: BTreeMap<String, Entry>,
    /// `(holder, peer, peer_id)`
    continues: Vec<(String, String, Option<String>)>,
    /// `(copy, from, from_id)`
    imports: Vec<(String, String, String)>,
    /// `waits` rows, in the order they were written.
    waits: Vec<Wait>,
    /// A witness row lacks the mark that the questions were read.
    unmarked_witness: bool,
}

/// A `waits` row: session `raiser` raised question `decision` naming
/// session `recipient`, so while the question is open it waits on the
/// recipient. Written best-effort after the raise, and by a rebuild or a
/// refresh from the raiser's own records ([`raised_by`]); `needed` reads
/// the raiser's own store to see whether the question is still open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub raiser: String,
    pub raiser_id: String,
    pub decision: String,
    pub recipient: String,
}

impl Wait {
    fn to_row(&self) -> String {
        row(
            "waits",
            json!({
                "raiser": self.raiser, "raiser_id": self.raiser_id,
                "decision": self.decision, "recipient": self.recipient,
            }),
        )
    }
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
        Some("built") => {
            index.built = Some(Built {
                koto: str_field(row, "koto").map(str::to_string),
                at: str_field(row, "at").map(str::to_string),
            });
        }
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
        Some("waits") => {
            index.waits.push(Wait {
                raiser: str_field(row, "raiser").ok_or_else(bad)?.to_string(),
                raiser_id: str_field(row, "raiser_id").unwrap_or_default().to_string(),
                decision: str_field(row, "decision").ok_or_else(bad)?.to_string(),
                recipient: str_field(row, "recipient").ok_or_else(bad)?.to_string(),
            });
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
            // An older koto's witness replaces a newer one's all the same:
            // it says the log moved since.
            let marked = row.get("waits").and_then(Value::as_bool) == Some(true);
            entry.witness = marked.then_some(witness);
            entry.fact_after_witness = false;
            index.unmarked_witness |= !marked;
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
    let mut bytes = Vec::new();
    let file = match fs::File::open(&path)
        .and_then(|mut f| f.read_to_end(&mut bytes).and_then(|_| f.metadata()))
    {
        Ok(meta) => file_identity(&meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("there is no path index".to_string())
        }
        Err(e) => return Err(format!("the path index can't be read: {e}")),
    };
    let mut index = Index {
        file,
        ..Index::default()
    };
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

/// The device and inode of a file, which a rebuild's rename changes.
#[cfg(unix)]
fn file_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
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

/// How the index stands on one session against its state log now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The newest witness equals the log and no fact row follows it.
    Vouched,
    /// The index has no witness for it, or the log is gone or not a file.
    NoWitness,
    /// The newest witness differs from the log.
    Differs,
    /// A fact row came after the newest witness.
    FactAfterWitness,
}

/// The one test of whether the index vouches for a session: `entry` is what
/// the index holds, `now` an lstat of the log taken now.
fn standing(entry: Option<&Entry>, now: Option<&Witness>, base_dev: u64) -> Standing {
    let (Some(entry), Some(now)) = (entry, now) else {
        return Standing::NoWitness;
    };
    let Some(witness) = entry.witness.as_ref() else {
        return Standing::NoWitness;
    };
    if witness != now || now.dev != base_dev {
        Standing::Differs
    } else if entry.fact_after_witness {
        Standing::FactAfterWitness
    } else {
        Standing::Vouched
    }
}

/// The sessions directory's listing for the index route: the names that
/// could be sessions, sorted, and whether an entry among them isn't a plain
/// directory (a symlinked session directory is today's answer 2, so the
/// exact scan answers it).
fn list_candidates(base: &Path) -> Result<(Vec<String>, bool), String> {
    let mut listed: Vec<String> = Vec::new();
    let mut not_plain = false;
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
            _ => not_plain = true,
        }
    }
    listed.sort();
    Ok((listed, not_plain))
}

/// An lstat of session `name`'s state log: its witness and metadata, or
/// `None` when it isn't a regular file or can't be read. `None` never says
/// the session is absent: it leaves the session unvouched, and
/// [`is_session_entry`] decides whether there is one.
fn log_now(base: &Path, name: &str) -> Option<(Witness, fs::Metadata)> {
    let meta = fs::symlink_metadata(base.join(name).join(state_file_name(name))).ok()?;
    meta.file_type()
        .is_file()
        .then(|| (witness_of(&meta), meta))
}

/// What the index route reads before it picks candidates: the parsed index,
/// the listing, and how the index stands on each listed session.
struct Survey {
    index: Index,
    listed: Vec<String>,
    standing: BTreeMap<String, Standing>,
}

/// The checks that decide whether `needed` takes the index route at all,
/// and how the index stands on each session. `Err` is the reason the index
/// can't be trusted, which sends the call to the exact scan. `needed` and
/// `path-index status` both call this, so the verdict is one piece of code.
fn survey(base: &Path) -> Result<Survey, String> {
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

    let (listed, not_plain) = list_candidates(base)?;
    if not_plain {
        return Err("a session entry is a symlink or not a directory".to_string());
    }

    let mut standings = BTreeMap::new();
    for name in &listed {
        let witness_now = match log_now(base, name) {
            Some((witness, meta)) => {
                let dev = device_of(&meta);
                let trusted = match devices.get(&dev) {
                    Some(t) => *t,
                    None => {
                        let t = fs_trusted(&base.join(name).join(state_file_name(name)));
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
                Some(witness)
            }
            None => None,
        };
        standings.insert(
            name.clone(),
            standing(index.sessions.get(name), witness_now.as_ref(), base_dev),
        );
    }
    Ok(Survey {
        index,
        listed,
        standing: standings,
    })
}

/// Pick the sessions `needed` must judge for `target`, from the index.
/// `Err` is the reason the index can't be trusted, which sends the call to
/// the exact scan.
pub fn candidates(base: &Path, target: &Path) -> Result<Candidates, String> {
    let Survey {
        index,
        listed,
        standing,
    } = survey(base)?;

    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for name in &listed {
        if standing[name] != Standing::Vouched {
            candidates.insert(name.clone());
            continue;
        }
        let entry = &index.sessions[name];
        let under = entry.facts.iter().any(|fact| match fact {
            Fact::Unreadable | Fact::Long => true,
            // Any kind: the item rule reads anchors and every other session
            // anchored under the path, and the run rule skips them itself.
            Fact::Session { anchor, .. } => {
                anchor.as_deref().is_none_or(|a| anchor_under(a, target))
            }
        });
        // A session with a witness but no fact row is unvouched in effect.
        if under || entry.facts.is_empty() {
            candidates.insert(name.clone());
        }
    }
    // The same entry test the exact scan makes before it counts a session.
    candidates.retain(|name| is_session_entry(base, name));

    let listed_set: BTreeSet<&str> = listed.iter().map(String::as_str).collect();
    let mut closure: BTreeSet<String> = close_over_lineage(base, &index, &listed, &candidates)
        .into_iter()
        .collect();
    let waits: Vec<Wait> = index
        .waits
        .into_iter()
        .filter(|w| listed_set.contains(w.raiser.as_str()))
        .collect();
    if closure.len() < listed.len() {
        // Whose questions the call may judge: those asked of a candidate, by
        // the rows, and the candidates' own and their run predecessors', by
        // their records, since a session without a witness can have
        // questions and no rows.
        let mut asked: BTreeSet<String> = waits
            .iter()
            .filter(|w| candidates.contains(&w.recipient))
            .map(|w| w.raiser_id.clone())
            .collect();
        let backend = local_backend(base);
        let mut own = candidates.clone();
        for name in &candidates {
            own.extend(crate::decisions::chain::run_predecessors(&backend, name));
        }
        for name in &own {
            let raised = raised_by(&backend, name);
            asked.extend(raised.questions.into_iter().map(|body| body.session.id));
        }
        closure.extend(sessions_answering(base, &listed, &asked));
    }
    Ok(Candidates {
        candidates: candidates.into_iter().collect(),
        closure: closure.into_iter().collect(),
        waits,
    })
}

/// The listed sessions holding a decision aimed at one of `raiser_ids`: an
/// answer is kept by whoever gave it, which after a question was passed on
/// needn't be a session the raiser or the recipient leads to. Only names
/// under `koto/aimed` are read, once per session.
fn sessions_answering(
    base: &Path,
    listed: &[String],
    raiser_ids: &BTreeSet<String>,
) -> Vec<String> {
    if raiser_ids.is_empty() {
        return Vec::new();
    }
    let holds_one = |name: &String| {
        fs::read_dir(
            base.join(name)
                .join("ctx")
                .join(crate::decisions::AIMED_AREA),
        )
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| raiser_ids.contains(n))
        })
    };
    listed
        .iter()
        .filter(|name| holds_one(name) && is_session_entry(base, name))
        .cloned()
        .collect()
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
fn lock_exclusive(base: &Path, wait: Duration) -> Result<fs::File> {
    let file = open_lock(base)?;
    match crate::session::tick_lock::flock_within(&file, wait, Instant::now())? {
        Some(_) => Ok(file),
        None => {
            anyhow::bail!("the path index is locked by another koto process; try again in a moment")
        }
    }
}

#[cfg(not(unix))]
fn lock_exclusive(_base: &Path, _wait: Duration) -> Result<fs::File> {
    anyhow::bail!("the path index needs flock, which this platform lacks")
}

/// Open (creating) the lock file without following a symlink.
#[cfg(unix)]
fn open_lock(base: &Path) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = base.join(LOCK_FILE);
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))
}

/// `flock(LOCK_SH)` on `file`, asking every 50 ms until `wait` has passed.
/// `Ok(true)` once held, `Ok(false)` when it was still held exclusively.
/// Also converts a lock `file` already holds exclusively to a shared one.
#[cfg(unix)]
fn flock_shared_within(file: &fs::File, wait: Duration) -> Result<bool> {
    use std::os::unix::io::AsRawFd;
    let started = Instant::now();
    loop {
        // SAFETY: flock on a descriptor `file` owns, for the duration of the
        // call; it neither closes nor keeps the descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            anyhow::bail!("failed to lock: {err}");
        }
        let elapsed = started.elapsed();
        if elapsed >= wait {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50).min(wait - elapsed));
    }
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

/// What one session contributes to the index: its fact row, its questions,
/// and its witness row when the log is old enough to vouch for and every
/// question could be read.
struct Vouched {
    fact: String,
    waits: Vec<Wait>,
    witness: Option<String>,
}

/// The questions a session raised, open or not, and whether all of its
/// decision records were read.
struct Raised {
    questions: Vec<DecisionBody>,
    /// False when an area can't be listed or an entry can't be read, since
    /// that entry could be a question.
    all_read: bool,
}

/// The questions session `name` raised, from its own decision records on
/// this host.
fn raised_by(backend: &Backend, name: &str) -> Raised {
    let listing = crate::decisions::store::list_with(backend, name, false);
    let mut raised = Raised {
        questions: Vec::new(),
        all_read: listing.problem.is_none(),
    };
    for entry in crate::decisions::read::read_listed(backend, name, listing, false) {
        match entry {
            DecisionEntry::Decision(body) if questions::is_question(&body) => {
                raised.questions.push(*body);
            }
            DecisionEntry::Decision(_) => {}
            DecisionEntry::Unreadable { .. } => raised.all_read = false,
        }
    }
    raised
}

/// The store at `base` on this host alone, for [`raised_by`].
fn local_backend(base: &Path) -> Backend {
    Backend::Local(LocalBackend::with_base_dir(base.to_path_buf()))
}

/// Read session `name` for the index. The lstat comes first: a write between
/// it and the header read leaves a witness that no longer matches, never a
/// wrong answer. The questions are read after it too: a raise that lands
/// later appends its own row or moves the log (see [`record_waits`]).
fn vouch(base: &Path, backend: &Backend, name: &str) -> Vouched {
    let log = base.join(name).join(state_file_name(name));
    let observed_at = SystemTime::now();
    let witness = fs::symlink_metadata(&log)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| witness_of(&m));
    let fact = match read_header(base, name) {
        Err(_) => row("unreadable", json!({ "name": name })),
        Ok(header) => {
            let anchor = match header.get("execution_dir") {
                None | Some(Value::Null) => Some(Value::Null),
                Some(Value::String(dir)) => Some(Value::String(dir.clone())),
                Some(_) => None,
            };
            match anchor {
                // An anchor that isn't a path reads as unreadable.
                None => row("unreadable", json!({ "name": name })),
                Some(anchor) => {
                    let kind = match header.get("kind").and_then(Value::as_str) {
                        Some("anchor") => "anchor",
                        Some("anchor-close") => "anchor-close",
                        _ => "ordinary",
                    };
                    let id = header.get("session_id").and_then(Value::as_str);
                    fact_row(
                        name,
                        row(
                            "session",
                            json!({ "name": name, "id": id, "kind": kind, "anchor": anchor }),
                        ),
                    )
                }
            }
        }
    };
    let raised = raised_by(backend, name);
    let waits = raised
        .questions
        .iter()
        .filter_map(|body| match questions::recipient_of(body) {
            Some(Recipient::Session(to) | Recipient::Anchor(to)) => Some(Wait {
                raiser: name.to_string(),
                raiser_id: body.session.id.clone(),
                decision: body.id.clone(),
                recipient: to,
            }),
            _ => None,
        })
        .collect();
    let witness = witness
        .filter(|w| raised.all_read && witness_is_settled(w, observed_at))
        .map(|w| {
            row(
                "witness",
                json!({
                    "name": name, "dev": w.dev, "ino": w.ino, "born": w.born,
                    "ctime": w.ctime, "size": w.size, "waits": true,
                }),
            )
        });
    Vouched {
        fact,
        waits,
        witness,
    }
}

/// The `continues` and `import` rows session `name`'s own files give. The
/// rebuild writes them for every session, and the refresh for every session
/// it witnesses again, so a holder whose row a writer couldn't record gets
/// it back before the index trusts the holder again.
fn lineage_rows_of(base: &Path, name: &str) -> Vec<String> {
    let facts = SessionFacts::read(base, name);
    let mut rows = Vec::new();
    for c in &facts.continues {
        let peer_id = match &c.body {
            Ok(id) => id.clone(),
            Err(_) => None,
        };
        rows.push(row(
            "continues",
            json!({ "holder": name, "peer": c.peer, "peer_id": peer_id }),
        ));
    }
    if let Some(from) = &facts.imported_from {
        rows.push(row(
            "import",
            json!({
                "copy": name, "from": from.from_session, "from_id": from.from_session_id,
            }),
        ));
    }
    rows
}

/// What a rebuild writes for each of `names`, in their order: its [`Vouched`]
/// rows and its lineage rows. Reading every decision record in a large store
/// is most of a rebuild's time, and `koto next` can be waiting on it, so the
/// names are split over at most [`REBUILD_THREADS`] threads.
fn read_sessions(base: &Path, names: &[String]) -> Vec<(Vouched, Vec<String>)> {
    let backend = &local_backend(base);
    let share = names.len().div_ceil(REBUILD_THREADS).max(1);
    std::thread::scope(|scope| {
        let readers: Vec<_> = names
            .chunks(share)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|name| (vouch(base, backend, name), lineage_rows_of(base, name)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        readers
            .into_iter()
            .flat_map(|r| r.join().expect("a session reader doesn't panic"))
            .collect()
    })
}

/// Rebuild the index of the sessions directory `base` from scratch and
/// rename it into place. Every session's state log is lstatted before its
/// header is read, and the witness follows its fact rows, as the read path
/// requires. Nothing is written until every session was read, so a rebuild
/// that stops early leaves the index as it was.
pub fn rebuild(base: &Path) -> Result<RebuildReport> {
    rebuild_within(base, LOCK_WAIT)
}

/// [`rebuild`], waiting at most `wait` for the index lock.
fn rebuild_within(base: &Path, wait: Duration) -> Result<RebuildReport> {
    fs::create_dir_all(base).with_context(|| format!("failed to create {}", base.display()))?;
    let lock = lock_exclusive(base, wait)?;
    let names = crate::session::hierarchy::session_names(base)?;

    let read = read_sessions(base, &names);

    let mut report = RebuildReport {
        sessions: names.len(),
        witnessed: 0,
        lineage_rows: 0,
    };
    // The rows a witness relies on come before every witness, so an index
    // that lost its end has lost witnesses, and reads those sessions.
    let mut out = row(
        "built",
        json!({ "koto": env!("CARGO_PKG_VERSION"), "at": crate::engine::types::now_iso8601() }),
    );
    for (vouched, lineage) in &read {
        for r in lineage {
            out.push_str(r);
            report.lineage_rows += 1;
        }
        for wait in &vouched.waits {
            out.push_str(&wait.to_row());
        }
    }
    for (vouched, _) in &read {
        out.push_str(&vouched.fact);
        if let Some(witness) = &vouched.witness {
            out.push_str(witness);
            report.witnessed += 1;
        }
    }

    let tmp = base.join(format!("{INDEX_FILE}.tmp-{}", std::process::id()));
    let written = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        file.write_all(out.as_bytes())?;
        file.sync_all()?;
        pause_for_test();
        fs::rename(&tmp, base.join(INDEX_FILE))
            .with_context(|| format!("failed to replace {}", base.join(INDEX_FILE).display()))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    // The rebuild is a refresh: the next one is a full interval away.
    let _ = lock.set_modified(SystemTime::now());
    Ok(report)
}

/// Hold a rebuild between its reads and its rename for the milliseconds
/// `KOTO_TEST_PATH_INDEX_REBUILD_PAUSE_MS` names, so a test can write to the
/// store in between. A release build compiles it out.
fn pause_for_test() {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("KOTO_TEST_PATH_INDEX_REBUILD_PAUSE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// The row types an index holds. A new type in `fold_row` goes here too, or
/// `status` leaves it out of its counts.
const ROW_TYPES: [&str; 8] = [
    "built",
    "session",
    "unreadable",
    "long",
    "continues",
    "import",
    "witness",
    "waits",
];

/// The sessions `needed` would read as candidates whatever the path, by why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Unvouched {
    /// The index has no witness for the session.
    pub no_witness: usize,
    /// The newest witness differs from the state log.
    pub witness_differs: usize,
    /// A fact row came after the newest witness.
    pub fact_after_witness: usize,
}

/// What `koto session path-index status` reports. Reading it writes nothing.
#[derive(Debug)]
pub struct Status {
    /// `None` when `needed` would take the index route; otherwise the cause
    /// `needed`'s stderr notice gives.
    pub cause: Option<String>,
    /// Rows in the index by type, counting every line that parses.
    pub rows: BTreeMap<&'static str, usize>,
    /// Sessions the store lists.
    pub sessions: usize,
    /// Why sessions are candidates; `None` when the index can't be read, so
    /// there is nothing to compare the logs with.
    pub unvouched: Option<Unvouched>,
    /// The last `built` row.
    pub built: Option<Built>,
    /// Age of the lock file's mtime, the refresh clock; `None` when there is
    /// no lock file or its mtime is in the future.
    pub clock_age: Option<Duration>,
    /// The clock says the next `koto next` refreshes the index.
    pub clock_expired: bool,
    /// More than twice as many fact rows as sessions: the next refresh
    /// rebuilds instead of appending.
    pub oversized: bool,
}

/// What of session `name`, whose header couldn't be read, to name as
/// unreadable: its directory, when that is what hides the header.
pub fn unread_part(base: &Path, name: &str) -> &'static str {
    if directory_unreadable(base, name) {
        "directory"
    } else {
        "header"
    }
}

/// Why a session couldn't be read, for `needed`'s notice and the listings'
/// warnings: its header, or the directory that hides it.
pub fn unread_cause(base: &Path, name: &str) -> String {
    format!(
        "the {} of session {name} can't be read",
        unread_part(base, name)
    )
}

/// Read the index's state for the sessions directory `base`, without
/// writing anything: no lock is taken, and the lock file is only lstatted.
/// `Err` only when the sessions directory can't be listed. The verdict comes
/// from [`survey`], the code `needed` runs, plus `headers_readable`, which
/// the caller supplies as `needed`'s own header read and which is asked
/// about every session the index can't vouch for. A session the index
/// vouches for but whose anchor falls under the path asked about is read
/// per call, so it is not part of this verdict.
///
/// The pieces are read one after another, not under a lock, so a rebuild
/// running at the same moment can leave the verdict and the counts from
/// different generations of the index; for a diagnostic that is tolerable.
pub fn status(
    base: &Path,
    headers_readable: impl Fn(&Path, &[String]) -> Result<(), String>,
) -> Result<Status> {
    let (listed, _) = list_candidates(base).map_err(anyhow::Error::msg)?;
    let sessions_listed = listed.len();

    let cause = survey(base)
        .and_then(|survey| {
            let unvouched: Vec<String> = survey
                .standing
                .iter()
                .filter(|(_, standing)| **standing != Standing::Vouched)
                .map(|(name, _)| name.clone())
                .collect();
            headers_readable(base, &unvouched)
        })
        .err();

    let parsed = read_index(base);
    let index_present = fs::symlink_metadata(base.join(INDEX_FILE)).is_ok();
    let mut rows: BTreeMap<&'static str, usize> = ROW_TYPES.iter().map(|t| (*t, 0)).collect();
    if let Ok(bytes) = fs::read(base.join(INDEX_FILE)) {
        for line in bytes.split(|b| *b == b'\n') {
            let Ok(Value::Object(row)) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if let Some(kind) = row.get("t").and_then(Value::as_str) {
                if let Some(count) = rows.get_mut(kind) {
                    *count += 1;
                }
            }
        }
    }

    let base_dev = fs::metadata(base).map(|m| device_of(&m)).unwrap_or(0);
    let unvouched = match (&parsed, index_present) {
        (Ok(index), _) => Some(unvouched_of(base, base_dev, &listed, Some(index))),
        (Err(_), false) => Some(unvouched_of(base, base_dev, &listed, None)),
        (Err(_), true) => None,
    };

    let now = SystemTime::now();
    let clock_age = fs::symlink_metadata(base.join(LOCK_FILE))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok());
    Ok(Status {
        cause,
        rows,
        sessions: sessions_listed,
        unvouched,
        built: parsed.as_ref().ok().and_then(|i| i.built.clone()),
        clock_age,
        clock_expired: !clock_is_young(base, now),
        oversized: parsed.as_ref().is_ok_and(|index| {
            // The same session count `maintain_inner` weighs the index against.
            crate::session::hierarchy::session_names(base)
                .is_ok_and(|names| is_oversized(index, names.len()))
        }),
    })
}

/// Count the listed sessions by why the index can't vouch for them, with
/// the same [`standing`] test `needed` uses.
fn unvouched_of(base: &Path, base_dev: u64, listed: &[String], index: Option<&Index>) -> Unvouched {
    let mut out = Unvouched::default();
    for name in listed {
        let now = log_now(base, name);
        let entry = index.and_then(|i| i.sessions.get(name));
        match standing(entry, now.as_ref().map(|(w, _)| w), base_dev) {
            Standing::Vouched => {}
            Standing::NoWitness => out.no_witness += 1,
            Standing::Differs => out.witness_differs += 1,
            Standing::FactAfterWitness => out.fact_after_witness += 1,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Housekeeping: the refresh
// ---------------------------------------------------------------------------

/// What `koto next` does for the index, best effort: build it when it is
/// missing, and otherwise at most every [`REFRESH_INTERVAL`] rebuild it when
/// it is damaged, oversized or built by a koto that didn't read the
/// questions, and refresh it when it is only behind. Never
/// fails and prints nothing: a tick answers as it would without the index.
pub fn maintain(base: &Path) {
    if cfg!(not(unix)) {
        return;
    }
    let _ = maintain_inner(base);
}

/// Whether an older koto built the index: it holds that koto's witnesses
/// and none that count.
fn is_an_older_kotos(index: &Index) -> bool {
    index.unmarked_witness && index.sessions.values().all(|e| e.witness.is_none())
}

fn maintain_inner(base: &Path) -> Result<()> {
    if !base.is_dir() {
        return Ok(());
    }
    // The common case costs two stats: the index is there and the clock
    // is young.
    match fs::symlink_metadata(base.join(INDEX_FILE)) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The clock is claimed before the build, so a build that keeps
            // failing is tried again at the next window, not on every tick.
            // A first build finds no lock file, so it is never held back.
            if clock_is_young(base, SystemTime::now()) {
                return Ok(());
            }
            let Some(claimed) = claim(base, SystemTime::now())? else {
                return Ok(());
            };
            drop(claimed);
            rebuild_within(base, HOUSEKEEPING_LOCK_WAIT)?;
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    }
    if clock_is_young(base, SystemTime::now()) {
        return Ok(());
    }
    let Some(claimed) = claim(base, SystemTime::now())? else {
        return Ok(());
    };
    let index = read_index(base);
    let names = crate::session::hierarchy::session_names(base)?;
    match index {
        Ok(index) if !is_an_older_kotos(&index) && !is_oversized(&index, names.len()) => {
            // Downgrade to shared, then append what the sweep finds. The
            // conversion isn't atomic, so another process could take the
            // lock in between. Rows it appended do no harm, since the
            // refresh only appends too, each row describing a log it
            // lstatted first. An index it replaced is left alone:
            // `refresh_rows` checks for that.
            if flock_shared_within(&claimed, Duration::ZERO)? {
                refresh_rows(base, &index, &names)?;
            }
            Ok(())
        }
        // Damaged, oversized or an older koto's: a rebuild takes the lock itself,
        // and reads the sessions on several threads where a refresh uses one.
        _ => {
            drop(claimed);
            rebuild_within(base, HOUSEKEEPING_LOCK_WAIT)?;
            Ok(())
        }
    }
}

/// Whether the index holds more than twice as many fact rows as there are
/// sessions, which sends the next refresh to a rebuild.
fn is_oversized(index: &Index, sessions: usize) -> bool {
    let facts: usize = index.sessions.values().map(|e| e.facts.len()).sum();
    facts > 2 * sessions
}

/// Whether the lock file's mtime says a refresh ran within the interval. A
/// lock file that is missing or has an mtime in the future is not young, so
/// a bad clock can't switch the refresh off.
fn clock_is_young(base: &Path, now: SystemTime) -> bool {
    fs::symlink_metadata(base.join(LOCK_FILE))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age < REFRESH_INTERVAL)
}

/// Claim the refresh slot: take the lock exclusively without waiting, and,
/// when the clock is expired under it, set the clock to `now` and return the
/// held lock. `None` when another process holds the lock or already claimed
/// the interval, so two ticks racing on one expired clock refresh once.
#[cfg(unix)]
fn claim(base: &Path, now: SystemTime) -> Result<Option<fs::File>> {
    let existed = fs::symlink_metadata(base.join(LOCK_FILE)).is_ok();
    let file = open_lock(base)?;
    if crate::session::tick_lock::flock_within(&file, Duration::ZERO, Instant::now())?.is_none() {
        return Ok(None);
    }
    if existed && clock_is_young(base, now) {
        return Ok(None);
    }
    file.set_modified(now)
        .context("failed to set the path index clock")?;
    Ok(Some(file))
}

#[cfg(not(unix))]
fn claim(_base: &Path, _now: SystemTime) -> Result<Option<fs::File>> {
    Ok(None)
}

/// Append rows for every session the index can't vouch for: no witness, a
/// witness that differs from the log, or a fact row after the newest
/// witness. A session it witnesses again gets its lineage rows too, read
/// from its own files, and a `waits` row for each of its questions the index
/// doesn't hold. Each session's lstat comes before its header read, its fact row
/// before its witness, and the witness only once the log's ctime is old
/// enough. The caller holds the lock shared. Appends nothing when the file is
/// no longer the one `index` was read from: the new one may lack a question's
/// row that `index` holds, and a witness would then vouch for its absence.
fn refresh_rows(base: &Path, index: &Index, names: &[String]) -> Result<()> {
    let path = base.join(INDEX_FILE);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    if file_identity(&file.metadata()?) != index.file {
        return Ok(());
    }
    let backend = local_backend(base);
    let mut wrote = false;
    for name in names {
        let log = base.join(name).join(state_file_name(name));
        // A log that isn't a plain file can't be vouched for; reading it
        // again each interval would only grow the index.
        let Some(meta) = fs::symlink_metadata(&log)
            .ok()
            .filter(|m| m.file_type().is_file())
        else {
            continue;
        };
        let current = witness_of(&meta);
        let vouched = index
            .sessions
            .get(name)
            .is_some_and(|e| e.witness.as_ref() == Some(&current) && !e.fact_after_witness);
        if vouched {
            continue;
        }
        let rows = vouch(base, &backend, name);
        file.write_all(rows.fact.as_bytes())?;
        if let Some(witness) = rows.witness {
            // The session's lineage and questions go in before the witness that trusts
            // it, read after the witness's lstat: a link written since then
            // moves the log, so that witness won't match.
            for lineage in lineage_rows_of(base, name) {
                file.write_all(lineage.as_bytes())?;
            }
            // Only the questions it lacks: a session with many, vouched for
            // again at every refresh, would otherwise grow the index by all
            // of them each time.
            for wait in rows.waits.iter().filter(|w| !index.waits.contains(w)) {
                file.write_all(wait.to_row().as_bytes())?;
            }
            file.write_all(witness.as_bytes())?;
        }
        wrote = true;
    }
    if wrote {
        file.sync_all()?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Writers: lineage rows
// ---------------------------------------------------------------------------

/// A lineage fact a writer records before the write it describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineageRow {
    /// `holder` continues `peer`, whose id the link body recorded.
    Continues {
        holder: String,
        peer: String,
        peer_id: Option<String>,
    },
    /// `copy` is an import of `from`.
    Import {
        copy: String,
        from: String,
        from_id: String,
    },
}

/// The index lock, held shared, plus the debt of a row that wasn't written.
/// Dropping it releases the lock and, when a row the writer owed didn't
/// land, touches each holder's state log (sets its mtime to its current
/// value), which moves the log's ctime. The index's witness for that
/// session then differs, so `needed` reads it instead of trusting it. The
/// caller drops the guard after the write the row describes, so the touch
/// is the last thing that happens to the log. A guard that holds nothing is
/// the outcome when there is no index.
#[must_use = "the guard holds the index lock until the write it covers is done"]
#[derive(Debug)]
pub struct LineageGuard {
    _lock: Option<fs::File>,
    /// State logs to touch on drop: the holders whose row wasn't recorded.
    unrecorded: Vec<std::path::PathBuf>,
}

/// Make the index read session `name` again: touch its state log, which
/// moves the log's ctime past its witness. For a write that brings a
/// lineage key into a session without a row, such as a single key pulled
/// from the bucket. A store with no index and no lock file needs nothing.
/// Best effort, as the guard's touch is.
pub fn unvouch(base: &Path, name: &str) {
    let indexed = fs::symlink_metadata(base.join(INDEX_FILE)).is_ok()
        || fs::symlink_metadata(base.join(LOCK_FILE)).is_ok();
    if indexed {
        drop(LineageGuard {
            _lock: None,
            unrecorded: vec![base.join(name).join(state_file_name(name))],
        });
    }
}

impl LineageGuard {
    /// A guard that holds nothing.
    pub fn none() -> Self {
        LineageGuard {
            _lock: None,
            unrecorded: Vec::new(),
        }
    }
}

impl Drop for LineageGuard {
    fn drop(&mut self) {
        for log in &self.unrecorded {
            let Ok(meta) = fs::symlink_metadata(log) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            if let Ok(file) = fs::OpenOptions::new().write(true).open(log) {
                let _ = file.set_modified(mtime);
            }
        }
    }
}

/// Take the index lock shared for a write into the sessions directory
/// `base`, and append `rows` to the index under it, before the caller makes
/// the write the rows describe. The caller keeps the guard until that write
/// is done, so a rebuild can't replace the index between the row and the
/// write.
///
/// Best effort, and never an error. A store with no index has nothing to
/// append to (the next rebuild reads the link from the store). When the
/// index exists but the lock wasn't taken in time or the append failed, no
/// row is written; a vouched holder would then be left out of the closure
/// `needed` follows, so the guard touches the holder's state log when it is
/// dropped and the holder is read as a candidate until the next refresh,
/// which writes its lineage rows from its own files before witnessing it
/// again.
pub fn record_lineage(base: &Path, rows: &[LineageRow]) -> LineageGuard {
    let mut guard = hold_shared(base);
    let recorded = guard._lock.is_some() && append_lineage(base, rows).is_ok();
    // A lock file with no index is a first build in progress, which may have
    // read the holder before this write: it needs the touch as much as a
    // present index does.
    let indexed = fs::symlink_metadata(base.join(INDEX_FILE)).is_ok()
        || fs::symlink_metadata(base.join(LOCK_FILE)).is_ok();
    if !recorded && !rows.is_empty() && indexed {
        guard.unrecorded = rows
            .iter()
            .map(|r| match r {
                LineageRow::Continues { holder, .. } => holder,
                LineageRow::Import { copy, .. } => copy,
            })
            .map(|name| base.join(name).join(state_file_name(name)))
            .collect();
    }
    guard
}

/// Append a `waits` row for `wait` after the raise it describes was written.
/// Best effort, and never an error: a store with no index needs nothing
/// (the exact scan reads every session, and the next rebuild finds the
/// question in the raiser's own records), and when the index exists but the
/// row wasn't written, the raiser's state log is touched so the index stops
/// vouching for it and `needed` reads it as a candidate, which finds the
/// question from the raiser's own store. A debug build skips the row under
/// `KOTO_TEST_PATH_INDEX_SKIP_WAITS_ROW`.
pub fn record_waits(base: &Path, wait: &Wait) {
    let indexed = fs::symlink_metadata(base.join(INDEX_FILE)).is_ok()
        || fs::symlink_metadata(base.join(LOCK_FILE)).is_ok();
    if !indexed {
        return;
    }
    let mut guard = hold_shared(base);
    let skipped =
        cfg!(debug_assertions) && std::env::var_os("KOTO_TEST_PATH_INDEX_SKIP_WAITS_ROW").is_some();
    let recorded = !skipped && guard._lock.is_some() && append_rows(base, &[wait.to_row()]).is_ok();
    if !recorded {
        guard.unrecorded = vec![base.join(&wait.raiser).join(state_file_name(&wait.raiser))];
    }
}

fn append_rows(base: &Path, lines: &[String]) -> Result<()> {
    // No `create`: an index that isn't there isn't started by a writer.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(base.join(INDEX_FILE))?;
    for line in lines {
        file.write_all(line.as_bytes())?;
    }
    file.sync_all()?;
    Ok(())
}

/// Take the index lock shared, appending nothing. See [`record_lineage`].
pub fn hold_shared(base: &Path) -> LineageGuard {
    LineageGuard {
        _lock: shared_lock(base),
        unrecorded: Vec::new(),
    }
}

#[cfg(unix)]
fn shared_lock(base: &Path) -> Option<fs::File> {
    // Neither file is created for a store that has no index.
    if fs::symlink_metadata(base.join(INDEX_FILE)).is_err()
        && fs::symlink_metadata(base.join(LOCK_FILE)).is_err()
    {
        return None;
    }
    let file = open_lock(base).ok()?;
    match flock_shared_within(&file, WRITER_LOCK_WAIT) {
        Ok(true) => Some(file),
        _ => None,
    }
}

#[cfg(not(unix))]
fn shared_lock(_base: &Path) -> Option<fs::File> {
    None
}

fn append_lineage(base: &Path, rows: &[LineageRow]) -> Result<()> {
    // A debug build can leave the row out, as a lock timeout or a failed
    // append does.
    #[cfg(debug_assertions)]
    if std::env::var_os("KOTO_TEST_PATH_INDEX_SKIP_LINEAGE_ROWS").is_some() {
        anyhow::bail!("lineage rows skipped by the test switch");
    }
    let path = base.join(INDEX_FILE);
    // No `create`: an index that isn't there isn't started by a writer.
    let mut file = fs::OpenOptions::new().append(true).open(&path)?;
    for r in rows {
        let line = match r {
            LineageRow::Continues {
                holder,
                peer,
                peer_id,
            } => row(
                "continues",
                json!({ "holder": holder, "peer": peer, "peer_id": peer_id }),
            ),
            LineageRow::Import {
                copy,
                from,
                from_id,
            } => row(
                "import",
                json!({ "copy": copy, "from": from, "from_id": from_id }),
            ),
        };
        file.write_all(line.as_bytes())?;
    }
    file.sync_all()?;
    Ok(())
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
    fn a_waits_row_round_trips_and_one_missing_a_field_is_refused() {
        assert!(ROW_TYPES.contains(&"waits"));
        let wait = Wait {
            raiser: "asker".into(),
            raiser_id: "sid".into(),
            decision: "000000000001".into(),
            recipient: "cpw".into(),
        };
        let mut index = Index::default();
        let parsed: Value = serde_json::from_str(wait.to_row().trim()).unwrap();
        fold_row(&mut index, &parsed).unwrap();
        assert_eq!(index.waits, vec![wait]);
        let bad = json!({"v":1,"t":"waits","raiser":"asker","decision":"000000000001"});
        assert!(fold_row(&mut Index::default(), &bad).is_err());
    }

    #[test]
    fn a_witness_counts_only_when_the_questions_were_read_before_it() {
        let mut index = Index::default();
        // No witness at all is a store too new for one, not an older koto.
        assert!(!is_an_older_kotos(&index));
        let mut witness = json!({"v":1,"t":"witness","name":"s","dev":1,"ino":2,"born":null,
            "ctime":"3","size":4,"waits":true});
        fold_row(&mut index, &witness).unwrap();
        assert!(index.sessions["s"].witness.is_some());
        assert!(!is_an_older_kotos(&index));
        // An older koto's witness parses, and takes the newer one's place.
        for mark in [None, Some(json!(false)), Some(json!("true"))] {
            let row = witness.as_object_mut().unwrap();
            row.remove("waits");
            row.extend(mark.map(|m| ("waits".to_string(), m)));
            fold_row(&mut index, &witness).unwrap();
            assert!(index.sessions["s"].witness.is_none(), "{witness}");
            assert!(is_an_older_kotos(&index));
        }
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

    #[cfg(unix)]
    #[test]
    fn a_refresh_leaves_an_index_replaced_since_it_was_read_alone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path();
        let names = ["s".to_string()];
        fs::create_dir(base.join("s")).unwrap();
        fs::write(base.join("s").join(state_file_name("s")), "{}\n").unwrap();
        let path = base.join(INDEX_FILE);
        let built = row("built", json!({ "koto": "x", "at": "y" }));
        fs::write(&path, &built).unwrap();
        let read = read_index(base).unwrap();
        fs::write(base.join("new"), &built).unwrap();
        fs::rename(base.join("new"), &path).unwrap();
        refresh_rows(base, &read, &names).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), built);
        // The file it was read from does get the session's row.
        refresh_rows(base, &read_index(base).unwrap(), &names).unwrap();
        assert_ne!(fs::read_to_string(&path).unwrap(), built);
    }

    #[cfg(unix)]
    #[test]
    fn two_ticks_on_one_expired_clock_claim_the_slot_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path();
        let now = SystemTime::now();
        // No lock file yet: expired, and the claim sets the clock.
        let first = claim(base, now).unwrap();
        assert!(first.is_some());
        // The first still holds the lock: the second can't claim.
        assert!(claim(base, now).unwrap().is_none());
        drop(first);
        // The lock is free but the clock is young: still nothing to claim.
        assert!(claim(base, now).unwrap().is_none());
        // Past the interval, or an mtime in the future, it is expired again.
        let later = now + REFRESH_INTERVAL + Duration::from_secs(1);
        assert!(claim(base, later).unwrap().is_some());
        let lock = fs::OpenOptions::new()
            .write(true)
            .open(base.join(LOCK_FILE))
            .unwrap();
        lock.set_modified(now + Duration::from_secs(3600)).unwrap();
        drop(lock);
        assert!(claim(base, now).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_owing_a_row_moves_the_holders_ctime_when_dropped() {
        use std::os::unix::fs::MetadataExt as _;
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path();
        fs::write(
            base.join(INDEX_FILE),
            row("built", json!({"koto": "x", "at": "y"})),
        )
        .unwrap();
        fs::create_dir(base.join("h")).unwrap();
        let log = base.join("h").join(state_file_name("h"));
        fs::write(&log, "{}\n").unwrap();
        let before = fs::metadata(&log).unwrap();
        std::thread::sleep(Duration::from_millis(20));

        // The lock is held exclusively, so the writer can't take it.
        let held = lock_exclusive(base, Duration::ZERO).unwrap();
        let rows = [LineageRow::Continues {
            holder: "h".into(),
            peer: "p".into(),
            peer_id: None,
        }];
        let guard = record_lineage(base, &rows);
        drop(guard);
        drop(held);
        let after = fs::metadata(&log).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_ne!(
            (after.ctime(), after.ctime_nsec()),
            (before.ctime(), before.ctime_nsec())
        );
        assert!(read_index(base).unwrap().continues.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unvouch_moves_the_ctime_only_where_an_index_exists() {
        use std::os::unix::fs::MetadataExt as _;
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path();
        fs::create_dir(base.join("h")).unwrap();
        let log = base.join("h").join(state_file_name("h"));
        fs::write(&log, "{}\n").unwrap();
        let ctime = |m: &fs::Metadata| (m.ctime(), m.ctime_nsec());

        // No index and no lock file: nothing to unvouch, nothing touched.
        let before = fs::metadata(&log).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        unvouch(base, "h");
        assert_eq!(ctime(&fs::metadata(&log).unwrap()), ctime(&before));

        fs::write(
            base.join(INDEX_FILE),
            row("built", json!({"koto": "x", "at": "y"})),
        )
        .unwrap();
        let before = fs::metadata(&log).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        unvouch(base, "h");
        let after = fs::metadata(&log).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_ne!(ctime(&after), ctime(&before));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_build_of_a_missing_index_claims_the_clock() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        fs::create_dir(&base).unwrap();
        fs::create_dir(base.join("s")).unwrap();
        // A lock file whose clock has expired.
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(base.join(LOCK_FILE))
            .unwrap();
        lock.set_modified(SystemTime::now() - REFRESH_INTERVAL - Duration::from_secs(60))
            .unwrap();
        drop(lock);
        assert!(!clock_is_young(&base, SystemTime::now()));

        // The build can't write the index into a read-only directory.
        fs::set_permissions(&base, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(base.join("probe"), "").is_ok() {
            // Running as a user the mode doesn't bind: nothing to show.
            fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let _ = maintain_inner(&base);
        assert!(!base.join(INDEX_FILE).exists());
        assert!(clock_is_young(&base, SystemTime::now()));

        // Writable again, but the next tick is inside the window: no build.
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        maintain_inner(&base).unwrap();
        assert!(!base.join(INDEX_FILE).exists());

        // The window passes: the build runs.
        fs::OpenOptions::new()
            .write(true)
            .open(base.join(LOCK_FILE))
            .unwrap()
            .set_modified(SystemTime::now() - REFRESH_INTERVAL - Duration::from_secs(60))
            .unwrap();
        maintain_inner(&base).unwrap();
        assert!(base.join(INDEX_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_writer_appends_under_the_shared_lock_only_to_an_index_that_exists() {
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path();
        let rows = [LineageRow::Continues {
            holder: "b".into(),
            peer: "a".into(),
            peer_id: Some("id-a".into()),
        }];
        // No index, no lock file: nothing is created.
        drop(record_lineage(base, &rows));
        assert!(!base.join(INDEX_FILE).exists() && !base.join(LOCK_FILE).exists());
        fs::write(
            base.join(INDEX_FILE),
            row("built", json!({"koto": "x", "at": "y"})),
        )
        .unwrap();
        let guard = record_lineage(base, &rows);
        // A rebuild can't take the lock while the writer holds it.
        assert!(lock_exclusive(base, Duration::ZERO).is_err());
        drop(guard);
        assert!(lock_exclusive(base, Duration::ZERO).is_ok());
        let index = read_index(base).unwrap();
        assert_eq!(
            index.continues,
            vec![("b".to_string(), "a".to_string(), Some("id-a".to_string()))]
        );
    }
}
