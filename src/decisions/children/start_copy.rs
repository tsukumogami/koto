//! The successor's start-copy (DESIGN-teardown-handoff.md, Decision 4,
//! "Start-copy").
//!
//! `koto init <S> --continues <P> --supersede` fences P and creates S. The
//! decision copies P's children sent it sit in P's reserved area, which goes
//! when P is removed, so S copies them into its own area as it starts: each
//! accepted entry of P's area is put in S as a carried envelope, at the flat
//! key `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D>/<record>`
//! ([`Target::carried`]), with `via` naming P and the bundle's bytes
//! unchanged. An entry P itself holds as an envelope (a carry from below, or
//! an earlier successor's start-copy) is rewrapped, so a line of three runs
//! keeps flat keys: S3's area holds S1's entries under S2's segments with
//! `via` [S2, S1].
//!
//! Every write of the copy lands in S. S writes its own delivery link for P,
//! `koto/child-links/<P-prefix>/<P>/<P-session-id>`, through the same
//! admission a child's copy goes through, since nothing else in S vouches
//! for P: without it S's reader would list every entry as unlinked.
//!
//! The order is what makes the copy safe to cut short anywhere ([`run_with`]
//! numbers its own steps, which split some of these further):
//!
//! - Before any of it, `koto init --supersede` writes the owed record,
//!   `koto/start-copy-owed` in P ([`OwedRecord`]), after P's fence and
//!   before P's supersede marker. The order rule: the owed record lands no
//!   later than the marker, so nothing that sees P superseded can miss that
//!   its copies are owed. `koto session needed` keeps P on the record
//!   until S's completion marker lands, even before S exists.
//! - The owed signal, `koto/children-start-owed/<P-session-id>` in S, and
//!   then the owed mark, `<koto root>/fleet/owed-start-copy/<S>`, are
//!   written before anything is listed or put, so a crash past this point
//!   leaves a mark the next tick of S or `koto session ensure` finishes
//!   from. The mark is this host's; the signal is in S's own store, where a
//!   later successor of S, and `koto session needed`, read it from any
//!   host. When the mark isn't written (it, or the signal before it,
//!   failed), nothing on this host would retry the copy
//!   ([`StartCopyError::Unrecorded`]), so `koto init --supersede` refuses
//!   rather than report the copy as owed; P's owed record keeps P until a
//!   re-run finishes it.
//! - P's area is listed once and S's once. A line whose entries would put
//!   more than [`MAX_START_COPY_ENTRIES`] in S is refused before any copy
//!   is read; the mark stays, so the refusal stays visible.
//! - Each entry S doesn't already hold is put create-only. A re-run puts
//!   only what is missing, and leaves what is there byte for byte.
//! - Once every entry is in S, `koto/children-start-complete/<P-session-id>`
//!   is written in S, create-only, and only then is the mark removed. The
//!   completion marker is never written while an entry is missing; `koto
//!   session needed` keeps P while P holds the owed record, or S the owed
//!   signal, without it.
//!
//! # Earlier runs of the line
//!
//! S lists only P's area. Its start-copy waits, owed, with nothing listed
//! and no completion marker, while P's own start-copy of its predecessor is
//! owed and unfinished ([`StartCopyError::Waiting`]): P's owed mark is on
//! this host, or P holds an owed signal with no completion marker beside
//! it. Once P's is finished, P's area holds every entry of the line (P
//! waited for its own predecessor in turn), so listing P's area alone is
//! enough. A P with no owed signal and no mark was never owed a start-copy,
//! so S doesn't wait for it.
//!
//! That last rule leaves one known gap. A run made by a koto that had no
//! start-copy writes no owed signal, so when such a run sits in the middle
//! of a line, its successor doesn't wait and lists only that run's area:
//! entries still sitting in an earlier run's area aren't copied. Only a
//! line that crossed a koto version without the start-copy is affected; a
//! line made wholly by a koto with it always leaves the signal.
//!
//! Copying an earlier run's entries straight into S isn't something S can
//! do on its own. Such an entry belongs in S under P's segments with `via`
//! [P, Q], and that envelope carries P's delivery link for Q as its
//! voucher. Only P's own start-copy writes that link, in P, and S writes
//! only in S. Copying past P would also give S a second set of bytes for
//! a record P's finished area later offers, so the record would be held
//! twice under hash-suffixed keys.
//!
//! While S waits nothing is lost: `koto session needed` keeps P while S's
//! owed signal has no completion marker beside it, and keeps P's
//! predecessor while P's signal has none. P's
//! start-copy is finished from its own owed mark (P's tick or `koto session
//! ensure`, which runs a waiting successor again once its predecessor's
//! copy lands), and S's next try then copies P's whole area. A copy written
//! late into any earlier run reaches S through the writer's re-check, which
//! follows the line hop by hop ([`recheck`]).
//!
//! Anchors aren't part of this: `--continues` refuses an anchor as the
//! predecessor, so P is always a workflow and its family is P's line.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::carry::{carried_entries, envelope_from};
use super::read::{self, CopyKey, CopySource, PointerRead, Standing};
use super::{
    create, create_local, hex_prefix, local_of, spool, Aim, Created, Deliver, Direct, Holder, Put,
    Sender, Sent, Target, AREA, CARRIED,
};
use crate::decisions::marker::{self, SupersedeMarker, MAX_MARKER_BYTES, SUPERSEDED_BY_KEY};
use crate::decisions::route::{get_if_listed, Place, StoreReads, TreeReads, REQUEST_WAIT};
use crate::decisions::store::is_target_id;
use crate::session::fleet::FleetBucket;
use crate::session::fleet::{is_session_name, is_workspace_prefix, shown};
use crate::session::links::MAX_SUPERSEDE_HOPS;
use crate::session::local::LocalBackend;
use crate::session::{Backend, SessionBackend};

#[cfg(test)]
mod tests;

/// The area the completion marker sits in, under the successor's `ctx/`.
pub const COMPLETE_AREA: &str = "koto/children-start-complete";

/// The area the owed signal sits in, under the successor's `ctx/`.
pub const OWED_AREA: &str = "koto/children-start-owed";

