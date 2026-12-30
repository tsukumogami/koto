//! What this host last knew of a session's copy in the bucket, so a cloud
//! read whose local copy is current transfers nothing (koto#428).
//!
//! Host-local files in a session's local directory, none of them ever
//! uploaded:
//!
//! - `cloud-sync.json` ([`Stamp`]): the bucket's ETag for the state file and
//!   the length and SHA-256 of the bytes this host last pulled or pushed
//!   under it, the ETag of the remote manifest cached beside it, the tick
//!   that last checked the session, and whether this host knows the copy's
//!   name-index entry to be in the bucket (koto#607).
//! - `cloud-manifest.json`: the remote manifest as the bucket last served
//!   it, valid while the bucket's manifest ETag equals the stamped one.
//! - `cloud-tick.id`: in a session's own directory, the id of the tick now
//!   running it, written when the tick starts. A command the tick runs
//!   reads it through the tick marker it inherits, so every command of one
//!   tick sees the same id without a new variable in its environment.
//! - `cloud-check.json`: the last listing this host made of the session,
//!   with when it was made, which every koto process on the host reuses for
//!   `session.cloud.check_window_secs` (koto#439). A push from this host
//!   removes it.
//! - `cloud-holds-check.json`: in an anchor's directory, when this host last
//!   compared the sessions the anchor holds with the holds pointers in the
//!   bucket, and whether every pointer koto can write was there at the end
//!   ([`crate::session::holds_check`]).
//! - `cloud-holds-earlier.json`: in an anchor's directory, the anchors before
//!   it whose holds pointers this host still has to compare with the bucket
//!   the file names. An empty list says that all of them were. No file, or
//!   one for another bucket, says that koto hasn't looked yet, or that it met
//!   a log it couldn't read.
//! - `cloud-ctx-synced.json` ([`SyncedKeys`]): for each context key, the
//!   hash this host last knew the session's home to hold, so which of two
//!   differing copies moved is read from hashes, not host clocks (koto#524).
//! - `cloud-summary-owed` ([`SUMMARY_OWED_FILE`]): left by a failed
//!   `summary.json` PUT, so the next flush writes the summary for the
//!   stamped bytes, and removed by a PUT that succeeds.
//! - `cloud-ctx-owed.json` ([`OwedKeys`]): the context keys this host holds
//!   whose object the bucket hasn't confirmed, so no manifest koto uploads
//!   names them (koto#646), changed under `cloud-ctx-owed.lock`
//!   ([`OWED_LOCK_FILE`]). Unlike the files above it is not best-effort:
//!   a mark that can't be written fails the write, and a record that
//!   doesn't parse fails the manifest built from it.
//!
//! A read probes the bucket once per session per process: one listing of
//! the session's prefix says whether the migration marker is there and
//! gives the state file's and the manifest's ETags. A conditional GET
//! (`If-None-Match`) would do it in one request too, but rust-s3, built with
//! `fail-on-err`, turns the 304 into an error and retries it after a
//! one-second sleep. The state file is fetched only when its ETag moved
//! since the stamp, or the local file is no longer the stamped bytes; the
//! manifest only when its ETag moved. And a session the current tick has
//! already checked is not probed again in that tick: the tick is the
//! freshness window a command can rely on, and that holds for the tick's own
//! session too while the only change to its local copy is the tick's open
//! batch. Outside a tick, a listing another process on this host made within
//! the check window stands in for a new one.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// File name of the stamp inside a session's local directory.
pub const STAMP_FILE: &str = "cloud-sync.json";

/// File name of the cached remote manifest.
pub const MANIFEST_FILE: &str = "cloud-manifest.json";

/// File name of the running tick's id, in the ticked session's directory.
pub const TICK_FILE: &str = "cloud-tick.id";

/// File name of the last listing this host made of a session.
pub const CHECK_FILE: &str = "cloud-check.json";

/// File name, in an anchor's directory, of the last comparison of its holds
/// pointers with the bucket.
pub const HOLDS_CHECK_FILE: &str = "cloud-holds-check.json";

/// File name, in an anchor's directory, of the names of the anchors before
/// it whose holds pointers weren't all compared yet.
pub const HOLDS_EARLIER_FILE: &str = "cloud-holds-earlier.json";

