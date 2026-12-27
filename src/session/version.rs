//! Session version tracking and conflict detection.
//!
//! Each cloud-synced session maintains a `version.json` file that tracks:
//! - `version`: monotonically increasing counter, incremented on every sync push
//! - `last_sync_base`: the remote version observed at the last successful sync
//! - `machine_id`: identifies the machine that last wrote this version
//!
//! Three-way conflict detection compares local version, remote version, and
//! the last known sync base to determine whether a push is safe, whether
//! a pull is needed first, or whether both machines have diverged (conflict).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub use koto_session_reader::session::version::*;

/// Version metadata for a session, persisted as `version.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionVersion {
    /// Monotonically increasing counter, incremented on each sync push.
    pub version: u64,
    /// The remote version that was observed at the last successful sync.
    pub last_sync_base: u64,
    /// Identifier for the machine that last modified this version file.
    pub machine_id: String,
    /// Whether this host sent its record over one of another host that it may
    /// not have read, or was about to: it is saved before the upload, so the
    /// bucket may still have the other host's. Once the bucket has this
    /// host's own, its number and its machine no longer show the other write;
    /// this does, until `koto session resolve` settles it. Only in this
    /// host's file, never in the bucket's record. An older koto drops it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl SessionVersion {
    /// Create a new version starting at 0 (no syncs yet).
    pub fn new(machine_id: String) -> Self {
        Self {
            version: 0,
            last_sync_base: 0,
            machine_id,
            unread: false,
        }
    }

    /// Take this version as its own base when `remote`, the bucket's record,
    /// is this host's at this very version: a PUT went through, and its
    /// answer or the save after it didn't, so the bucket isn't ahead. Not
    /// while something is unread: the record went up over it.
    pub fn recognize_own(&mut self, remote: Option<&SessionVersion>) {
        let own = |r: &SessionVersion| r.version == self.version && r.machine_id == self.machine_id;
        if !self.unread && remote.is_some_and(own) {
            self.last_sync_base = self.version;
        }
    }

    /// Read a `SessionVersion` from a JSON file. Returns `None` if the file
    /// does not exist.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read_to_string(path)
            .with_context(|| format!("reading version file: {}", path.display()))?;
        let version: Self = serde_json::from_str(&data)
            .with_context(|| format!("parsing version file: {}", path.display()))?;
        Ok(Some(version))
    }

    /// Write this version to a JSON file, creating parent directories if
    /// needed. Written beside the file and renamed over it, so a reader
    /// never sees half a record and a writer stopped part way leaves the
    /// old one.
    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if cfg!(debug_assertions) && std::env::var_os(VERSION_SAVE_FAULT_ENV).is_some() {
            anyhow::bail!(
                "writing version file: {}: failed by {}",
                path.display(),
                VERSION_SAVE_FAULT_ENV
            );
        }
        fs::create_dir_all(parent)?;
        let data = serde_json::to_string_pretty(self)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("writing version file: {}", path.display()))?;
        std::io::Write::write_all(&mut tmp, data.as_bytes())
            .with_context(|| format!("writing version file: {}", path.display()))?;
        tmp.persist(path)
            .map_err(|e| e.error)
            .with_context(|| format!("writing version file: {}", path.display()))?;
        Ok(())
    }
}

/// How long a command waits for another koto process on this host to
/// release a session's version lock before it fails as locked: the wait the
/// state log's lock uses.
pub const VERSION_LOCK_WAIT: Duration = Duration::from_secs(10);

/// The environment variable a debug build reads for a shorter
/// [`VERSION_LOCK_WAIT`], in milliseconds, so a test of the refusal doesn't
/// wait ten seconds.
const VERSION_LOCK_WAIT_ENV: &str = "KOTO_TEST_VERSION_LOCK_WAIT_MS";

/// The environment variable that makes a debug build's [`SessionVersion::save`]
/// fail, so a test can reach a failed version save: the save replaces the
/// file by rename, so a read-only record no longer makes it fail.
const VERSION_SAVE_FAULT_ENV: &str = "KOTO_TEST_VERSION_SAVE_FAULT";

fn version_lock_wait() -> Duration {
    if cfg!(debug_assertions) {
        if let Some(ms) = std::env::var(VERSION_LOCK_WAIT_ENV)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            return Duration::from_millis(ms);
        }
    }
    VERSION_LOCK_WAIT
}