/// The most entries a successor's area may hold across its whole line once
/// the start-copy is done.
pub const MAX_START_COPY_ENTRIES: usize = 100_000;

/// The owed marks' directory under the koto root.
const MARK_ROOT: [&str; 2] = ["fleet", "owed-start-copy"];

/// The owed mark's and the completion marker's format version.
const VERSION: u32 = 1;

/// The most bytes an owed mark or a completion marker may hold.
const MAX_MARK_BYTES: usize = 4096;

/// The test seam that lowers the cap to [`SMALL_CAP`], read only by a
/// debug build ([`crate::decisions::fault`]).
const CAP_FAULT: &str = "start_copy_cap_small";

/// The test seam that makes every write of the owed signal fail, so a test
/// can reach a start-copy that couldn't be queued.
const OWED_FAULT: &str = "start_copy_owed_unwritable";

/// The test seam that makes every write of the owed mark fail while the
/// signal still goes in, so a test can reach a start-copy recorded as owed
/// in S but not queued for retry on this host.
const MARK_FAULT: &str = "start_copy_mark_unwritable";

/// The cap [`CAP_FAULT`] sets.
const SMALL_CAP: usize = 2;

/// A predecessor and the successor copying its area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// P as routing places it: an empty prefix under the local backend, its
    /// workspace prefix in the bucket.
    pub pred: Place,
    pub pred_sid: String,
    /// S, in this host's store.
    pub succ: Place,
    pub succ_sid: String,
}

/// What `<koto root>/fleet/owed-start-copy/<S>` holds: the predecessor
/// whose area S still owes itself, and S's own session id, so a mark left
/// by an earlier session of S's name is never finished by a later one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwedMark {
    pub v: u32,
    /// P's workspace prefix as a key segment.
    pub pred_prefix: String,
    pub pred: String,
    pub pred_session_id: String,
    pub successor_session_id: String,
}

impl OwedMark {
    fn check(&self) -> Result<(), String> {
        if self.v != VERSION {
            return Err(format!("its version {} isn't {VERSION}", self.v));
        }
        let ok = is_workspace_prefix(&self.pred_prefix)
            && is_session_name(&self.pred)
            && is_target_id(&self.pred_session_id)
            && is_target_id(&self.successor_session_id);
        if !ok {
            return Err("a segment it names doesn't check out".to_string());
        }
        Ok(())
    }
}

/// What a start-copy that finished did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Done {
    /// How many entries of P's area it copies.
    pub entries: usize,
    /// How many this run put (a key already holding the entry isn't one).
    pub written: usize,
    /// S already held the completion marker, so this run listed and put
    /// nothing: an earlier run finished the copy. `entries` and `written`
    /// are then 0 and say nothing about P's area.
    pub already_complete: bool,
}

/// Why a start-copy didn't finish. Every variant but `Unrecorded` comes
/// after this line's owed mark was written, and leaves it on this host for
/// S's tick or `koto session ensure` to finish from; `Unrecorded` means no
/// mark of this line is on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartCopyError {
    /// The line would put more than `cap` entries in S: nothing was read
    /// past the two listings, and nothing was put.
    OverCap { entries: usize, cap: usize },
    /// Some entries weren't put: each one's key in P, with why. No
    /// completion marker was written.
    Incomplete { failed: Vec<(String, String)> },
    /// P's own start-copy of its predecessor isn't finished, so P's area
    /// may still lack entries of the line: nothing was listed or put, and
    /// no completion marker was written. Why, naming the session.
    Waiting(String),
    /// This line's owed mark isn't on this host: it, or the owed signal
    /// that comes first, couldn't be written. The mark is what S's tick and
    /// `koto session ensure` act on, so nothing would retry the copy (and
    /// with no signal either, `needed` wouldn't keep P). Nothing was listed
    /// or put.
    Unrecorded(String),
    /// A read or a write the copy needs failed: one before any entry was
    /// judged (a completion-marker check, a listing, the enumeration), or
    /// the completion marker's own write once every entry was in S. No
    /// completion marker was written, and the mark stays, so the tick or
    /// `koto session ensure` finishes the copy.
    Failed(String),
}

impl std::fmt::Display for StartCopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartCopyError::OverCap { entries, cap } => write!(
                f,
                "the successor's area would hold {entries} entries across its line, more than \
                 the cap of {cap}"
            ),
            StartCopyError::Incomplete { failed } => {
                let (key, why) = &failed[0];
                write!(
                    f,
                    "{} entr{} weren't copied, the first {key}: {why}",
                    failed.len(),
                    if failed.len() == 1 { "y" } else { "ies" }
                )
            }
            StartCopyError::Waiting(why)
            | StartCopyError::Unrecorded(why)
            | StartCopyError::Failed(why) => f.write_str(why),
        }
    }
}

/// The cap a start-copy is held to.
pub(crate) fn cap() -> usize {
    if crate::decisions::fault(CAP_FAULT) {
        SMALL_CAP
    } else {
        MAX_START_COPY_ENTRIES
    }
}

// ===== The owed mark =====

/// The owed mark's path for the successor `succ`.
pub(crate) fn mark_path(local: &LocalBackend, succ: &str) -> PathBuf {
    let mut p = spool::koto_root(local);
    for part in MARK_ROOT {
        p.push(part);
    }
    p.join(succ)
}

/// Whether anything sits at `succ`'s owed mark: one `stat`, and the only
/// read a tick makes when nothing is owed.
pub(crate) fn has_mark(local: &LocalBackend, succ: &str) -> bool {
    is_session_name(succ) && std::fs::symlink_metadata(mark_path(local, succ)).is_ok()
}