/// File name of the context hashes this host last synced with a session's
/// home.
pub const SYNCED_FILE: &str = "cloud-ctx-synced.json";

/// File name of the mark a failed `summary.json` PUT leaves: the next flush
/// writes the summary even when the state didn't change, and a PUT that
/// succeeds removes the mark.
pub const SUMMARY_OWED_FILE: &str = "cloud-summary-owed";

/// File name of the context keys whose object the bucket hasn't confirmed
/// ([`OwedKeys`]).
pub const OWED_FILE: &str = "cloud-ctx-owed.json";

/// File name of the lock every change of [`OWED_FILE`] is made under:
/// several koto processes on one host can write one session at once.
pub const OWED_LOCK_FILE: &str = "cloud-ctx-owed.lock";

/// The context keys this host holds whose object the bucket hasn't
/// confirmed, each with the SHA-256 of the bytes owed. A key is marked
/// before its local write on a push that goes up at once, and cleared once
/// the bucket confirms that very copy or the write fails with nothing
/// stored ([`take_back_owed`]), so neither a push from another
/// process between the write and the upload nor a process stopped during
/// the upload can send a manifest naming an object the bucket lacks.
///
/// Not kept per home, as [`SyncedKeys`] is: an entry lives only until the
/// next push that uploads it, and leaving a key out of a new home's
/// manifest until then is the safe direction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedKeys {
    /// Key to lowercase hex SHA-256 of the copy owed.
    #[serde(default)]
    pub keys: std::collections::BTreeMap<String, String>,
}