/// A session's version lock was held by another process past the bounded
/// wait. Nothing was written or sent under it.
#[derive(Debug)]
pub struct VersionLocked {
    path: PathBuf,
    waited: Duration,
}

impl std::fmt::Display for VersionLocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the session's version record is locked: another koto process holds {} \
             (waited {} ms); nothing was written, run the command again",
            self.path.display(),
            self.waited.as_millis()
        )
    }
}

impl std::error::Error for VersionLocked {}

/// The open lock files this process holds, by path, each with how many
/// [`VersionLock`] guards share it. A `flock` taken twice through two file
/// descriptors in one process waits on itself, so a nested taker shares the
/// outer one's lock instead.
fn held() -> &'static Mutex<HashMap<PathBuf, (fs::File, usize)>> {
    static HELD: OnceLock<Mutex<HashMap<PathBuf, (fs::File, usize)>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// An exclusive hold on a session's version record (`version.lock` beside
/// `version.json`): read the local record, read the bucket's, move the
/// local one, push, and mark it synced, all under one hold, so two commands
/// on this host never interleave those steps. It is the last lock any path
/// takes: after the state log's append lock, the manifest lock and the
/// batch lock. Released when the last guard for the path drops.
#[must_use = "the version lock is released when the guard drops"]
pub struct VersionLock {
    path: PathBuf,
}

impl VersionLock {
    /// Take the version lock in `session_dir`, waiting at most the bounded
    /// wait for another process to release it ([`VersionLocked`] after).
    /// A process already holding it gets another guard on the same hold.
    pub fn acquire(session_dir: &Path) -> Result<Self> {
        let path = session_dir.join("version.lock");
        let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, count)) = held.get_mut(&path) {
            *count += 1;
            return Ok(VersionLock { path });
        }
        fs::create_dir_all(session_dir)
            .with_context(|| format!("creating {}", session_dir.display()))?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening the version lock {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let started = Instant::now();
            if let Err(e) = crate::engine::jsonl_append::lock_exclusive(
                file.as_raw_fd(),
                Some(version_lock_wait()),
                started,
            ) {
                if crate::engine::jsonl_append::lock_timeout(&e).is_some() {
                    return Err(VersionLocked {
                        path,
                        waited: started.elapsed(),
                    }
                    .into());
                }
                return Err(e.context(format!("locking {}", path.display())));
            }
        }
        held.insert(path.clone(), (file, 1));
        Ok(VersionLock { path })
    }
}

impl Drop for VersionLock {
    fn drop(&mut self) {
        let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
        let last = match held.get_mut(&self.path) {
            Some((_, count)) => {
                *count -= 1;
                *count == 0
            }
            None => false,
        };
        if last {
            // Closing the file releases the flock.
            held.remove(&self.path);
        }
    }
}

/// Result of comparing local and remote versions before a sync push.
#[derive(Debug, PartialEq)]
pub enum SyncCheck {
    /// Remote matches last_sync_base: safe to push.
    Safe,
    /// Remote is newer and local hasn't diverged: pull remote first.
    RemoteNewer,
    /// Both local and remote advanced past last_sync_base: conflict.
    Conflict {
        local_version: u64,
        remote_version: u64,
        local_machine: String,
        remote_machine: String,
    },
}

/// Perform three-way conflict detection.
///
/// Arguments:
/// - `local`: the local session version (version=L, last_sync_base=B)
/// - `remote`: the remote session version (version=R), or `None` if no
///   remote version exists (first sync)
///
/// Returns the appropriate `SyncCheck` variant.
pub fn check_sync(local: &SessionVersion, remote: Option<&SessionVersion>) -> SyncCheck {
    let remote = match remote {
        Some(r) => r,
        None => return SyncCheck::Safe, // No remote version means first sync.
    };

    let r = remote.version;
    let l = local.version;
    let b = local.last_sync_base;

    if r <= b && !local.unread {
        // Remote hasn't advanced past our sync base (or regressed). Safe.
        SyncCheck::Safe
    } else if l == b && !local.unread {
        // Remote is newer but we haven't made local changes since last sync.
        SyncCheck::RemoteNewer
    } else {
        // Both sides advanced, or this one went over a write it hasn't
        // read, whatever the numbers say: conflict.
        SyncCheck::Conflict {
            local_version: l,
            remote_version: r,
            local_machine: local.machine_id.clone(),
            remote_machine: remote.machine_id.clone(),
        }
    }
}