/// `succ`'s owed mark, checked: `Ok(None)` when there is none.
pub(crate) fn read_mark(local: &LocalBackend, succ: &str) -> Result<Option<OwedMark>, String> {
    if !is_session_name(succ) {
        return Ok(None);
    }
    let path = mark_path(local, succ);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the owed start-copy mark can't be read: {e}")),
        Ok(_) => {}
    }
    let bytes = super::read_bounded(&path, MAX_MARK_BYTES as u64)
        .map_err(|e| format!("the owed start-copy mark {e}"))?;
    let mark: OwedMark = serde_json::from_slice(&bytes)
        .map_err(|e| format!("the owed start-copy mark doesn't parse: {e}"))?;
    mark.check()
        .map_err(|e| format!("the owed start-copy mark is refused: {e}"))?;
    Ok(Some(mark))
}

fn sync_mark_dir(local: &LocalBackend) {
    if let Some(dir) = mark_path(local, "x").parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
}

/// Write `mark` for `succ`, as the spool writes: a new file, never
/// following a symlink, mode 0600, synced with its directory. A mark
/// already there for the same line is left as it is; one naming another
/// line is refused, and stays.
fn write_mark(local: &LocalBackend, succ: &str, mark: &OwedMark) -> Result<(), String> {
    mark.check()
        .map_err(|e| format!("the owed start-copy mark can't be written: {e}"))?;
    if crate::decisions::fault(MARK_FAULT) {
        return Err("the owed start-copy mark can't be written: refused by the test seam".into());
    }
    let mut parent = spool::koto_root(local);
    spool::private_dir(&parent).map_err(|e| e.to_string())?;
    for part in MARK_ROOT {
        parent.push(part);
        spool::private_dir(&parent).map_err(|e| e.to_string())?;
    }
    let path = parent.join(succ);
    let bytes = serde_json::to_vec(mark)
        .map_err(|e| format!("the owed start-copy mark can't be serialized: {e}"))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    match options.open(&path) {
        Ok(mut file) => {
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| {
                    let _ = std::fs::remove_file(&path);
                    format!("{} can't be written: {e}", path.display())
                })?;
            sync_mark_dir(local);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match read_mark(local, succ)? {
            Some(held) if &held == mark => Ok(()),
            Some(_) => Err(format!(
                "an owed start-copy mark for '{}' names another predecessor or session; it is \
                 left as it is",
                shown(succ)
            )),
            None => Err(format!("{} vanished as it was read", path.display())),
        },
        Err(e) => Err(format!("{} can't be created: {e}", path.display())),
    }
}

fn remove_mark(local: &LocalBackend, succ: &str) {
    if std::fs::remove_file(mark_path(local, succ)).is_ok() {
        sync_mark_dir(local);
    }
}

// ===== The completion marker =====

/// The completion marker's key for the predecessor session `pred_sid`.
pub(crate) fn complete_key(pred_sid: &str) -> Option<String> {
    is_target_id(pred_sid).then(|| format!("{COMPLETE_AREA}/{pred_sid}"))
}

/// What a read of a completion marker found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Complete {
    Present,
    Absent,
    /// The read failed: nothing is known.
    Unread(String),
}

/// Whether the successor at `succ` holds the completion marker for
/// `pred_sid`: this host's copy of it first (one `stat`), then, under the
/// cloud backend, the bucket.
pub(crate) fn complete_in(backend: &Backend, succ: &Place, pred_sid: &str) -> Complete {
    let Some(key) = complete_key(pred_sid) else {
        return Complete::Unread("the predecessor's session id can't name a key".to_string());
    };
    let local = local_of(backend);
    if local.exists(&succ.name) {
        let path = crate::decisions::store::key_path(&local.ctx_path(&succ.name), &key);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => return Complete::Present,
            Ok(_) => return Complete::Unread(format!("{key} isn't a regular file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Complete::Unread(format!("{key} can't be read: {e}")),
        }
    }
    let Backend::Cloud(cloud) = backend else {
        return Complete::Absent;
    };
    let Some(prefix) = hex_prefix(backend, succ) else {
        return Complete::Unread(format!("'{}' has no workspace prefix", shown(&succ.name)));
    };
    let object = format!("{prefix}/{}/ctx/{key}", succ.name);
    match get_if_listed(cloud, &object, MAX_MARK_BYTES) {
        Ok(Some(_)) => Complete::Present,
        Ok(None) => Complete::Absent,
        Err(e) => Complete::Unread(format!("{object} can't be read: {e}")),
    }
}

/// Write the completion marker in S, create-only: in the bucket under the
/// cloud backend, then best-effort in this host's copy of S so `needed`
/// finds it with one `stat`.
fn write_complete(backend: &Backend, line: &Line, entries: usize) -> Result<(), String> {
    let key = complete_key(&line.pred_sid)
        .ok_or_else(|| "the predecessor's session id can't name a key".to_string())?;
    let body = serde_json::to_vec(&serde_json::json!({
        "v": VERSION,
        "pred": line.pred.name,
        "pred_session_id": line.pred_sid,
        "entries": entries,
    }))
    .map_err(|e| format!("the completion marker can't be serialized: {e}"))?;
    write_in_succ(backend, line, &key, &body)
}

/// Write `body` at `key` in S, create-only: in the bucket under the cloud
/// backend, then best-effort in this host's copy of S so a local read finds
/// it with one `stat`. A key already held is left as it is.
fn write_in_succ(backend: &Backend, line: &Line, key: &str, body: &[u8]) -> Result<(), String> {
    match create(backend, &line.succ, key, body)? {
        Created::Yes | Created::Held(_) => {}
    }
    if let Backend::Cloud(cloud) = backend {
        let local = cloud.local();
        if local.exists(&line.succ.name) {
            let _ = crate::decisions::store::publish_create_only(
                &SessionBackend::session_dir(local, &line.succ.name),
                &local.ctx_path(&line.succ.name),
                key,
                body,
            );
        }
    }
    Ok(())
}

// ===== The owed signal =====

/// The owed signal's key for the predecessor session `pred_sid`.
pub(crate) fn owed_key(pred_sid: &str) -> Option<String> {
    is_target_id(pred_sid).then(|| format!("{OWED_AREA}/{pred_sid}"))
}

/// Write the owed signal in S: `koto/children-start-owed/<P-session-id>`.
///
/// The owed mark says the same, but only on the host that wrote it. The
/// signal is in S's own store, the bucket under the cloud backend, so a
/// later successor of S on any host can tell S's own start-copy was owed.
/// It is write-once and never removed: the completion marker for the same
/// predecessor supersedes it. A run with neither (a line from a koto that
/// had no start-copy) was never owed anything, so nothing waits on it.
fn write_owed(backend: &Backend, line: &Line) -> Result<(), String> {
    let key = owed_key(&line.pred_sid)
        .ok_or_else(|| "the predecessor's session id can't name a key".to_string())?;
    if crate::decisions::fault(OWED_FAULT) {
        return Err("the owed signal can't be written: refused by the test seam".to_string());
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "v": VERSION,
        "pred": line.pred.name,
        "pred_session_id": line.pred_sid,
    }))
    .map_err(|e| format!("the owed signal can't be serialized: {e}"))?;
    write_in_succ(backend, line, &key, &body)
        .map_err(|e| format!("the owed signal can't be written: {e}"))
}