impl OwedKeys {
    /// The record in `dir`: empty when there is none, an error when it
    /// can't be read or doesn't parse, since reading it as empty would let
    /// a manifest name an object the bucket lacks.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        use anyhow::Context;
        let path = dir.join(OWED_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| {
                format!(
                    "{} doesn't parse; it lists the context keys whose upload the bucket \
                     hasn't confirmed",
                    path.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Whether `key` is owed.
    pub fn owes(&self, key: &str) -> bool {
        self.keys.contains_key(key)
    }
}

/// Record that the bucket hasn't confirmed `key` of the session whose
/// directory is `dir` at `hash`. An error when the record can't be
/// written, or `dir` doesn't exist: the write it precedes must not go on.
///
/// Returns the hash the key was owed at before, for
/// [`take_back_owed`] when that write fails.
///
/// The write is this process's own, and is noted as one
/// ([`crate::session::store_context::note_own_write`]).
/// [`mark_owed_for_push`] marks a key and notes nothing.
pub fn mark_owed(dir: &Path, key: &str, hash: &str) -> anyhow::Result<Option<String>> {
    let before = mark_owed_for_push(dir, key, hash)?;
    crate::session::store_context::note_own_write(dir);
    Ok(before)
}

/// [`mark_owed`] without noting a write: for the push of a copy this host
/// already holds, and before a write that notes itself when it is made.
/// Returns the earlier hash too.
pub fn mark_owed_for_push(dir: &Path, key: &str, hash: &str) -> anyhow::Result<Option<String>> {
    let mut before = None;
    change_owed(dir, |owed| {
        before = owed.keys.insert(key.to_string(), hash.to_string());
    })?;
    Ok(before)
}

/// Undo [`mark_owed`] of `key` at `hash` after the write it preceded
/// changed nothing: the key is owed as it was `before`, or not at all. An
/// entry for another hash, which another writer made since, stays. One for
/// the same hash can't be told apart, so the caller holds the session's
/// version lock from the mark to here, as every context add does. A resolve
/// marks a key whose upload failed without that lock; it fails then, naming
/// the key, and stays to be run again.
pub fn take_back_owed(
    dir: &Path,
    key: &str,
    hash: &str,
    before: Option<&str>,
) -> anyhow::Result<()> {
    if !dir.join(OWED_FILE).exists() {
        return Ok(());
    }
    change_owed(dir, |owed| {
        if owed.keys.get(key).is_some_and(|h| h == hash) {
            match before {
                Some(before) => owed.keys.insert(key.to_string(), before.to_string()),
                None => owed.keys.remove(key),
            };
        }
    })
}

/// Clear `key` from the record in `dir` once the bucket confirmed the copy
/// at `hash`. An entry for another hash (the key was written again since)
/// stays. With no record there is nothing to clear, and no lock is taken:
/// a mark made meanwhile is for a write still to be confirmed.
pub fn clear_owed(dir: &Path, key: &str, hash: &str) -> anyhow::Result<()> {
    if !dir.join(OWED_FILE).exists() {
        return Ok(());
    }
    change_owed(dir, |owed| {
        if owed.keys.get(key).is_some_and(|h| h == hash) {
            owed.keys.remove(key);
        }
    })
}

/// Drop `key` from the record in `dir` whatever its hash: the key was
/// removed here, or never goes up.
pub fn forget_owed(dir: &Path, key: &str) -> anyhow::Result<()> {
    if !dir.join(OWED_FILE).exists() {
        return Ok(());
    }
    change_owed(dir, |owed| {
        owed.keys.remove(key);
    })
}

/// Read, change and write back the record in `dir` under its lock. An
/// empty record is removed rather than written.
fn change_owed(dir: &Path, change: impl FnOnce(&mut OwedKeys)) -> anyhow::Result<()> {
    use anyhow::Context;
    if !dir.is_dir() {
        anyhow::bail!("session directory {} does not exist", dir.display());
    }
    #[cfg(unix)]
    let _lock = crate::session::local::LocalBackend::acquire_flock(&dir.join(OWED_LOCK_FILE))?;
    let mut owed = OwedKeys::load(dir)?;
    let before = owed.clone();
    change(&mut owed);
    if owed == before {
        return Ok(());
    }
    let path = dir.join(OWED_FILE);
    if owed.keys.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(&owed).context("serializing the owed context keys")?;
    write_replacing_strictly(dir, OWED_FILE, &bytes)
        .with_context(|| format!("writing {}", path.display()))
}

/// The hash of each context key this host last knew the session's home to
/// hold: the copy it pushed there, pulled from there, or found there equal
/// to its own. Kept for one home, so a record left from before a rebind
/// moved the home says nothing about the new one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedKeys {
    /// The workspace prefix the hashes were synced with.
    pub home: String,
    /// Key to lowercase hex SHA-256, as the manifest writes it.
    #[serde(default)]
    pub keys: std::collections::BTreeMap<String, String>,
}

impl SyncedKeys {
    /// The record in `dir` for `home`, or an empty one for it when there is
    /// none, it doesn't parse, or it is for another home.
    pub fn load(dir: &Path, home: &str) -> Self {
        std::fs::read(dir.join(SYNCED_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|synced| synced.home == home)
            .unwrap_or_else(|| SyncedKeys {
                home: home.to_string(),
                keys: Default::default(),
            })
    }

    /// The hash of `key` this host last synced with the home.
    pub fn hash(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(String::as_str)
    }
}

/// Record that `home` holds `hash` for each of `keys` in the session whose
/// directory is `dir`, replacing a record for any other home. Best-effort:
/// a record that can't be written only leaves the next read to compare
/// stamps, as before.
pub fn note_synced<'a>(dir: &Path, home: &str, keys: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let mut synced = SyncedKeys::load(dir, home);
    let before = synced.clone();
    for (key, hash) in keys {
        synced.keys.insert(key.to_string(), hash.to_string());
    }
    if synced == before {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(&synced) {
        write_replacing(dir, SYNCED_FILE, &bytes);
    }
}

/// Drop `key` from the record in `dir`, after this host removed it.
pub fn forget_synced(dir: &Path, key: &str) {
    let Some(mut synced) = std::fs::read(dir.join(SYNCED_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SyncedKeys>(&bytes).ok())
    else {
        return;
    };
    if synced.keys.remove(key).is_some() {
        if let Ok(bytes) = serde_json::to_vec(&synced) {
            write_replacing(dir, SYNCED_FILE, &bytes);
        }
    }
}

/// What this host last knew of one session in the bucket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// The bucket key of the state file the stamp is for, so a stamp left in
    /// a directory that moved to another name is never taken for the new
    /// name's.
    pub state_key: String,
    /// The bucket's ETag for the state file, as of the stamped bytes.
    #[serde(default)]
    pub state_etag: Option<String>,
    /// Length of the stamped bytes.
    #[serde(default)]
    pub state_len: u64,
    /// Lowercase hex SHA-256 of the stamped bytes.
    #[serde(default)]
    pub state_sha256: String,
    /// The bucket's ETag for the manifest cached in [`MANIFEST_FILE`].
    #[serde(default)]
    pub manifest_etag: Option<String>,
    /// The tick, by its [`TICK_FILE`] id, in which this host last knew the
    /// bucket to hold the stamped bytes: after a probe found them current,
    /// a pull fetched them, or this host's own push sent them.
    #[serde(default)]
    pub verified_tick: Option<String>,
    /// Whether this host knows the name-index entry for `state_key`'s name
    /// and prefix to be in the bucket ([`crate::session::name_index`]).
    /// Absent from an older release's stamp, which then costs one
    /// idempotent entry PUT on the next push.
    #[serde(default)]
    pub indexed: bool,
}

impl Stamp {
    /// The stamp in `dir`, when there is one that parses.
    pub fn load(dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(dir.join(STAMP_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Whether `dir` holds a stamp file, one that can't be read included.
    pub fn is_there(dir: &Path) -> bool {
        match std::fs::symlink_metadata(dir.join(STAMP_FILE)) {
            Ok(_) => true,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    /// Write the stamp into `dir`, replacing it whole. Best-effort: a stamp
    /// that can't be written only costs the next read a transfer.
    pub fn save(&self, dir: &Path) {
        let Ok(bytes) = serde_json::to_vec(self) else {
            return;
        };
        write_replacing(dir, STAMP_FILE, &bytes);
    }

    /// Whether `bytes` are exactly the stamped bytes.
    pub fn matches(&self, bytes: &[u8]) -> bool {
        bytes.len() as u64 == self.state_len && sha256_hex(bytes) == self.state_sha256
    }

    /// Whether `bytes` are the stamped bytes with more appended: a local log
    /// that has written events since this host last synced it (koto#477).
    pub fn extended_by(&self, bytes: &[u8]) -> bool {
        let len = self.state_len as usize;
        bytes.len() > len && sha256_hex(&bytes[..len]) == self.state_sha256
    }

    /// A stamp for `bytes`, stored under `state_key` with `etag`, keeping the
    /// cached manifest's ETag and whether the copy is indexed when the key
    /// is the same.
    pub fn for_bytes(previous: Option<&Stamp>, state_key: &str, etag: &str, bytes: &[u8]) -> Self {
        let same = previous.filter(|p| p.state_key == state_key);
        Stamp {
            state_key: state_key.to_string(),
            state_etag: Some(etag.to_string()),
            state_len: bytes.len() as u64,
            state_sha256: sha256_hex(bytes),
            manifest_etag: same.and_then(|p| p.manifest_etag.clone()),
            verified_tick: None,
            indexed: same.is_some_and(|p| p.indexed),
        }
    }
}

/// What one listing of a session's prefix says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    /// The session carries a migration marker.
    pub marker: bool,
    /// The bucket's ETag for the state file; `None` when it has none.
    pub state_etag: Option<String>,
    /// The bucket's ETag for the manifest; `None` when it has none.
    pub manifest_etag: Option<String>,
    /// The listing holds a home pointer (`<prefix>/<name>/koto/home`): a
    /// session whose home is another prefix was set to run in a directory
    /// with this one.
    pub pointer: bool,
}

/// One listing of a session, as this host last made it, which other koto
/// processes on the host reuse for the check window (koto#439).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SharedCheck {
    /// The bucket the listing was made in.
    bucket: String,
    /// The state file's bucket key, as the stamp keeps it, so a check left
    /// in a directory that moved to another name is never reused for it.
    state_key: String,
    /// When the listing was made, in milliseconds since the Unix epoch.
    checked_at_ms: u64,
    marker: bool,
    state_etag: Option<String>,
    manifest_etag: Option<String>,
    #[serde(default)]
    pointer: bool,
}

fn now_ms(now: std::time::SystemTime) -> u64 {
    now.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// The listing of the session in `dir` that this host made within `window`
/// before `now`, in `bucket`, for `state_key`. A check stamped after `now`
/// (the clock moved back) is not reused: the window can't be told from it.
pub fn load_check(
    dir: &Path,
    bucket: &str,
    state_key: &str,
    window: std::time::Duration,
    now: std::time::SystemTime,
) -> Option<Probe> {
    if window.is_zero() {
        return None;
    }
    let bytes = std::fs::read(dir.join(CHECK_FILE)).ok()?;
    let check: SharedCheck = serde_json::from_slice(&bytes).ok()?;
    let now = now_ms(now);
    if check.bucket != bucket
        || check.state_key != state_key
        || check.checked_at_ms > now
        || now - check.checked_at_ms >= window.as_millis() as u64
    {
        return None;
    }
    Some(Probe {
        marker: check.marker,
        state_etag: check.state_etag,
        manifest_etag: check.manifest_etag,
        pointer: check.pointer,
    })
}

/// Keep `probe`, the listing just made at `now`, for this host's other
/// processes. Best-effort.
pub fn save_check(
    dir: &Path,
    bucket: &str,
    state_key: &str,
    probe: &Probe,
    now: std::time::SystemTime,
) {
    let check = SharedCheck {
        bucket: bucket.to_string(),
        state_key: state_key.to_string(),
        checked_at_ms: now_ms(now),
        marker: probe.marker,
        state_etag: probe.state_etag.clone(),
        manifest_etag: probe.manifest_etag.clone(),
        pointer: probe.pointer,
    };
    if let Ok(bytes) = serde_json::to_vec(&check) {
        write_replacing(dir, CHECK_FILE, &bytes);
    }
}

/// Drop the shared check of the session in `dir`, after this host changed
/// what the bucket holds for it.
pub fn forget_check(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(CHECK_FILE));
}

/// When this host last compared an anchor's holds pointers with the bucket
/// ([`HOLDS_CHECK_FILE`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HoldsCheck {
    /// The bucket the comparison was made with.
    bucket: String,
    /// When it ended, in milliseconds since the Unix epoch.
    checked_at_ms: u64,
    /// Whether every pointer koto can write was there at the end. It says
    /// nothing about a session koto passes over, such as one whose header
    /// can't be read or records no prefix.
    complete: bool,
}

/// How long ago the anchor in `dir` was last compared with `bucket`, and
/// whether that comparison was complete. `None` when there was none, when
/// its record can't be read, or when it is stamped after `now` (the clock
/// moved back): then nothing says how old it is.
pub fn load_holds_check(
    dir: &Path,
    bucket: &str,
    now: std::time::SystemTime,
) -> Option<(std::time::Duration, bool)> {
    let bytes = std::fs::read(dir.join(HOLDS_CHECK_FILE)).ok()?;
    let check: HoldsCheck = serde_json::from_slice(&bytes).ok()?;
    if check.bucket != bucket {
        return None;
    }
    let age = now_ms(now).checked_sub(check.checked_at_ms)?;
    Some((std::time::Duration::from_millis(age), check.complete))
}

/// Keep that the anchor in `dir` was compared with `bucket` at `now`.
/// Best-effort: without the record the next comparison is due at once.
pub fn save_holds_check(dir: &Path, bucket: &str, complete: bool, now: std::time::SystemTime) {
    let check = HoldsCheck {
        bucket: bucket.to_string(),
        checked_at_ms: now_ms(now),
        complete,
    };
    if let Ok(bytes) = serde_json::to_vec(&check) {
        write_replacing(dir, HOLDS_CHECK_FILE, &bytes);
    }
}

/// Make the next comparison of the anchor in `dir` due at once.
pub fn forget_holds_check(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(HOLDS_CHECK_FILE));
}

/// The anchors before another whose comparison is still to be completed
/// ([`HOLDS_EARLIER_FILE`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EarlierAnchors {
    /// The bucket they are still to be compared with.
    bucket: String,
    anchors: Vec<String>,
}

/// The anchors before the one in `dir` whose comparison with `bucket` is
/// still to be completed; empty once all of them were. `None` when there is
/// no such list, one for another bucket, or one that can't be read: koto
/// hasn't looked yet which anchors came before, or met a log it couldn't
/// read.
pub fn load_earlier_anchors(dir: &Path, bucket: &str) -> Option<Vec<String>> {
    let bytes = std::fs::read(dir.join(HOLDS_EARLIER_FILE)).ok()?;
    let list: EarlierAnchors = serde_json::from_slice(&bytes).ok()?;
    (list.bucket == bucket).then_some(list.anchors)
}

/// Keep `names` as the list [`load_earlier_anchors`] reads for `bucket`, an
/// empty one too, in the place of one for another bucket. Best-effort.
pub fn save_earlier_anchors(dir: &Path, bucket: &str, names: &[String]) {
    let list = EarlierAnchors {
        bucket: bucket.to_string(),
        anchors: names.to_vec(),
    };
    if let Ok(bytes) = serde_json::to_vec(&list) {
        write_replacing(dir, HOLDS_EARLIER_FILE, &bytes);
    }
}

/// Mark the session in `dir` as owing its summary ([`SUMMARY_OWED_FILE`]).
/// Best-effort.
pub fn mark_summary_owed(dir: &Path) {
    if dir.is_dir() {
        let _ = std::fs::write(dir.join(SUMMARY_OWED_FILE), b"");
    }
}

/// Whether the session in `dir` owes its summary.
pub fn summary_owed(dir: &Path) -> bool {
    dir.join(SUMMARY_OWED_FILE).exists()
}

/// Clear the mark [`mark_summary_owed`] left in `dir`, if any.
pub fn clear_summary_owed(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(SUMMARY_OWED_FILE));
}

/// An ETag as a header or a listing gives it, without its quotes.
pub fn normalize_etag(etag: &str) -> String {
    etag.trim().trim_matches('"').to_string()
}

/// The cached remote manifest's bytes in `dir`.
pub fn load_manifest(dir: &Path) -> Option<Vec<u8>> {
    std::fs::read(dir.join(MANIFEST_FILE)).ok()
}

/// Cache the remote manifest's bytes in `dir`. Best-effort.
pub fn save_manifest(dir: &Path, bytes: &[u8]) {
    write_replacing(dir, MANIFEST_FILE, bytes);
}

/// Start a tick of the session whose directory is `dir`: write a new id for
/// it, which every command the tick runs reads. Best-effort: with no id, a
/// command probes as it would outside a tick.
///
/// Built for this module's tests alone: a tick writes the id it minted
/// (`CloudBackend::begin_tick`), never a fresh one.
#[cfg(test)]
pub fn begin_tick(dir: &Path) {
    write_tick_id(dir, &new_tick_id());
}

/// A new tick id: this process's id and the time, unique per tick.
pub fn new_tick_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{}-{}", std::process::id(), nanos)
}

/// Write `id` as the id of the tick running the session whose directory is
/// `dir`. Best-effort: with no id, a command probes as it would outside a
/// tick.
pub fn write_tick_id(dir: &Path, id: &str) {
    write_replacing(dir, TICK_FILE, id.as_bytes());
}

/// The id of the tick running the session whose directory is `dir`.
pub fn tick_id(dir: &Path) -> Option<String> {
    let id = std::fs::read_to_string(dir.join(TICK_FILE)).ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Write `name` in `dir` through a temporary file renamed into place, so a
/// reader never sees it half written. Failures are ignored.
fn write_replacing(dir: &Path, name: &str, bytes: &[u8]) {
    if !dir.is_dir() {
        return;
    }
    let tmp = dir.join(format!(".{}.{}.tmp", name, std::process::id()));
    if std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, dir.join(name)))
        .is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// [`write_replacing`] for a file whose write must not fail silently.
fn write_replacing_strictly(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{}.{}.tmp", name, std::process::id()));
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, dir.join(name)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_owed_mark_is_left_and_cleared_only_in_an_existing_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!summary_owed(dir.path()));
        mark_summary_owed(dir.path());
        assert!(summary_owed(dir.path()));
        assert!(dir.path().join(SUMMARY_OWED_FILE).exists());
        clear_summary_owed(dir.path());
        assert!(!summary_owed(dir.path()));
        clear_summary_owed(dir.path());