/// Format a conflict error message for display.
///
/// With `unread` ([`SessionVersion::unread`]) the numbers prove nothing: the
/// bucket can hold this host's own record at its own number, over a write of
/// another host. The message says so rather than let them be compared. It
/// doesn't promise that nothing is lost: a key that both hosts wrote is one
/// object, and either value can be the one that came last. The other may be
/// left in one machine's copy only, so the copies come before any command.
pub fn conflict_message(
    local_version: u64,
    remote_version: u64,
    local_machine: &str,
    remote_machine: &str,
    unread: bool,
) -> String {
    if unread {
        return format!(
            "session conflict: another machine wrote to this session before a write of this \
             machine had fully reached the bucket. koto stopped here so that nothing more is \
             overwritten unnoticed. Of a context key that both wrote, the bucket has only the \
             value that arrived last. The version numbers don't say which side is newer: \
             local version {} (machine {}), remote version {} (machine {})\n\
             Don't read, write, tick or resolve the session yet: each of these can replace the \
             last copy of a value. Stop everything that uses it, on every machine. Then copy \
             the folder `ctx` in the directory that `koto session dir <name>` prints to a place \
             outside koto's own folders, on every machine that has the session, and save the \
             session's context objects from the bucket too. Only then run \
             `koto session resolve --keep local` or `--keep remote`. The cloud sync guide says \
             more: \
             https://github.com/tsukumogami/koto/blob/main/docs/guides/cloud-sync-setup.md",
            local_version, local_machine, remote_version, remote_machine
        );
    }
    format!(
        "session conflict: local version {} (machine {}), remote version {} (machine {})\n\
         Run `koto session resolve --keep local` or `--keep remote` to resolve.",
        local_version, local_machine, remote_version, remote_machine
    )
}

/// Compute the resolved version after conflict resolution.
/// Sets version to `max(local, remote) + 1` with `last_sync_base` equal to the new version.
/// What is unread stays so until the resolve has sent this version.
pub fn resolved_version(
    local: &SessionVersion,
    remote: &SessionVersion,
    machine_id: &str,
) -> SessionVersion {
    let max_version = std::cmp::max(local.version, remote.version);
    SessionVersion {
        version: max_version + 1,
        last_sync_base: max_version + 1,
        machine_id: machine_id.to_string(),
        unread: local.unread,
    }
}

/// Outcome of applying the strict-prefix rule to a pair of state-file
/// byte streams (local and remote copies of the same session's append-
/// only JSONL log).
///
/// State files are strictly append-only after the header, so byte-prefix
/// comparison on the raw file contents is equivalent to prefix
/// comparison on the event sequence. If one side is a byte-prefix of the
/// other, the longer side is a linear extension of the shorter and can
/// be safely chosen as the winner. Any other divergence indicates two
/// machines appended independent events after a shared base — the
/// classic "both sides advanced" case, which requires human or
/// per-child judgement to reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictPrefixOutcome {
    /// Local and remote bytes are identical. No reconciliation needed.
    Identical,
    /// Remote is a strict byte-prefix of local. Local has extra events;
    /// accept-local (push local to remote) is the trivial resolution.
    AcceptLocal,
    /// Local is a strict byte-prefix of remote. Remote has extra events;
    /// accept-remote (pull remote over local) is the trivial resolution.
    AcceptRemote,
    /// Neither side is a prefix of the other. The logs diverged after a
    /// shared base; auto-reconciliation refuses to pick a winner.
    Conflict,
    /// One or both sides are absent. The caller decides what that means
    /// (typically: accept whichever side exists; `Conflict` when both
    /// are absent is impossible by construction, so this maps to
    /// `Identical`).
    OneSideMissing,
}

/// Classify a pair of state-file byte streams under the strict-prefix
/// rule documented by Decision 12 Q4 in the batch-child-spawning
/// design. See [`StrictPrefixOutcome`] for the return shape.
pub fn strict_prefix_classify(local: Option<&[u8]>, remote: Option<&[u8]>) -> StrictPrefixOutcome {
    match (local, remote) {
        (None, None) => StrictPrefixOutcome::Identical,
        (Some(_), None) | (None, Some(_)) => StrictPrefixOutcome::OneSideMissing,
        (Some(l), Some(r)) => {
            if l == r {
                StrictPrefixOutcome::Identical
            } else if l.len() > r.len() && l.starts_with(r) {
                StrictPrefixOutcome::AcceptLocal
            } else if r.len() > l.len() && r.starts_with(l) {
                StrictPrefixOutcome::AcceptRemote
            } else {
                StrictPrefixOutcome::Conflict
            }
        }
    }
}