/// The predecessor session ids the owed signals in `session` (at `place`)
/// name: a read of one directory locally, or one listing in the bucket.
/// Under the cloud backend only the bucket is read, since this host's copy
/// of a session another host wrote may lack them.
fn owed_in(backend: &Backend, place: &Place) -> Result<Vec<String>, String> {
    let ids = |names: Vec<String>| -> Vec<String> {
        names.into_iter().filter(|n| is_target_id(n)).collect()
    };
    match backend {
        Backend::Local(local) => {
            let dir = crate::decisions::store::key_path(&local.ctx_path(&place.name), OWED_AREA);
            match std::fs::read_dir(&dir) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(e) => Err(format!("{OWED_AREA} can't be read: {e}")),
                Ok(rd) => {
                    let mut names = Vec::new();
                    for entry in rd {
                        let entry = entry.map_err(|e| format!("{OWED_AREA} can't be read: {e}"))?;
                        names.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    Ok(ids(names))
                }
            }
        }
        Backend::Cloud(cloud) => {
            let Some(prefix) = hex_prefix(backend, place) else {
                return Err(format!("'{}' has no workspace prefix", shown(&place.name)));
            };
            let root = format!("{prefix}/{}/ctx/{OWED_AREA}/", place.name);
            let listed = cloud
                .fleet_list_within(&root, REQUEST_WAIT)
                .map_err(|e| format!("listing {root} in the bucket failed: {e}"))?;
            Ok(ids(listed
                .into_iter()
                .filter_map(|l| l.key.strip_prefix(&root).map(str::to_string))
                .collect()))
        }
    }
}

// ===== The owed record =====

/// The owed record's key, under the predecessor's `ctx/`.
pub const OWED_RECORD_KEY: &str = "koto/start-copy-owed";

/// The most bytes an owed record may hold.
pub(crate) const MAX_RECORD_BYTES: usize = MAX_MARK_BYTES;

/// The test seam that makes every write of the owed record fail.
const RECORD_FAULT: &str = "start_copy_record_unwritable";

/// What `koto/start-copy-owed` in P holds: the successor that owes itself
/// P's decision copies, by name and session id.
///
/// It is P's own word that its copies are owed, where the owed signal is
/// S's. `koto init --supersede` writes it after the fence and before the
/// supersede marker, so nothing can see P superseded without also seeing
/// that its start-copy is owed: `koto session needed` keeps P on it until
/// the successor's completion marker lands, whatever the successor holds
/// besides, and also while the successor doesn't exist yet. It is a record
/// of its own and not a field of the marker because koto 0.58 and 0.59
/// parse the marker with `deny_unknown_fields`: a field added there would
/// make every older reader take P as unreadable. Write-once
/// ([`crate::decisions::is_write_once_key`]) and never removed: the
/// completion marker supersedes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwedRecord {
    pub v: u32,
    pub successor: marker::Successor,
}

impl OwedRecord {
    /// The record naming the successor `name` with session id `id`.
    pub(crate) fn new(name: &str, id: &str) -> Self {
        OwedRecord {
            v: VERSION,
            successor: marker::Successor {
                name: name.to_string(),
                id: id.to_string(),
            },
        }
    }

    /// Parse and check a record body: at most [`MAX_RECORD_BYTES`], version
    /// 1, no field it doesn't know, and a successor name and session id
    /// that can name a session.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(format!("is larger than {MAX_RECORD_BYTES} bytes"));
        }
        let record: OwedRecord =
            serde_json::from_slice(bytes).map_err(|e| format!("doesn't parse: {e}"))?;
        if record.v != VERSION {
            return Err(format!("has version {}, not {VERSION}", record.v));
        }
        if !is_session_name(&record.successor.name) || !is_target_id(&record.successor.id) {
            return Err("names an invalid successor".to_string());
        }
        Ok(record)
    }

    fn to_bytes(&self) -> Vec<u8> {
        // A struct of strings always serializes.
        serde_json::to_vec(self).expect("an owed record serializes")
    }
}

/// The owed record in the local session whose context directory is
/// `ctx_dir`: one `stat`, and a read when the file is there. `Ok(None)`
/// when there is none. A record that isn't a regular file, is too large or
/// doesn't check is `Err`, never taken as absent.
pub(crate) fn read_record(ctx_dir: &std::path::Path) -> Result<Option<OwedRecord>, String> {
    let path = crate::decisions::store::key_path(ctx_dir, OWED_RECORD_KEY);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("its start-copy owed record can't be read: {e}")),
        Ok(_) => {}
    }
    let bytes = super::read_bounded(&path, MAX_RECORD_BYTES as u64)
        .map_err(|e| format!("its start-copy owed record {e}"))?;
    OwedRecord::parse(&bytes)
        .map(Some)
        .map_err(|e| format!("its start-copy owed record {e}"))
}