        let gone = dir.path().join("gone");
        mark_summary_owed(&gone);
        assert!(!gone.exists(), "no directory is made for the mark");
    }

    #[test]
    fn a_stamp_round_trips_and_matches_only_its_bytes() {
        let dir = tempfile::TempDir::new().unwrap();
        let stamp = Stamp::for_bytes(None, "p/wf/koto-wf.state.jsonl", "abc", b"hello");
        stamp.save(dir.path());
        let loaded = Stamp::load(dir.path()).unwrap();
        assert_eq!(loaded, stamp);
        assert!(loaded.matches(b"hello"));
        assert!(!loaded.matches(b"hellO"));
        assert!(!loaded.matches(b"hello!"));
    }

    #[test]
    fn a_new_stamp_keeps_the_manifest_etag_only_for_the_same_key() {
        let mut old = Stamp::for_bytes(None, "k", "e1", b"a");
        old.manifest_etag = Some("m1".to_string());
        assert_eq!(
            Stamp::for_bytes(Some(&old), "k", "e2", b"b").manifest_etag,
            Some("m1".to_string())
        );
        assert_eq!(
            Stamp::for_bytes(Some(&old), "other", "e2", b"b").manifest_etag,
            None
        );
    }

    #[test]
    fn an_older_stamp_without_the_index_flag_loads_unindexed() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(STAMP_FILE),
            br#"{"state_key":"p/wf/koto-wf.state.jsonl","state_etag":"e1","state_len":5,"state_sha256":"x","manifest_etag":null,"verified_tick":null}"#,
        )
        .unwrap();
        let loaded = Stamp::load(dir.path()).expect("an older stamp still loads");
        assert_eq!(loaded.state_etag.as_deref(), Some("e1"));
        assert!(!loaded.indexed);
    }

    #[test]
    fn a_new_stamp_keeps_the_index_flag_only_for_the_same_key() {
        let mut old = Stamp::for_bytes(None, "k", "e1", b"a");
        assert!(!old.indexed, "no previous stamp");
        old.indexed = true;
        assert!(Stamp::for_bytes(Some(&old), "k", "e2", b"b").indexed);
        assert!(!Stamp::for_bytes(Some(&old), "other", "e2", b"b").indexed);
        assert!(!Stamp::for_bytes(None, "k", "e2", b"b").indexed);
    }

    #[test]
    fn a_synced_record_is_kept_per_home_and_drops_a_removed_key() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(SyncedKeys::load(dir.path(), "p1").hash("k"), None);
        note_synced(dir.path(), "p1", [("k", "h1"), ("j", "h2")]);
        assert_eq!(SyncedKeys::load(dir.path(), "p1").hash("k"), Some("h1"));
        // Another home's record says nothing of this one.
        assert_eq!(SyncedKeys::load(dir.path(), "p2").hash("k"), None);
        forget_synced(dir.path(), "k");
        let synced = SyncedKeys::load(dir.path(), "p1");
        assert_eq!(synced.hash("k"), None);
        assert_eq!(synced.hash("j"), Some("h2"));
        // A sync with a new home replaces the old home's record.
        note_synced(dir.path(), "p2", [("j", "h3")]);
        assert_eq!(SyncedKeys::load(dir.path(), "p1").hash("j"), None);
        assert_eq!(SyncedKeys::load(dir.path(), "p2").hash("j"), Some("h3"));
    }

    #[test]
    fn an_owed_record_round_trips_and_clears_only_the_confirmed_copy() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(OwedKeys::load(dir.path()).unwrap(), OwedKeys::default());
        mark_owed(dir.path(), "a.md", "h1").unwrap();
        mark_owed(dir.path(), "b.md", "h2").unwrap();
        let owed = OwedKeys::load(dir.path()).unwrap();
        assert!(owed.owes("a.md") && owed.owes("b.md"));
        assert_eq!(owed.keys["a.md"], "h1");

        // The key was written again since: the older copy's confirmation
        // leaves the newer one owed.
        mark_owed(dir.path(), "a.md", "h3").unwrap();
        clear_owed(dir.path(), "a.md", "h1").unwrap();
        assert!(OwedKeys::load(dir.path()).unwrap().owes("a.md"));
        clear_owed(dir.path(), "a.md", "h3").unwrap();
        assert!(!OwedKeys::load(dir.path()).unwrap().owes("a.md"));

        // Forgetting ignores the hash, and an empty record leaves no file.
        forget_owed(dir.path(), "b.md").unwrap();
        assert_eq!(OwedKeys::load(dir.path()).unwrap(), OwedKeys::default());
        assert!(!dir.path().join(OWED_FILE).exists());
        forget_owed(dir.path(), "b.md").unwrap();
        clear_owed(dir.path(), "b.md", "h2").unwrap();
    }

    #[test]
    fn an_owed_mark_into_a_missing_directory_is_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let gone = dir.path().join("gone");
        assert!(mark_owed(&gone, "a.md", "h").is_err());
        assert!(!gone.exists(), "no directory is made for the mark");
    }

    #[test]
    fn an_owed_record_that_does_not_parse_is_an_error_not_an_empty_one() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join(OWED_FILE), b"{not json").unwrap();
        let e = OwedKeys::load(dir.path()).unwrap_err();
        assert!(format!("{e:#}").contains(OWED_FILE), "{e:#}");
        assert!(mark_owed(dir.path(), "a.md", "h").is_err());
        assert_eq!(
            std::fs::read(dir.path().join(OWED_FILE)).unwrap(),
            b"{not json",
            "a record that doesn't parse is left as it is"
        );
    }

    #[test]
    fn etags_lose_their_quotes() {
        assert_eq!(normalize_etag("\"abc\""), "abc");
        assert_eq!(normalize_etag(" abc "), "abc");
    }

    #[test]
    fn a_tick_id_is_new_per_tick_and_absent_before_one() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(tick_id(dir.path()), None);
        begin_tick(dir.path());
        let first = tick_id(dir.path()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        begin_tick(dir.path());
        assert_ne!(tick_id(dir.path()).unwrap(), first);
    }

    #[test]
    fn nothing_is_written_into_a_missing_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let gone = dir.path().join("gone");
        Stamp::default().save(&gone);
        begin_tick(&gone);
        assert!(!gone.exists());
    }

    #[test]
    fn a_shared_check_is_reused_only_inside_its_window_for_its_session() {
        use std::time::{Duration, SystemTime};
        let dir = tempfile::TempDir::new().unwrap();
        let probe = Probe {
            marker: false,
            state_etag: Some("s1".into()),
            manifest_etag: Some("m1".into()),
            pointer: true,
        };
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let window = Duration::from_secs(5);
        save_check(
            dir.path(),
            "https://b",
            "p/wf/koto-wf.state.jsonl",
            &probe,
            at,
        );
        let load = |bucket: &str, key: &str, window: Duration, now: SystemTime| {
            load_check(dir.path(), bucket, key, window, now)
        };
        let key = "p/wf/koto-wf.state.jsonl";
        let later = |ms: u64| at + Duration::from_millis(ms);
        assert_eq!(
            load("https://b", key, window, later(4_999)),
            Some(probe.clone())
        );
        assert_eq!(
            load("https://b", key, window, later(5_000)),
            None,
            "the window passed"
        );
        assert_eq!(
            load("https://b", key, Duration::ZERO, later(0)),
            None,
            "a window of 0"
        );
        assert_eq!(
            load("https://other", key, window, later(0)),
            None,
            "another bucket"
        );
        assert_eq!(
            load("https://b", "p/x/koto-x.state.jsonl", window, later(0)),
            None
        );
        assert_eq!(
            load("https://b", key, window, at - Duration::from_secs(1)),
            None,
            "a check stamped after now"
        );
        forget_check(dir.path());
        assert_eq!(load("https://b", key, window, later(0)), None, "forgotten");
    }

    #[test]
    fn only_a_key_marked_before_its_write_is_noted_as_one() {
        use crate::session::store_context::{forget_own_writes_for_test, wrote};
        let dir = tempfile::tempdir().unwrap();
        forget_own_writes_for_test();
        mark_owed_for_push(dir.path(), "a.md", "h").unwrap();
        assert!(!wrote(dir.path()));
        mark_owed(dir.path(), "a.md", "h").unwrap();
        assert!(wrote(dir.path()));
    }
}