/// Generate a machine ID by hashing the hostname.
///
/// Uses the first 8 characters of the SHA-256 hex digest of the hostname.
/// Falls back to "unknown" if the hostname cannot be determined.
pub fn generate_machine_id() -> String {
    let hostname = get_hostname();
    let hash = crate::cache::sha256_hex(hostname.as_bytes());
    hash[..8].to_string()
}

/// Get the system hostname. Falls back to "unknown" on failure.
pub(crate) fn get_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let ret = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if ret == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..len]).to_string();
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(output) = std::process::Command::new("hostname").output() {
            if output.status.success() {
                return String::from_utf8_lossy(&output.stdout).trim().to_string();
            }
        }
    }
    "unknown".to_string()
}

/// The `[machine] name` value in the user-level config file, read directly
/// and never through the user and project merge, so a project's
/// `.koto/config.toml` can't supply it. `None` when the file, the table or
/// the key is absent, or the file can't be read. Never writes.
pub fn user_config_machine_name() -> Option<toml::Value> {
    let path = crate::config::resolve::user_config_path()?;
    if !path.exists() {
        return None;
    }
    let doc = crate::config::resolve::load_toml_value(&path).ok()?;
    doc.get("machine")?.get("name").cloned()
}

/// Pick this machine's name from its sources, in order: the
/// `KOTO_MACHINE_NAME` value, then the user-level `machine.name`, then the
/// hostname coerced by [`coerce_machine_name`]. An empty value counts as
/// unset. A non-empty value that breaks [`validate_machine_name`] is skipped
/// for the next source, with one warning line naming the source (never the
/// value) in the returned list.
pub fn resolve_machine_name(
    env: Option<&str>,
    config: Option<&toml::Value>,
    hostname: &str,
) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    if let Some(name) = env.filter(|n| !n.is_empty()) {
        if validate_machine_name(name).is_ok() {
            return (name.to_string(), warnings);
        }
        warnings.push(format!(
            "warning: KOTO_MACHINE_NAME is not a valid machine name ({}); ignoring it",
            MACHINE_NAME_RULE
        ));
    }
    match config {
        Some(toml::Value::String(name)) if name.is_empty() => {}
        Some(toml::Value::String(name)) if validate_machine_name(name).is_ok() => {
            return (name.clone(), warnings);
        }
        Some(_) => warnings.push(format!(
            "warning: machine.name in the user config file is not a valid machine name ({}); ignoring it",
            MACHINE_NAME_RULE
        )),
        None => {}
    }
    (coerce_machine_name(hostname), warnings)
}

/// The name of this machine, recorded on each session it creates, chosen by
/// [`resolve_machine_name`] from `KOTO_MACHINE_NAME`, the user-level
/// `machine.name` and the hostname. Resolved once per process, so a skipped
/// invalid source warns on stderr once however many sessions it creates.
pub fn machine_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let env = std::env::var("KOTO_MACHINE_NAME").ok();
        let config = user_config_machine_name();
        let (name, warnings) =
            resolve_machine_name(env.as_deref(), config.as_ref(), &get_hostname());
        for warning in warnings {
            eprintln!("{}", warning);
        }
        name
    })
    .clone()
}

/// [`machine_name`] without its warnings, for a caller whose command isn't
/// about the name.
pub fn machine_name_quietly() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let env = std::env::var("KOTO_MACHINE_NAME").ok();
        let config = user_config_machine_name();
        resolve_machine_name(env.as_deref(), config.as_ref(), &get_hostname()).0
    })
    .clone()
}

/// A hostname as a machine name: the part before the first `.`, with every
/// character outside `[A-Za-z0-9._-]` replaced by `-`, cut to
/// [`MACHINE_NAME_MAX`] characters. `unknown` is reserved for sessions that
/// record no machine, so a host of that name becomes `unknown-host`, and an
/// empty hostname becomes `unknown-host` too.
pub fn coerce_machine_name(hostname: &str) -> String {
    let short = hostname.split('.').next().unwrap_or("");
    let name: String = short
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(MACHINE_NAME_MAX)
        .collect();
    if name.is_empty() || name == "unknown" {
        "unknown-host".to_string()
    } else {
        name
    }
}