/// Whether P at `pred` holds an owed record, without reading it: one
/// `stat` in this host's store, or in the bucket (when `pred` names a
/// workspace prefix under the cloud backend) one listing of its exact key.
/// A re-run of `koto init --supersede` asks this first, so finding the
/// record its earlier run wrote doesn't read P's context in the bucket
/// again: a re-run is how a stopped carry finishes, and it reads only what
/// that carry still lacks.
pub(crate) fn has_record(backend: &Backend, pred: &Place) -> Result<bool, String> {
    match backend {
        Backend::Cloud(cloud) if !pred.prefix.is_empty() => {
            let object = format!("{}/{}/ctx/{OWED_RECORD_KEY}", pred.prefix, pred.name);
            let listed = cloud
                .fleet_list_within(&object, REQUEST_WAIT)
                .map_err(|e| format!("listing {object} in the bucket failed: {e}"))?;
            Ok(listed.iter().any(|l| l.key == object))
        }
        _ => {
            let ctx = local_of(backend).ctx_path(&pred.name);
            let path = crate::decisions::store::key_path(&ctx, OWED_RECORD_KEY);
            match std::fs::symlink_metadata(&path) {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(format!("{} can't be read: {e}", path.display())),
            }
        }
    }
}

/// Write `record` in P at `pred`, create-only: in the bucket under P's
/// workspace prefix (`If-None-Match: *`) when `pred` names one under the
/// cloud backend, then best-effort in this host's copy of P; else in this
/// host's store, as the supersede marker is written. `Ok(true)` when this
/// call wrote it, `Ok(false)` when the same record was already there. A
/// record already there naming another successor, or one that doesn't
/// check, is left as it is and is `Err`.
pub(crate) fn write_record(
    backend: &Backend,
    pred: &Place,
    record: &OwedRecord,
) -> Result<bool, String> {
    if crate::decisions::fault(RECORD_FAULT) {
        return Err("refused by the test seam".to_string());
    }
    let body = record.to_bytes();
    let created = match backend {
        Backend::Cloud(_) if !pred.prefix.is_empty() => {
            create(backend, pred, OWED_RECORD_KEY, &body)?
        }
        _ => create_local(local_of(backend), pred, OWED_RECORD_KEY, &body)?,
    };
    let written = match created {
        Created::Yes => true,
        Created::Held(held) => match OwedRecord::parse(&held) {
            Ok(found) if &found == record => false,
            Ok(_) => {
                return Err(format!(
                    "the start-copy owed record in '{}' names another successor; it is left as \
                     it is",
                    shown(&pred.name)
                ))
            }
            Err(e) => return Err(format!("the start-copy owed record already there {e}")),
        },
    };
    if let Backend::Cloud(cloud) = backend {
        let local = cloud.local();
        if !pred.prefix.is_empty() && local.exists(&pred.name) {
            let _ = crate::decisions::store::publish_create_only(
                &SessionBackend::session_dir(local, &pred.name),
                &local.ctx_path(&pred.name),
                OWED_RECORD_KEY,
                &body,
            );
        }
    }
    Ok(written)
}

// ===== The copy =====

/// A source whose listing was taken once: the cap is judged on it and the
/// entries enumerated from it, so P's area is listed only once.
struct Listed<'a> {
    inner: &'a dyn CopySource,
    keys: Vec<String>,
}

impl CopySource for Listed<'_> {
    fn list(&self) -> Result<Vec<String>, String> {
        Ok(self.keys.clone())
    }
    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String> {
        self.inner.get_copy(key)
    }
    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead {
        self.inner.get_pointer(child_prefix, child)
    }
    fn get_link(&self, child_prefix: &str, child: &str, session_id: &str) -> PointerRead {
        self.inner.get_link(child_prefix, child, session_id)
    }
    fn get_mark(&self) -> PointerRead {
        self.inner.get_mark()
    }
}

/// P's holder: the segments its entries are nested under in S.
pub(crate) fn pred_holder(backend: &Backend, line: &Line) -> Result<Holder, String> {
    let prefix = hex_prefix(backend, &line.pred)
        .ok_or_else(|| format!("'{}' has no workspace prefix", shown(&line.pred.name)))?;
    let holder = Holder {
        prefix,
        name: line.pred.name.clone(),
        session_id: line.pred_sid.clone(),
    };
    if let Some(p) = holder.problem() {
        return Err(format!("the predecessor doesn't check out: {p}"));
    }
    Ok(holder)
}

/// The aim every start-copy put is sent with: S receives, for P. Only with
/// this aim may [`super::admit`] write S's delivery link for P.
pub(crate) fn aim_of(line: &Line, holder: &Holder) -> Aim {
    Aim {
        receiver: line.succ.clone(),
        position: Some(holder.clone()),
    }
}

/// The envelope a copy of P's at `key` (bytes `raw`, sent by `sender`) is
/// put in S as, at the carried key S nests P's entries under. The start-copy
/// and the writer's fence re-check both build it here, so a copy both of
/// them reach lands once, at one key, with one set of bytes.
pub(crate) fn envelope_for(
    source: &dyn CopySource,
    key: &CopyKey,
    raw: &[u8],
    sender: &Holder,
    line: &Line,
    holder: &Holder,
) -> Result<(Target, Vec<u8>), String> {
    let bytes = envelope_from(source, key, raw, sender, holder)?;
    let target = Target::carried(
        line.succ.clone(),
        holder,
        &key.decider_session_id,
        &key.record_id,
    )
    .ok_or_else(|| "its carried key can't be built".to_string())?;
    Ok((target, bytes))
}

/// The owed mark for `line`.
fn mark_of(line: &Line, holder: &Holder) -> OwedMark {
    OwedMark {
        v: VERSION,
        pred_prefix: holder.prefix.clone(),
        pred: line.pred.name.clone(),
        pred_session_id: line.pred_sid.clone(),
        successor_session_id: line.succ_sid.clone(),
    }
}

/// Write `line`'s owed signal in S and its owed mark, and nothing else:
/// `koto init --supersede` writes them right after the create, so a carry
/// or a crash between there and the start-copy still leaves the copy owed
/// and visible. `Ok` means this line's mark is on this host, so the copy is
/// queued: S's tick and `koto session ensure` act on the mark alone. `Err`
/// means it isn't, even when the signal went in.
pub(crate) fn owe(backend: &Backend, line: &Line) -> Result<(), String> {
    let holder = pred_holder(backend, line)?;
    owe_as(backend, line, &holder)
}