/// The `machine.id` of the user config file, when it has one. Reads only.
fn configured_machine_id() -> Result<Option<String>> {
    let Some(path) = crate::config::resolve::user_config_path().filter(|path| path.exists()) else {
        return Ok(None);
    };
    let doc = crate::config::resolve::load_toml_value(&path)?;
    let id = doc.get("machine").and_then(|machine| machine.get("id"));
    Ok(id
        .and_then(|id| id.as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_string))
}

/// The id [`get_or_create_machine_id`] would return, without writing it to
/// the config: for a command that may still refuse to write anything.
pub fn machine_id_quietly() -> String {
    configured_machine_id()
        .ok()
        .flatten()
        .unwrap_or_else(generate_machine_id)
}

/// Get or generate the machine ID.
///
/// Reads from the user config file at `~/.koto/config.toml`. If the
/// `machine.id` key is not set, generates a new ID from the hostname hash
/// and writes it to the config.
pub fn get_or_create_machine_id() -> Result<String> {
    use crate::config::resolve::{ensure_koto_dir, load_toml_value, write_toml_value};

    if let Some(id) = configured_machine_id()? {
        return Ok(id);
    }

    // Generate and persist.
    let machine_id = generate_machine_id();
    let koto_dir = ensure_koto_dir()?;
    let config_path = koto_dir.join("config.toml");

    let mut doc = load_toml_value(&config_path)?;
    let table = doc
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("config is not a TOML table"))?;
    let machine = table
        .entry("machine")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let machine_table = machine
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("machine is not a table"))?;
    machine_table.insert("id".to_string(), toml::Value::String(machine_id.clone()));
    write_toml_value(&config_path, &doc)?;

    Ok(machine_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // -- SessionVersion read/write --

    #[test]
    fn save_and_load_version() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("version.json");

        let v = SessionVersion {
            version: 5,
            last_sync_base: 3,
            machine_id: "abc123".to_string(),
            unread: true,
        };
        v.save(&path).unwrap();

        let loaded = SessionVersion::load(&path).unwrap().unwrap();
        assert_eq!(loaded, v);
    }

    #[test]
    fn load_returns_none_for_missing_file() {
        let result = SessionVersion::load(Path::new("/tmp/nonexistent_koto_version.json")).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn new_starts_at_zero() {
        let v = SessionVersion::new("machine1".to_string());
        assert_eq!(v.version, 0);
        assert_eq!(v.last_sync_base, 0);
        assert_eq!(v.machine_id, "machine1");
    }

    #[test]
    fn only_this_hosts_own_record_at_this_version_is_recognized() {
        let record = |version, last_sync_base, machine: &str| SessionVersion {
            version,
            last_sync_base,
            machine_id: machine.to_string(),
            unread: false,
        };
        for (remote, unread, base) in [
            (Some(record(5, 5, "m1")), false, 5),
            (Some(record(5, 5, "m1")), true, 3),
            (Some(record(5, 5, "m2")), false, 3),
            (Some(record(6, 6, "m1")), false, 3),
            (Some(record(4, 4, "m1")), false, 3),
            (None, false, 3),
        ] {
            let mut local = record(5, 3, "m1");
            local.unread = unread;
            local.recognize_own(remote.as_ref());
            assert_eq!(local.last_sync_base, base, "{remote:?}");
        }
    }

    /// A host that went over a write it hasn't read has a conflict with any
    /// record in the bucket, until a resolve has sent its own.
    #[test]
    fn an_unread_write_is_a_conflict_whatever_the_numbers_say() {
        let mut local = SessionVersion::new("m1".to_string());
        local.version = 5;
        local.last_sync_base = 5;
        for version in [4, 5, 6] {
            let mut remote = local.clone();
            remote.version = version;
            local.unread = true;
            let checked = check_sync(&local, Some(&remote));
            assert!(matches!(checked, SyncCheck::Conflict { .. }), "{version}");
            assert!(resolved_version(&local, &remote, "m1").unread);
            local.unread = false;
            assert!(!resolved_version(&local, &remote, "m1").unread);
        }
    }

    /// The record looks as it did before there was anything to note, so an
    /// older koto and the bucket see no new field.
    #[test]
    fn only_a_record_with_something_unread_says_so() {
        let mut local = SessionVersion::new("m1".to_string());
        let old = r#"{"version":0,"last_sync_base":0,"machine_id":"m1"}"#;
        assert_eq!(serde_json::to_string(&local).unwrap(), old);
        assert_eq!(serde_json::from_str::<SessionVersion>(old).unwrap(), local);
        local.unread = true;
        assert!(serde_json::to_string(&local).unwrap().contains("unread"));
    }

    // -- Conflict detection --

    #[test]
    fn check_sync_safe_when_no_remote() {
        let local = SessionVersion::new("m1".to_string());
        assert_eq!(check_sync(&local, None), SyncCheck::Safe);
    }

    #[test]
    fn check_sync_safe_when_remote_equals_base() {
        let local = SessionVersion {
            version: 5,
            last_sync_base: 3,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 3,
            last_sync_base: 3,
            machine_id: "m2".to_string(),
            unread: false,
        };
        assert_eq!(check_sync(&local, Some(&remote)), SyncCheck::Safe);
    }

    #[test]
    fn check_sync_safe_when_remote_less_than_base() {
        let local = SessionVersion {
            version: 5,
            last_sync_base: 4,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 2,
            last_sync_base: 2,
            machine_id: "m2".to_string(),
            unread: false,
        };
        assert_eq!(check_sync(&local, Some(&remote)), SyncCheck::Safe);
    }

    #[test]
    fn check_sync_remote_newer_when_local_unchanged() {
        let local = SessionVersion {
            version: 3,
            last_sync_base: 3,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 5,
            last_sync_base: 5,
            machine_id: "m2".to_string(),
            unread: false,
        };
        assert_eq!(check_sync(&local, Some(&remote)), SyncCheck::RemoteNewer);
    }

    #[test]
    fn check_sync_conflict_when_both_advanced() {
        let local = SessionVersion {
            version: 5,
            last_sync_base: 3,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 6,
            last_sync_base: 6,
            machine_id: "m2".to_string(),
            unread: false,
        };
        assert_eq!(
            check_sync(&local, Some(&remote)),
            SyncCheck::Conflict {
                local_version: 5,
                remote_version: 6,
                local_machine: "m1".to_string(),
                remote_machine: "m2".to_string(),
            }
        );
    }

    // -- Resolution --

    #[test]
    fn resolved_version_uses_max_plus_one() {
        let local = SessionVersion {
            version: 7,
            last_sync_base: 5,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 6,
            last_sync_base: 6,
            machine_id: "m2".to_string(),
            unread: false,
        };
        let resolved = resolved_version(&local, &remote, "m1");
        assert_eq!(resolved.version, 8);
        assert_eq!(resolved.last_sync_base, 8);
        assert_eq!(resolved.machine_id, "m1");
    }

    #[test]
    fn resolved_version_when_remote_is_higher() {
        let local = SessionVersion {
            version: 3,
            last_sync_base: 2,
            machine_id: "m1".to_string(),
            unread: false,
        };
        let remote = SessionVersion {
            version: 10,
            last_sync_base: 10,
            machine_id: "m2".to_string(),
            unread: false,
        };
        let resolved = resolved_version(&local, &remote, "m1");
        assert_eq!(resolved.version, 11);
        assert_eq!(resolved.last_sync_base, 11);
    }

    // -- Conflict message --

    #[test]
    fn conflict_message_includes_versions_and_machines() {
        let msg = conflict_message(7, 6, "a1b2c3", "d4e5f6", false);
        assert!(msg.contains("local version 7"));
        assert!(msg.contains("remote version 6"));
        assert!(msg.contains("machine a1b2c3"));
        assert!(msg.contains("machine d4e5f6"));
        assert!(msg.contains("koto session resolve"));
        assert!(!msg.contains("don't say which side"), "{msg}");
    }

    /// Both numbers and both machines can be the same then.
    #[test]
    fn conflict_message_over_something_unread_says_the_numbers_prove_nothing() {
        let msg = conflict_message(6, 6, "a1b2c3", "a1b2c3", true);
        assert!(
            msg.starts_with("session conflict: another machine wrote"),
            "{msg}"
        );
        assert!(
            msg.contains("stopped here so that nothing more is overwritten"),
            "{msg}"
        );
        assert!(msg.contains("only the value that arrived last"), "{msg}");
        assert!(msg.contains("don't say which side is newer"), "{msg}");
        assert!(msg.contains("koto session resolve"), "{msg}");
    }

    /// A read, a write, a tick or a resolve can each replace the last copy of
    /// a value, so nothing before the copies may advise one.
    #[test]
    fn conflict_message_over_something_unread_has_the_values_copied_first() {
        let msg = conflict_message(6, 6, "a1b2c3", "a1b2c3", true);
        let (before, after) = msg.split_once("Then copy").expect(&msg);
        let warning = "Don't read, write, tick or resolve the session yet: each of these can \
                       replace the last copy of a value.";
        assert!(before.contains(warning), "{msg}");
        assert!(!before.contains("koto session resolve"), "{msg}");
        assert!(!msg.contains("Read the session"), "{msg}");
        let resolve = after.find("koto session resolve --keep").expect(&msg);
        for copied in ["`koto session dir <name>`", "every machine", "the bucket"] {
            let at = after.find(copied).expect(&msg);
            assert!(at < resolve, "{copied}: {msg}");
        }
        assert!(msg.contains("/docs/guides/cloud-sync-setup.md"), "{msg}");
    }

    // -- Version increment --

    #[test]
    fn version_increment_flow() {
        // Simulate a normal sync: start at 0, increment to 1, update base.
        let mut v = SessionVersion::new("m1".to_string());
        assert_eq!(v.version, 0);

        // Sync push: increment version, update base after success.
        v.version += 1;
        v.last_sync_base = v.version;
        assert_eq!(v.version, 1);
        assert_eq!(v.last_sync_base, 1);

        // Another sync.
        v.version += 1;
        v.last_sync_base = v.version;
        assert_eq!(v.version, 2);
        assert_eq!(v.last_sync_base, 2);
    }

    // -- Machine ID generation --

    #[test]
    fn generate_machine_id_is_8_chars() {
        let id = generate_machine_id();
        assert_eq!(id.len(), 8);
        // All hex chars.
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    // -- Strict-prefix reconciliation --

    #[test]
    fn strict_prefix_identical_bytes() {
        let b = b"header\nevt1\nevt2\n";
        assert_eq!(
            strict_prefix_classify(Some(b), Some(b)),
            StrictPrefixOutcome::Identical
        );
    }

    #[test]
    fn strict_prefix_local_extends_remote() {
        let remote = b"header\nevt1\n";
        let local = b"header\nevt1\nevt2\n";
        assert_eq!(
            strict_prefix_classify(Some(local), Some(remote)),
            StrictPrefixOutcome::AcceptLocal
        );
    }

    #[test]
    fn strict_prefix_remote_extends_local() {
        let local = b"header\nevt1\n";
        let remote = b"header\nevt1\nevt2\n";
        assert_eq!(
            strict_prefix_classify(Some(local), Some(remote)),
            StrictPrefixOutcome::AcceptRemote
        );
    }

    #[test]
    fn strict_prefix_true_conflict_neither_is_prefix() {
        let local = b"header\nevtA\n";
        let remote = b"header\nevtB\n";
        assert_eq!(
            strict_prefix_classify(Some(local), Some(remote)),
            StrictPrefixOutcome::Conflict
        );
    }

    #[test]
    fn strict_prefix_equal_length_but_different_is_conflict() {
        // Same length, different content → neither is a prefix of the
        // other (a strict prefix requires len(shorter) < len(longer)).
        let local = b"xxxx";
        let remote = b"yyyy";
        assert_eq!(
            strict_prefix_classify(Some(local), Some(remote)),
            StrictPrefixOutcome::Conflict
        );
    }

    #[test]
    fn strict_prefix_empty_local_full_remote_is_accept_remote() {
        assert_eq!(
            strict_prefix_classify(Some(b""), Some(b"header\n")),
            StrictPrefixOutcome::AcceptRemote
        );
    }

    #[test]
    fn strict_prefix_one_side_missing_reports_missing() {
        assert_eq!(
            strict_prefix_classify(None, Some(b"x")),
            StrictPrefixOutcome::OneSideMissing
        );
        assert_eq!(
            strict_prefix_classify(Some(b"x"), None),
            StrictPrefixOutcome::OneSideMissing
        );
    }

    #[test]
    fn strict_prefix_both_missing_is_identical() {
        assert_eq!(
            strict_prefix_classify(None, None),
            StrictPrefixOutcome::Identical
        );
    }

    #[test]
    fn generate_machine_id_is_deterministic() {
        let id1 = generate_machine_id();
        let id2 = generate_machine_id();
        assert_eq!(id1, id2);
    }

    #[test]
    fn coerce_machine_name_takes_the_short_name_and_replaces_other_characters() {
        assert_eq!(coerce_machine_name("my host_01.example.com"), "my-host_01");
        assert_eq!(coerce_machine_name("build-vm"), "build-vm");
        assert_eq!(coerce_machine_name("unknown"), "unknown-host");
        assert_eq!(coerce_machine_name(""), "unknown-host");
        assert_eq!(coerce_machine_name(&"a".repeat(80)).len(), MACHINE_NAME_MAX);
    }

    fn cfg(name: &str) -> toml::Value {
        toml::Value::String(name.to_string())
    }

    #[test]
    fn machine_name_rule_accepts_up_to_64_and_refuses_the_rest() {
        assert!(validate_machine_name(&"a".repeat(64)).is_ok());
        assert!(validate_machine_name("my-host_01.lab").is_ok());
        assert!(validate_machine_name(&"a".repeat(65)).is_err());
        assert!(validate_machine_name("unknown").is_err());
        assert!(validate_machine_name("").is_err());
        assert!(validate_machine_name("bad name!").is_err());
        assert!(validate_machine_name("caf\u{e9}").is_err());
        let err = validate_machine_name("bad name!").unwrap_err();
        assert!(!err.contains("bad name!"), "{err}");
    }

    #[test]
    fn machine_name_resolves_env_then_config_then_hostname() {
        let host = "my host_01.example.com";
        let c = cfg("cfg-name");
        assert_eq!(
            resolve_machine_name(Some("env-name"), Some(&c), host),
            ("env-name".to_string(), vec![])
        );
        assert_eq!(
            resolve_machine_name(None, Some(&c), host),
            ("cfg-name".to_string(), vec![])
        );
        assert_eq!(
            resolve_machine_name(Some(""), Some(&c), host),
            ("cfg-name".to_string(), vec![])
        );
        assert_eq!(
            resolve_machine_name(None, None, host),
            ("my-host_01".to_string(), vec![])
        );
        assert_eq!(
            resolve_machine_name(None, Some(&cfg("")), host),
            ("my-host_01".to_string(), vec![])
        );
        assert_eq!(
            resolve_machine_name(None, None, "unknown").0,
            "unknown-host"
        );
        assert_eq!(
            resolve_machine_name(None, None, &"h".repeat(80)).0,
            "h".repeat(64)
        );
    }

    #[test]
    fn machine_name_skips_an_invalid_source_with_one_warning() {
        let host = "build-vm.example.com";
        for bad in ["bad name!", "unknown"] {
            let (name, warnings) = resolve_machine_name(Some(bad), Some(&cfg("cfg-name")), host);
            assert_eq!(name, "cfg-name");
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("KOTO_MACHINE_NAME"), "{}", warnings[0]);
            assert!(!warnings[0].contains("bad name!"), "{}", warnings[0]);

            let (name, warnings) = resolve_machine_name(Some(bad), None, host);
            assert_eq!(name, "build-vm");
            assert_eq!(warnings.len(), 1);
        }
        let (name, warnings) = resolve_machine_name(None, Some(&cfg("bad name!")), host);
        assert_eq!(name, "build-vm");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("machine.name"), "{}", warnings[0]);
        let (name, warnings) = resolve_machine_name(None, Some(&toml::Value::Integer(5)), host);
        assert_eq!(name, "build-vm");
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn save_replaces_the_record_whole_and_leaves_no_temporary_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("version.json");
        let mut v = SessionVersion::new("m".to_string());
        v.save(&path).unwrap();
        v.version = 7;
        v.save(&path).unwrap();
        assert_eq!(SessionVersion::load(&path).unwrap(), Some(v));
        let names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["version.json"]);
    }

    #[test]
    fn the_version_lock_is_shared_within_a_process_and_released_by_the_last_guard() {
        let tmp = TempDir::new().unwrap();
        let outer = VersionLock::acquire(tmp.path()).unwrap();
        // A nested taker shares the hold instead of waiting on itself.
        let inner = VersionLock::acquire(tmp.path()).unwrap();
        drop(inner);
        let path = tmp.path().join("version.lock");
        assert!(held().lock().unwrap().contains_key(&path));
        drop(outer);
        assert!(!held().lock().unwrap().contains_key(&path));
    }
}