/// [`owe`] with P's holder already built. The signal comes first: a mark on
/// this host with no signal in S would let a later successor on another
/// host go on without waiting. When this line's mark is already here, the
/// run that wrote it wrote the signal first, so nothing more is asked of
/// the bucket. A mark naming another line (or one that can't be read) is
/// no mark of this copy, so the signal is still written and the mark's own
/// write then refuses: the copy is owed in S but not queued here.
fn owe_as(backend: &Backend, line: &Line, holder: &Holder) -> Result<(), String> {
    let local = local_of(backend);
    let mark = mark_of(line, holder);
    if read_mark(local, &line.succ.name).ok().flatten().as_ref() == Some(&mark) {
        return Ok(());
    }
    write_owed(backend, line)?;
    write_mark(local, &line.succ.name, &mark)
}

// ===== Late copies =====

/// `receiver`'s supersede marker: one `stat` locally (and a read when the
/// file is there); in the bucket, one listing of the marker's exact key,
/// and a GET only when that listing names it. `Ok(None)` when it has none.
/// A marker that is there and can't be read or checked is `Err`, never
/// taken as absent.
fn marker_of(backend: &Backend, receiver: &Place) -> Result<Option<SupersedeMarker>, String> {
    match backend {
        Backend::Local(local) => marker::read(&local.ctx_path(&receiver.name)),
        Backend::Cloud(cloud) => {
            if !is_workspace_prefix(&receiver.prefix) {
                return Err(format!(
                    "the receiving session '{}' has no workspace prefix",
                    shown(&receiver.name)
                ));
            }
            let object = format!(
                "{}/{}/ctx/{SUPERSEDED_BY_KEY}",
                receiver.prefix, receiver.name
            );
            // Listed first: a supersede marker is usually absent, and a GET
            // of an absent object costs two requests and a second.
            match get_if_listed(cloud, &object, MAX_MARKER_BYTES)? {
                None => Ok(None),
                Some(bytes) => SupersedeMarker::parse(&bytes)
                    .map(Some)
                    .map_err(|e| format!("the supersede marker of {} {e}", shown(&receiver.name))),
            }
        }
    }
}

/// Who sent the copy at `key` with `bytes` to its receiver: the position a
/// bundle names, or for a carried envelope the carrier the key names.
fn sender_of(key: &CopyKey, bytes: &[u8]) -> Result<Holder, String> {
    match &key.carrier_session_id {
        Some(carrier) => Ok(Holder {
            prefix: key.child_prefix.clone(),
            name: key.child.clone(),
            session_id: carrier.clone(),
        }),
        None => Ok(super::parse_bundle(bytes)?.position),
    }
}

/// The writer's re-check after a put of `bytes` at `target` (the fence
/// [`super::put_copy`] runs).
///
/// A copy can reach a run after its successor's start-copy listed it: the
/// writer routed before the fence went up. Since the fence is written
/// before the start-copy lists, either that listing saw the copy or this
/// check sees the marker. So when the receiver carries a `superseded-by`
/// marker whose successor exists with the id it names, the same copy is
/// put into the successor too, create-only. It is built as the start-copy
/// builds it (an envelope under the predecessor's segments, at the same
/// carried key, with the same bytes), so a copy both of them reach lands
/// once. With no marker this is one `stat` locally, or in the bucket one
/// listing of the marker's exact key and no GET. A missing
/// successor, or one under another id, hands nothing over and nothing is
/// put.
///
/// The successor may itself be handed over already: a late copy to S1
/// after S3 fenced S2 must reach S3, whose start-copy of S2 may be done.
/// So the check goes on hop by hop, one marker read each, from the copy
/// just put in the successor, to the first receiver with no marker, at
/// most [`MAX_SUPERSEDE_HOPS`] hops. Each hop's put goes in without a
/// fence of its own, so this loop is the only thing that walks the line.
/// `Err` when a marker or a successor can't be read, a put failed, or the
/// line is longer than the bound: the caller then keeps the copy owed, and
/// its retry puts every hop again, create-only.
///
/// A receiver with no marker may still have been sealed by `koto session
/// replace` since the writer routed, and the successor doesn't get what
/// lands after the replace last read the areas. That too is `Err`
/// ([`replaced_here`]), so the copy stays owed until a retry puts it into
/// the successor. Only a replace on this host's local backend that kept the
/// name is recognised. Under `--as`, and from a host that hasn't followed a
/// replace in the bucket, a retry is routed to the sealed session again, so
/// keeping the copy owed would never deliver it and would refuse every later
/// record that needs a copy (koto#1167).
pub(crate) fn recheck(backend: &Backend, target: &Target, bytes: &[u8]) -> Result<(), String> {
    let mut at = target.clone();
    let mut copy = bytes.to_vec();
    for _ in 0..MAX_SUPERSEDE_HOPS {
        match hand_on(backend, &at, &copy)? {
            None => return Ok(()),
            Some((next, bytes)) => {
                at = next;
                copy = bytes;
            }
        }
    }
    Err(format!(
        "the line of successors past '{}' is longer than {MAX_SUPERSEDE_HOPS} runs",
        shown(&target.receiver().name)
    ))
}

/// [`Deliver`] that admits as [`Direct`] does and puts with no fence, for
/// the hops [`recheck`] walks itself.
struct Unfenced<'b>(&'b Backend);

impl Deliver for Unfenced<'_> {
    fn admit(
        &mut self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<super::Admission, String> {
        super::admit(self.0, aim, receiver, holder)
    }

    fn put(&mut self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        super::put_copy(self.0, target, bytes, None)
    }
}

/// Whether a replace that kept the receiver's name took the copy just put at
/// `target` with the sealed source, on the local backend: the log at the
/// name carries that seal, or the successor is already there and doesn't
/// hold the key. One read of the receiver's log and one `stat`.
fn replaced_here(backend: &Backend, target: &Target) -> Result<bool, String> {
    let Backend::Local(local) = backend else {
        return Ok(false);
    };
    let name = &target.receiver().name;
    let fence = crate::engine::persistence::read_fence(&local.state_path(name)).map_err(|e| {
        format!(
            "whether '{}' was replaced can't be read: {e:#}",
            shown(name)
        )
    })?;
    if fence.is_some_and(|f| f.is_replace_seal() && f.by == *name) {
        return Ok(true);
    }
    let copy = super::key_path(&local.ctx_path(name), target.key());
    Ok(local.exists(name) && !copy.exists())
}

/// One hop of [`recheck`]: when the receiver of the copy `bytes` at
/// `target` is handed over to an existing successor, put the copy there and
/// return where it went and as what; `None` when there is no hop to make.
fn hand_on(
    backend: &Backend,
    target: &Target,
    bytes: &[u8],
) -> Result<Option<(Target, Vec<u8>)>, String> {
    let pred = target.receiver().clone();
    let Some(found) = marker_of(backend, &pred)? else {
        if replaced_here(backend, target)? {
            return Err(format!(
                "'{}' was replaced while the copy was being put",
                shown(&pred.name)
            ));
        }
        return Ok(None);
    };
    let to = found.successor;
    let reads = StoreReads::new(backend);
    let Some(succ) = reads
        .successors(&pred)?
        .into_iter()
        .find(|s| s.name == to.name)
    else {
        return Ok(None);
    };
    let Some(succ_seen) = reads.read(&succ)? else {
        return Ok(None);
    };
    if succ_seen.session_id != to.id {
        return Ok(None);
    }
    let pred_seen = reads
        .read(&pred)?
        .ok_or_else(|| format!("'{}' can't be found", shown(&pred.name)))?;
    let line = Line {
        pred,
        pred_sid: pred_seen.session_id,
        succ,
        succ_sid: succ_seen.session_id,
    };
    let holder = pred_holder(backend, &line)?;
    let key = CopyKey::parse(target.key()).map_err(str::to_string)?;
    let sender = sender_of(&key, bytes)?;
    let source = read::source_at(backend, &line.pred)?;
    let (into, envelope) = envelope_for(source.as_ref(), &key, bytes, &sender, &line, &holder)?;
    let mut unfenced = Unfenced(backend);
    match Sender::new(&mut unfenced).send(Some(&aim_of(&line, &holder)), &into, &envelope)? {
        Sent::Delivered(_) => Ok(Some((into, envelope))),
        Sent::Refused(why) => Err(format!(
            "its successor '{}' refused the copy: {why}",
            shown(&line.succ.name)
        )),
    }
}

/// Why P's own start-copy isn't finished, or `None` when it is or was never
/// owed. Only positive evidence that it was owed counts: P's owed mark on
/// this host, or an owed signal in P ([`write_owed`]) with no completion
/// marker for the same predecessor beside it. A missing completion marker
/// alone means nothing: a run made by a koto that had no start-copy, or by
/// a plain `--continues`, never writes one, and waiting on it would wait
/// forever. A host without P's mark finds the signal in P's store, the
/// bucket under the cloud backend, with one listing; this runs only in a
/// start-copy, never on a read of a session that owes nothing. `Err` when
/// the signals or a completion marker can't be read.
fn pred_unfinished(backend: &Backend, line: &Line) -> Result<Option<String>, String> {
    let pred = &line.pred.name;
    if has_mark(local_of(backend), pred) {
        return Ok(Some(format!(
            "its predecessor '{}' still owes its own start-copy",
            shown(pred)
        )));
    }
    let unread = |why: String| {
        format!(
            "whether its predecessor '{}' finished its own start-copy can't be read: {why}",
            shown(pred)
        )
    };
    for earlier_sid in owed_in(backend, &line.pred).map_err(unread)? {
        match complete_in(backend, &line.pred, &earlier_sid) {
            Complete::Present => {}
            Complete::Absent => {
                return Ok(Some(format!(
                    "its predecessor '{}' hasn't finished copying the decision copies of \
                     session {earlier_sid}",
                    shown(pred)
                )))
            }
            Complete::Unread(why) => return Err(unread(why)),
        }
    }
    Ok(None)
}

/// Run the start-copy for `line` with no deadline, so every entry is tried,
/// writing straight to the store.
pub(crate) fn run(backend: &Backend, line: &Line) -> Result<Done, StartCopyError> {
    run_with(backend, line, &mut Direct(backend), &|| false, cap())
}

/// Run the start-copy for `line` through `by`, held to `cap` entries.
/// `late` is asked before each put; once it answers true nothing more is
/// put, and the entries left are reported as failed.
pub(crate) fn run_with(
    backend: &Backend,
    line: &Line,
    by: &mut dyn Deliver,
    late: &dyn Fn() -> bool,
    cap: usize,
) -> Result<Done, StartCopyError> {
    let failed = StartCopyError::Failed;
    let local = local_of(backend);
    // Nothing is written before the holder is built, so its failure leaves
    // the copy unqueued, as a failed signal or mark write does.
    let holder = pred_holder(backend, line).map_err(StartCopyError::Unrecorded)?;
    // 1. The signal and the mark, before anything is listed or put. Any
    // failure here leaves no mark of this line on this host, so nothing
    // would retry the copy: `koto init --supersede` refuses on it.
    owe_as(backend, line, &holder).map_err(StartCopyError::Unrecorded)?;

    // 2. Already finished: a crash came between the marker and the mark's
    // removal.
    match complete_in(backend, &line.succ, &line.pred_sid) {
        Complete::Present => {
            remove_mark(local, &line.succ.name);
            return Ok(Done {
                entries: 0,
                written: 0,
                already_complete: true,
            });
        }
        Complete::Absent => {}
        Complete::Unread(why) => return Err(failed(why)),
    }

    // 3. P's area holds the whole line's entries only once P's own
    // start-copy is finished (see the module doc).
    if let Some(why) = pred_unfinished(backend, line).map_err(failed)? {
        return Err(StartCopyError::Waiting(why));
    }

    // 4. One listing of each area, and the cap judged on them.
    let source = read::source_at(backend, &line.pred).map_err(failed)?;
    let keys = source.list().map_err(failed)?;
    let held: BTreeSet<String> = read::source_at(backend, &line.succ)
        .and_then(|s| s.list())
        .map_err(failed)?
        .into_iter()
        .collect();
    let nested = format!(
        "{AREA}/{}/{}/{}/{CARRIED}/",
        holder.prefix, holder.name, holder.session_id
    );
    // S's entries under P's segments are copies of P's own, already counted
    // in P's listing.
    let others = held.iter().filter(|k| !k.starts_with(&nested)).count();
    let entries = keys.len() + others;
    if entries > cap {
        return Err(StartCopyError::OverCap { entries, cap });
    }

    // 5. Every accepted entry S doesn't hold yet.
    let listed = Listed {
        inner: source.as_ref(),
        keys,
    };
    // The open state isn't what a copy carries, so P's own entries aren't
    // read for it.
    let standing = Standing {
        receiver: line.pred.name.clone(),
        own: Vec::new(),
        host: backend,
    };
    let copies = read::enumerate(&listed, None, &standing).map_err(failed)?;
    let wanted = carried_entries(&copies);
    let aim = aim_of(line, &holder);
    let mut sender = Sender::new(by);
    let mut written = 0;
    let mut missed: Vec<(String, String)> = Vec::new();
    for entry in &wanted {
        let key = match CopyKey::parse(&entry.key) {
            Ok(key) => key,
            Err(why) => {
                missed.push((entry.key.clone(), why.to_string()));
                continue;
            }
        };
        let plain = Target::carried(
            line.succ.clone(),
            &holder,
            &key.decider_session_id,
            &key.record_id,
        );
        // A plain entry whose carried key S already holds was put by an
        // earlier run: puts are create-only, so it is there as it was.
        if key.suffix.is_none() && plain.as_ref().is_some_and(|t| held.contains(t.key())) {
            continue;
        }
        if late() {
            missed.push((
                entry.key.clone(),
                "the start-copy's deadline passed before it was put".to_string(),
            ));
            continue;
        }
        let built = listed
            .get_copy(&key)
            .and_then(|raw| {
                raw.ok_or_else(|| "it was listed and then couldn't be found".to_string())
            })
            .and_then(|raw| envelope_for(&listed, &key, &raw, &entry.child, line, &holder));
        let (target, bytes) = match built {
            Ok(built) => built,
            Err(why) => {
                missed.push((entry.key.clone(), why));
                continue;
            }
        };
        if key.suffix.is_some() && held.contains(&super::suffixed_key(target.key(), &bytes)) {
            continue;
        }
        match sender.send(Some(&aim), &target, &bytes) {
            Ok(Sent::Delivered(Put::Written { .. } | Put::Suffixed { .. })) => written += 1,
            Ok(Sent::Delivered(Put::Present { .. })) => {}
            Ok(Sent::Refused(why)) => missed.push((
                entry.key.clone(),
                format!("the successor doesn't accept it: {why}"),
            )),
            Err(why) => missed.push((entry.key.clone(), why)),
        }
    }
    if !missed.is_empty() {
        return Err(StartCopyError::Incomplete { failed: missed });
    }

    // 6. The marker only once every entry is in S, then the mark.
    write_complete(backend, line, wanted.len()).map_err(failed)?;
    remove_mark(local, &line.succ.name);
    Ok(Done {
        entries: wanted.len(),
        written,
        already_complete: false,
    })
}

/// The line `succ`'s owed mark names, with S's session id checked against
/// the mark: `Ok(None)` when there is no mark. A mark another session of
/// S's name left is refused and stays.
pub(crate) fn owed_line(backend: &Backend, succ: &str) -> Result<Option<Line>, String> {
    let local = local_of(backend);
    let Some(mark) = read_mark(local, succ)? else {
        return Ok(None);
    };
    let succ_sid = super::session_id_of(backend, succ)?;
    if succ_sid != mark.successor_session_id {
        return Err(format!(
            "the owed start-copy mark for '{}' names session {}, not this one; it is left as it is",
            shown(succ),
            mark.successor_session_id
        ));
    }
    let pred = match backend {
        Backend::Local(_) => Place::new("", mark.pred.clone()),
        Backend::Cloud(_) => Place::new(mark.pred_prefix.clone(), mark.pred.clone()),
    };
    Ok(Some(Line {
        pred,
        pred_sid: mark.pred_session_id,
        succ: StoreReads::new(backend).local_place(succ),
        succ_sid,
    }))
}

/// Finish `succ`'s owed start-copy, if it has one, through `by`.
/// `Ok(None)` when nothing is owed.
pub(crate) fn finish_with(
    backend: &Backend,
    succ: &str,
    by: &mut dyn Deliver,
    late: &dyn Fn() -> bool,
) -> Result<Option<Done>, StartCopyError> {
    if !has_mark(local_of(backend), succ) {
        return Ok(None);
    }
    let line = owed_line(backend, succ)
        .map_err(StartCopyError::Failed)?
        .ok_or_else(|| StartCopyError::Failed("the owed mark vanished as it was read".into()))?;
    run_with(backend, &line, by, late, cap()).map(Some)
}

/// Finish `succ`'s owed start-copy on its tick, warning on stderr when it
/// can't: the tick goes on, and the mark stays for the next one. With no
/// mark this is one `stat` and reads nothing of the predecessor's.
pub(crate) fn resume(backend: &Backend, succ: &str, command: &str) {
    // Owed since `koto init --supersede`: no write of the tick.
    let _older = crate::session::store_context::push_older_writes();
    if let Err(e) = finish_with(backend, succ, &mut Direct(backend), &|| false) {
        warn_owed(command, succ, &e);
    }
}

/// The stderr line for a start-copy left owed.
pub(crate) fn warn_owed(command: &str, succ: &str, e: &StartCopyError) {
    eprintln!(
        "koto: warning: {command}: session {}'s start-copy of its predecessor's decision copies \
         isn't finished: {e}; its next tick or `koto session ensure` runs it again",
        shown(succ)
    );
}
