//! Anchors: one koto session per agent session, which every session the
//! agent session opens or ticks names in a held-by link
//! (DESIGN-session-retention.md, Decision 2).
//!
//! An anchor is an ordinary session in the store whose header carries
//! `kind: "anchor"`. Its one-state template never finishes and is embedded
//! in koto, so an anchor never depends on the template cache or a plugin
//! path. `koto session anchor open` creates or continues it, and every open
//! appends an `anchor_started` event. `koto init` and `koto next` read
//! `KOTO_ANCHOR` and write a held-by link to it in the session they opened
//! or ticked, plus a throttled `anchor_activity` event in the anchor.
//!
//! The anchor for harness session `S` is `anchor-<S>`. An anchor that reads
//! closed by an observed close, or that was migrated, gets a successor,
//! `anchor-<S>-s2`, `-s3` and so on, holding a dispatched-by link to the one
//! before it. A `/clear`, which gives the agent session a new id, and a
//! resume under a new id open a new anchor linked to its predecessor.
//!
//! An observed close never writes into the anchor: it writes a separate
//! close session, `<anchor>-closed` (`kind: "anchor-close"`), staged under
//! [`STAGING_PREFIX`] and renamed into place so no reader sees a partial
//! one. [`close_check`] is the one place that decides whether an anchor
//! reads closed.
//!
//! Everything here reads the local store directly when it scans (no pull,
//! no lock), and writes through the store's own methods.

use std::io::{BufRead, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::engine::types::{
    generate_session_id, iso8601_at, now_iso8601, AnchorActivity, AnchorOrigin, AnchorStarted,
    Event, EventPayload, OriginUnrecorded, SessionKind, StateFileHeader, ANCHOR_STARTED,
};
use crate::session::cloud::CloudBackend;
use crate::session::context::ContextStore;
use crate::session::context_log::{added_event, append_to_session_best_effort, WRITER_KOTO};
use crate::session::links::{self, LinkHints, LinkKind};
use crate::session::local::LocalBackend;
use crate::session::origin::{logged_origin, LoggedOrigin};
use crate::session::{state_file_name, SessionBackend, SessionError};

/// The anchor's embedded template: one state that never finishes.
pub const ANCHOR_TEMPLATE: &str = include_str!("anchor_template.md");

/// The close session's embedded template: its initial state is terminal.
pub const ANCHOR_CLOSE_TEMPLATE: &str = include_str!("anchor_close_template.md");

/// The compiled bytes of this build's [`ANCHOR_TEMPLATE`], exactly as an
/// anchor this build opens records them (its header's `template_hash` is
/// their SHA-256). `koto session import` uses them for an anchor whose
/// template this host's cache doesn't hold, since no anchor's template ever
/// reaches the cache.
pub fn compiled_anchor_template() -> anyhow::Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("koto-anchor.md");
    std::fs::write(&source, ANCHOR_TEMPLATE)?;
    let (artifact, _) = crate::cache::compile_cached_into(&source, dir.path(), true)?;
    Ok(std::fs::read(artifact)?)
}

/// Every anchor's name starts with this.
pub const ANCHOR_PREFIX: &str = "anchor-";

/// A close session is its anchor's name plus this.
pub const CLOSED_SUFFIX: &str = "-closed";

/// Reserved prefix of a close session being staged in the session
/// directory. No session name can start with a dot, so listing, prune and
/// every other walk of the store already pass these by; [`sweep_staging`]
/// removes a leftover one once it is older than [`STAGING_SWEEP_AGE`].
pub use koto_session_reader::source::STAGING_PREFIX;

/// How old a staging entry must be before a close sweeps it. A fresher one
/// may be a close still in progress.
pub const STAGING_SWEEP_AGE: Duration = Duration::from_secs(10 * 60);

/// The anchor's observed marker: the key whose reap closes it.
pub const OBSERVED_KEY: &str = "koto/anchor/observed";

/// The close session's record of what it closes.
pub const CLOSE_RECORD_KEY: &str = "koto/anchor-close";

/// The variable naming the running agent session's anchor. The held-by
/// links and activity events are read from this one only, never
/// `KOTO_DISPATCHER_ANCHOR`, which only `koto session anchor open` reads,
/// as its dispatcher when `--dispatched-by` isn't given.
pub const ANCHOR_ENV: &str = "KOTO_ANCHOR";

/// The idle period's environment override, over the `retention.idle_period`
/// setting in the project and user files.
pub const IDLE_PERIOD_ENV: &str = crate::config::retention::ENV_IDLE_PERIOD;

/// The idle period when nothing sets one.
pub const DEFAULT_IDLE_PERIOD: Duration = Duration::from_secs(7 * 86_400);

/// How long after a `/clear` the start hook keeps copying the
/// predecessor's marker with `observe --inherit`.
pub const INHERIT_WINDOW: Duration = Duration::from_secs(180);

/// The lock file, in the directory of a family's first anchor, that every
/// open and observe of the family holds.
const FAMILY_LOCK_FILE: &str = ".anchor-open.lock";

/// Hex characters kept from a SHA-256 digest of the process token or the
/// transcript path.
const DIGEST_HEX_LEN: usize = 32;

/// A successor opened because its predecessor read closed.
pub const REASON_CLOSED: &str = "closed";
/// A successor opened because its predecessor was migrated.
pub const REASON_MIGRATED: &str = "migrated";
/// A new anchor after a resume under a new id, linked through a hint.
pub const REASON_RESUME: &str = "resume";
/// A new anchor after a `/clear`, linked through the process token.
pub const REASON_CLEAR: &str = "clear";

/// A caller's mistake: a malformed id, key or name, or a name held by a
/// session that isn't an anchor. The CLI exits 2 on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorRefusal(pub String);

impl std::fmt::Display for AnchorRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AnchorRefusal {}

fn refuse<T>(message: impl Into<String>) -> anyhow::Result<T> {
    Err(AnchorRefusal(message.into()).into())
}

/// Whether `value` matches `^[A-Za-z0-9_-]{1,128}$`, the pattern harness
/// session ids and reap keys share with the start hook and niwa.
pub fn valid_token(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Whether `name` ends in a successor suffix, `-s<n>`.
fn successor_suffix(name: &str) -> Option<u32> {
    let (_, n) = name.rsplit_once("-s")?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) || n.starts_with('0') {
        return None;
    }
    n.parse().ok().filter(|n| *n >= 2)
}

/// Check a harness session id for `open`: the shared pattern, and no
/// ending that would make the anchor's name read as a close session or a
/// successor.
pub fn validate_harness_session(id: &str) -> Result<(), AnchorRefusal> {
    if !valid_token(id) {
        return Err(AnchorRefusal(format!(
            "harness session id '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
            preview(id)
        )));
    }
    if id.ends_with(CLOSED_SUFFIX) {
        return Err(AnchorRefusal(format!(
            "harness session id '{id}' ends in '{CLOSED_SUFFIX}', which names a close session"
        )));
    }
    if successor_suffix(id).is_some() {
        return Err(AnchorRefusal(format!(
            "harness session id '{id}' ends in '-s<n>', which names a successor anchor"
        )));
    }
    Ok(())
}

fn preview(value: &str) -> String {
    value.chars().take(64).collect()
}

/// The anchor for harness session `harness`.
pub fn anchor_name(harness: &str) -> String {
    format!("{ANCHOR_PREFIX}{harness}")
}

/// The `n`th successor of the family whose first anchor is `base`.
pub fn successor_name(base: &str, n: u32) -> String {
    format!("{base}-s{n}")
}

/// The close session of `anchor`.
pub fn close_name(anchor: &str) -> String {
    format!("{anchor}{CLOSED_SUFFIX}")
}

/// The first anchor of the family `anchor` belongs to: the name with any
/// successor suffix removed.
pub fn family_base(anchor: &str) -> &str {
    match successor_suffix(anchor) {
        Some(n) => &anchor[..anchor.len() - format!("-s{n}").len()],
        None => anchor,
    }
}

/// A SHA-256 prefix of `value`, so a process token or transcript path is
/// never stored in clear text.
pub fn digest(value: &str) -> String {
    let mut hex = crate::cache::sha256_hex(value.as_bytes());
    hex.truncate(DIGEST_HEX_LEN);
    hex
}

/// The idle period, which sets the activity throttle: `retention.idle_period`
/// as the configuration resolves it (`KOTO_RETENTION_IDLE_PERIOD`, then the
/// project file, then the user file), when it parses as a non-zero
/// duration, and [`DEFAULT_IDLE_PERIOD`] otherwise. A malformed value, or a
/// configuration that fails to load, never fails a command that reads it:
/// the throttle is the only reader here, and the retention engine reads the
/// same setting and refuses a malformed one where it judges.
pub fn idle_period() -> Duration {
    let raw = match crate::config::resolve::load_config() {
        Ok(config) => config
            .retention
            .effective("retention.idle_period")
            .map(str::to_string),
        Err(_) => std::env::var(IDLE_PERIOD_ENV).ok(),
    };
    raw.and_then(|v| crate::session::duration::parse_age(v.trim()))
        .filter(|d| !d.is_zero())
        .unwrap_or(DEFAULT_IDLE_PERIOD)
}

// ---------------------------------------------------------------------
// Reading anchors
// ---------------------------------------------------------------------

/// The sessions directory `store` keeps its sessions in.
pub(crate) fn base_dir<S: SessionBackend + ?Sized>(store: &S) -> PathBuf {
    let probe = store.session_dir("x");
    probe.parent().map(Path::to_path_buf).unwrap_or(probe)
}

fn state_path<S: SessionBackend + ?Sized>(store: &S, name: &str) -> PathBuf {
    store.session_dir(name).join(state_file_name(name))
}

/// The header of `name`'s local state file, read straight from the file.
fn local_header<S: SessionBackend + ?Sized>(store: &S, name: &str) -> Option<StateFileHeader> {
    if crate::discover::validate_workflow_name(name).is_err() {
        return None;
    }
    crate::engine::persistence::read_header(&state_path(store, name)).ok()
}

/// What `name`'s header says it is, or `None` when it has no readable
/// local header.
pub fn kind_of<S: SessionBackend + ?Sized>(store: &S, name: &str) -> Option<SessionKind> {
    local_header(store, name).map(|h| h.session_kind())
}

/// Whether `name` is an anchor in the local store.
pub fn is_anchor<S: SessionBackend + ?Sized>(store: &S, name: &str) -> bool {
    kind_of(store, name) == Some(SessionKind::Anchor)
}

/// The `anchor_started` payloads in the state file at `path`, oldest
/// first, and whether the log holds a `session_imported` event. Only the
/// lines that can hold either are parsed.
fn scan_log(path: &Path) -> Option<(Vec<AnchorStarted>, bool)> {
    let file = std::fs::File::open(path).ok()?;
    let mut started = Vec::new();
    let mut imported = false;
    for line in std::io::BufReader::new(file).lines().skip(1) {
        let Ok(line) = line else { break };
        if line.contains("\"session_imported\"") {
            imported = true;
            continue;
        }
        if !line.contains(ANCHOR_STARTED) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if value.get("type").and_then(|t| t.as_str()) != Some(ANCHOR_STARTED) {
            continue;
        }
        if let Some(payload) = value.get("payload") {
            if let Ok(p) = serde_json::from_value::<AnchorStarted>(payload.clone()) {
                started.push(p);
            }
        }
    }
    Some((started, imported))
}

/// The `anchor_started` payloads `anchor` holds, oldest first.
pub fn started_events<S: SessionBackend + ?Sized>(store: &S, anchor: &str) -> Vec<AnchorStarted> {
    scan_log(&state_path(store, anchor))
        .map(|(s, _)| s)
        .unwrap_or_default()
}

/// What an anchor's log says of an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenedFor {
    /// The anchor was opened for it.
    It,
    /// The anchor was only opened for others.
    Others,
    /// The log can't be read, or names no agent session in the lines that
    /// can, or a line that can't be read may name this one.
    Unknown,
}

/// Whether `anchor`'s log names `harness` as an agent session it was opened
/// or continued for. [`started_events`] can't tell: it skips the lines it
/// can't read, and one of those may name `harness`.
pub fn opened_for<S: SessionBackend + ?Sized>(store: &S, anchor: &str, harness: &str) -> OpenedFor {
    let Ok(log) = std::fs::read(state_path(store, anchor)) else {
        return OpenedFor::Unknown;
    };
    let (mut others, mut unread) = (false, false);
    let lines = log.split(|b| *b == b'\n').skip(1);
    for line in lines.filter(|l| !l.is_empty()) {
        let Ok(event) = serde_json::from_slice::<serde_json::Value>(line) else {
            unread = true;
            continue;
        };
        if event["type"] != ANCHOR_STARTED {
            continue;
        }
        match event["payload"]["harness_session"].as_str() {
            Some(named) if named == harness => return OpenedFor::It,
            Some(named) if !named.is_empty() => others = true,
            _ => unread = true,
        }
    }
    if others && !unread {
        OpenedFor::Others
    } else {
        OpenedFor::Unknown
    }
}

/// The predecessor `anchor`'s own `anchor_started` recorded when it was
/// created, with the reason it was opened.
pub fn recorded_predecessor<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
) -> Option<(String, Option<String>)> {
    started_events(store, anchor)
        .into_iter()
        .find_map(|s| s.predecessor.map(|p| (p, s.reason)))
}

/// What this host's copy of an anchor's log says about the anchor before it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Before {
    /// There is no log of that name here.
    NotHere,
    /// The log can't be read, or not as far as the event that opened the
    /// anchor, or that event names something that is no session name: it
    /// isn't known which one came before, if any.
    Unknown,
    /// It succeeded none.
    First,
    After(String),
}

/// The anchor `anchor` succeeded, by the first `anchor_started` of its log.
/// That is the event the anchor was created with, and no later one names a
/// predecessor: only a continue appends one ([`open_locked`]).
/// [`recorded_predecessor`] says `None` for a log that can't be read as
/// well, where this one tells the two apart.
pub(crate) fn before<S: SessionBackend + ?Sized>(store: &S, anchor: &str) -> Before {
    if crate::discover::validate_workflow_name(anchor).is_err() {
        return Before::NotHere;
    }
    let file = match std::fs::File::open(state_path(store, anchor)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Before::NotHere,
        Err(_) => return Before::Unknown,
    };
    for line in std::io::BufReader::new(file).lines().skip(1) {
        let Ok(event) = line
            .map_err(drop)
            .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).map_err(drop))
        else {
            return Before::Unknown;
        };
        if event["type"] != ANCHOR_STARTED {
            continue;
        }
        let Ok(started) = serde_json::from_value::<AnchorStarted>(event["payload"].clone()) else {
            return Before::Unknown;
        };
        return match started.predecessor {
            None => Before::First,
            // The caller builds a path from the name.
            Some(name) if crate::discover::validate_workflow_name(&name).is_err() => {
                Before::Unknown
            }
            Some(name) => Before::After(name),
        };
    }
    Before::Unknown
}

/// Whether `anchor` was migrated: its log holds a `session_imported`
/// event, so it is a copy carried here from another store.
fn is_migrated<S: SessionBackend + ?Sized>(store: &S, anchor: &str) -> bool {
    scan_log(&state_path(store, anchor))
        .map(|(_, imported)| imported)
        .unwrap_or(false)
}

/// The observed marker an anchor holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedMarker {
    pub v: u32,
    pub key: String,
    pub at: String,
}

/// `anchor`'s observed marker, when it holds one the manifest lists and
/// whose key passes [`valid_token`].
pub fn read_marker<S: ContextStore + ?Sized>(store: &S, anchor: &str) -> Option<ObservedMarker> {
    store.meta(anchor, OBSERVED_KEY)?;
    let bytes = store.get(anchor, OBSERVED_KEY).ok()?;
    if bytes.len() > links::MAX_LINK_BODY_BYTES {
        return None;
    }
    let marker: ObservedMarker = serde_json::from_slice(&bytes).ok()?;
    valid_token(&marker.key).then_some(marker)
}

/// Write `key` as `anchor`'s observed marker, through koto's writer.
fn write_marker<S: ContextStore + SessionBackend>(
    store: &S,
    anchor: &str,
    key: &str,
) -> anyhow::Result<()> {
    let marker = ObservedMarker {
        v: 1,
        key: key.to_string(),
        at: now_iso8601(),
    };
    let content = serde_json::to_vec(&marker)?;
    store.add_with_writer(anchor, OBSERVED_KEY, &content, WRITER_KOTO)?;
    append_to_session_best_effort(
        store,
        anchor,
        &added_event(OBSERVED_KEY, &content, WRITER_KOTO),
    );
    Ok(())
}

/// The record a close session holds under [`CLOSE_RECORD_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseRecord {
    pub v: u32,
    pub anchor: String,
    pub anchor_session_id: String,
    pub kind: String,
    pub key: String,
    pub at: String,
}

/// What [`close_check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseCheck {
    /// `<anchor>-closed` is a valid record of an observed close.
    Closed,
    /// No close session exists, or `anchor` isn't an anchor.
    Open,
    /// A close session exists and fails a rule, named here. It reads as
    /// not closed.
    Tainted(String),
}

impl CloseCheck {
    pub fn is_closed(&self) -> bool {
        matches!(self, CloseCheck::Closed)
    }
}

/// The one check that decides whether `anchor` reads closed by an observed
/// close. `<anchor>-closed` counts only when its header has
/// `kind: "anchor-close"`, its name is `<anchor>-closed`, the manifest
/// lists its record, the record names `anchor` with `anchor_session_id`
/// equal to the anchor's header id, and the record's key equals the
/// anchor's observed marker. Anything else is [`CloseCheck::Tainted`].
pub fn close_check<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
) -> CloseCheck {
    checked_close_record(store, anchor).0
}

/// [`close_check`], plus the close record when it counts. The retention
/// engine reads the record's `at` as the instant the anchor closed.
pub fn checked_close_record<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
) -> (CloseCheck, Option<CloseRecord>) {
    let Some(anchor_header) = local_header(store, anchor) else {
        return (CloseCheck::Open, None);
    };
    if anchor_header.session_kind() != SessionKind::Anchor {
        return (CloseCheck::Open, None);
    }
    let closed = close_name(anchor);
    if crate::discover::validate_workflow_name(&closed).is_err()
        || !state_path(store, &closed).exists()
    {
        return (CloseCheck::Open, None);
    }
    let taint = |why: &str| (CloseCheck::Tainted(why.to_string()), None);
    let Some(header) = local_header(store, &closed) else {
        return taint("the close session's header can't be read");
    };
    if header.session_kind() != SessionKind::AnchorClose {
        return taint("the close session's header has no kind \"anchor-close\"");
    }
    if header.workflow != closed {
        return taint("the close session's header names another session");
    }
    if store.meta(&closed, CLOSE_RECORD_KEY).is_none() {
        return taint("the close session's manifest doesn't list its record");
    }
    let record = store
        .get(&closed, CLOSE_RECORD_KEY)
        .ok()
        .filter(|b| b.len() <= links::MAX_LINK_BODY_BYTES)
        .and_then(|b| serde_json::from_slice::<CloseRecord>(&b).ok());
    let Some(record) = record else {
        return taint("the close record can't be read");
    };
    if record.anchor != anchor {
        return taint("the close record names another anchor");
    }
    if anchor_header.session_id.is_empty() || record.anchor_session_id != anchor_header.session_id {
        return taint("the close record's anchor_session_id isn't the anchor's id");
    }
    match read_marker(store, anchor) {
        Some(marker) if marker.key == record.key => (CloseCheck::Closed, Some(record)),
        Some(_) => taint("the close record's key isn't the anchor's observed marker"),
        None => taint("the anchor holds no observed marker"),
    }
}

/// The current anchor of the family whose first anchor is `base`: the
/// highest suffix contiguous from `-s2` whose dispatched-by link names the
/// one before it, or `base` itself.
pub fn current_of_family<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    base: &str,
) -> String {
    let mut current = base.to_string();
    let mut n = 2;
    loop {
        let next = successor_name(base, n);
        if !is_anchor(store, &next)
            || !store.ctx_exists(&next, &links::link_key(LinkKind::DispatchedBy, &current))
        {
            return current;
        }
        current = next;
        n += 1;
    }
}

/// Every anchor in the local store, by name.
fn list_anchors(base: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with(ANCHOR_PREFIX) && !n.ends_with(CLOSED_SUFFIX))
        .filter(|n| crate::discover::validate_workflow_name(n).is_ok())
        .collect();
    names.sort();
    names
}

// ---------------------------------------------------------------------
// Creating sessions from the embedded templates
// ---------------------------------------------------------------------

/// Compile `template` into `name`'s session directory and create the
/// session with `kind` in its header and `extra` after the initial
/// transition, in one atomic create.
fn create_kind_session<S: SessionBackend + ?Sized>(
    store: &S,
    name: &str,
    template: &str,
    kind: &str,
    execution_dir: Option<PathBuf>,
    extra: Vec<EventPayload>,
) -> Result<StateFileHeader, SessionError> {
    create_marked_session(store, name, template, kind, execution_dir, extra, false)
}

/// [`create_kind_session`], with `holds_recorded` in the header when
/// `holds_recorded` is true: the mark of an anchor opened as `new` or as a
/// successor by a build whose [`hold`] records holds pointers.
fn create_marked_session<S: SessionBackend + ?Sized>(
    store: &S,
    name: &str,
    template: &str,
    kind: &str,
    execution_dir: Option<PathBuf>,
    extra: Vec<EventPayload>,
    holds_recorded: bool,
) -> Result<StateFileHeader, SessionError> {
    let session_dir = store.create(name).map_err(SessionError::Other)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-template-")
        .suffix(".md")
        .tempfile_in(&session_dir)
        .map_err(SessionError::Io)?;
    tmp.write_all(template.as_bytes())
        .and_then(|_| tmp.flush())
        .map_err(SessionError::Io)?;
    let (artifact, hash) = crate::cache::compile_cached_into(tmp.path(), &session_dir, true)
        .map_err(SessionError::Other)?;
    drop(tmp);
    let compiled: crate::template::types::CompiledTemplate = std::fs::read_to_string(&artifact)
        .map_err(anyhow::Error::from)
        .and_then(|c| serde_json::from_str(&c).map_err(anyhow::Error::from))
        .map_err(SessionError::Other)?;

    let ts = now_iso8601();
    let mut header: StateFileHeader = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "workflow": name,
        "template_hash": hash,
        "created_at": ts,
    }))
    .map_err(|e| SessionError::Other(e.into()))?;
    header.session_id = generate_session_id();
    header.template_name = Some(compiled.name.clone()).filter(|n| !n.is_empty());
    // Record the store this process created the session on, as `koto init`
    // does, so the store guard refuses a later write to it from a process
    // on another store. Without it the no-origin rule let every anchor verb
    // through from anywhere. Read after `create` so the store's base
    // directory canonicalizes as a later reader's will; the anchor path is
    // the workspace the open named, else where the process runs.
    header.origin = store.store_identity().and_then(|identity| {
        let anchor = execution_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())?;
        Some(crate::engine::types::SessionOrigin {
            anchor,
            store: identity,
            pointers: Vec::new(),
        })
    });
    header.execution_dir = execution_dir;
    header.kind = Some(kind.to_string());
    header.holds_recorded = holds_recorded.then_some(true);

    let relative = artifact
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut payloads = vec![
        EventPayload::WorkflowInitialized {
            template_path: relative,
            variables: Default::default(),
            spawn_entry: None,
            machine: Some(crate::session::version::machine_name()),
        },
        EventPayload::Transitioned {
            from: None,
            to: compiled.initial_state.clone(),
            condition_type: "auto".to_string(),
            skip_if_matched: None,
            context_assignments: None,
            vars_matched: None,
        },
    ];
    payloads.extend(extra);
    let events = payloads
        .into_iter()
        .enumerate()
        .map(|(i, payload)| Event {
            seq: i as u64 + 1,
            timestamp: ts.clone(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        })
        .collect();
    store.init_state_file(name, header.clone(), events)?;
    Ok(header)
}

// ---------------------------------------------------------------------
// The family lock
// ---------------------------------------------------------------------

/// An exclusive `flock` on a family's lock file, released on drop.
pub struct FamilyLock {
    _file: std::fs::File,
}

/// Take the lock `open` and `observe` take for `anchor`'s family, so a
/// change to the anchor's dispatcher record reads and appends without
/// another change, or an open, running in between. Released on drop. The
/// lock isn't reentrant: a caller holding it must not take it again.
pub fn lock_anchor<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
) -> anyhow::Result<FamilyLock> {
    lock_family(store, family_base(anchor))
}

/// The path of the lock file [`lock_anchor`] locks for `anchor`.
#[cfg(test)]
pub fn anchor_lock_path<S: SessionBackend + ?Sized>(store: &S, anchor: &str) -> PathBuf {
    store
        .session_dir(family_base(anchor))
        .join(FAMILY_LOCK_FILE)
}

/// Take [`lock_anchor`]'s lock for `anchor`, waiting at most `wait` for
/// another holder to let it go. `Ok(None)` when the wait ran out.
pub fn lock_anchor_within<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    wait: Duration,
) -> anyhow::Result<Option<FamilyLock>> {
    let file = open_family_lock(store, family_base(anchor))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let deadline = std::time::Instant::now() + wait;
        loop {
            // SAFETY: the descriptor belongs to `file`, which outlives the call.
            let ret = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if ret == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(err).context("failed to lock the anchor");
            }
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    #[cfg(not(unix))]
    let _ = wait;
    Ok(Some(FamilyLock { _file: file }))
}

fn open_family_lock<S: SessionBackend + ?Sized>(
    store: &S,
    base: &str,
) -> anyhow::Result<std::fs::File> {
    let dir = store.create(base)?;
    let path = dir.join(FAMILY_LOCK_FILE);
    crate::engine::atomic_fs::reject_symlink(&path)?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("failed to open the anchor lock {}", path.display()))
}

fn lock_family<S: SessionBackend + ?Sized>(store: &S, base: &str) -> anyhow::Result<FamilyLock> {
    let file = open_family_lock(store, base)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: the descriptor belongs to `file`, which outlives the call.
        let ret = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if ret != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("failed to lock the anchor family '{base}'"));
        }
    }
    Ok(FamilyLock { _file: file })
}

// ---------------------------------------------------------------------
// open
// ---------------------------------------------------------------------

/// Where an agent session's start came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Startup,
    Resume,
    Compact,
    Clear,
    Other,
}

impl Source {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "startup" => Source::Startup,
            "resume" => Source::Resume,
            "compact" => Source::Compact,
            "clear" => Source::Clear,
            "other" => Source::Other,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Startup => "startup",
            Source::Resume => "resume",
            Source::Compact => "compact",
            Source::Clear => "clear",
            Source::Other => "other",
        }
    }
}

// ---------------------------------------------------------------------
// origin
// ---------------------------------------------------------------------

/// The longest dispatcher value koto considers; a longer one is malformed.
/// Today the link key's own length rule already refuses every value this
/// long, so the bound changes no outcome; it is checked first so the
/// contract the start hook relies on (it cuts at this size) doesn't hang on
/// the link rule staying as it is.
pub const MAX_DISPATCHER_BYTES: usize = 256;

/// The most characters of a dispatcher value an `unrecorded` origin keeps.
const NAMED_PREVIEW_CHARS: usize = 64;

/// Every reason an `unrecorded` origin can give is one of these fixed
/// texts. None of them carries a value from the caller or the store: a
/// store's error can hold endpoints or fragments of credentials, so it is
/// never written into the record.
pub const ORIGIN_MALFORMED: &str = "malformed: not an anchor name";
/// The value names the anchor being opened, or its family's first anchor.
pub const ORIGIN_SELF: &str = "self: names this anchor";
/// The dispatched-by link write failed after the anchor was created.
pub const ORIGIN_LINK_FAILED: &str = "link write failed: store error";

/// What an open's dispatcher value is, decided once and never refused.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Dispatcher {
    /// No value, or an empty one.
    Absent,
    /// A value that can be a dispatched-by link's peer.
    Valid(String),
    /// Anything else, kept only as its [`named_preview`].
    Malformed(String),
}

impl Dispatcher {
    fn classify(raw: Option<&str>) -> Self {
        match raw {
            None | Some("") => Dispatcher::Absent,
            Some(v)
                if v.len() <= MAX_DISPATCHER_BYTES
                    && links::validate_peer(LinkKind::DispatchedBy, v).is_ok() =>
            {
                Dispatcher::Valid(v.to_string())
            }
            Some(v) => Dispatcher::Malformed(named_preview(v)),
        }
    }

    /// The dispatcher for anchor `name` of the family `base`, when it is a
    /// valid name other than either.
    fn peer_for(&self, name: &str, base: &str) -> Option<&str> {
        match self {
            Dispatcher::Valid(d) if d != name && d != base => Some(d),
            _ => None,
        }
    }

    /// The origin anchor `name` of the family `base` records at creation.
    fn origin_for(&self, name: &str, base: &str) -> AnchorOrigin {
        match self {
            Dispatcher::Absent => AnchorOrigin::NoDispatcher,
            Dispatcher::Malformed(named) => AnchorOrigin::Unrecorded {
                named: named.clone(),
                reason: ORIGIN_MALFORMED.to_string(),
            },
            Dispatcher::Valid(d) if d == name || d == base => AnchorOrigin::Unrecorded {
                named: named_preview(d),
                reason: ORIGIN_SELF.to_string(),
            },
            Dispatcher::Valid(d) => AnchorOrigin::Dispatched {
                dispatcher: d.clone(),
            },
        }
    }
}

/// What an `unrecorded` origin keeps of a dispatcher value. A value made
/// only of plain-name characters (letters, digits, `.`, `_`, `-`) is kept
/// as its first [`NAMED_PREVIEW_CHARS`] characters. Any other value, which
/// includes every value holding a control character, a newline, a quote or
/// a space, is kept as a SHA-256 prefix and its length in bytes, never as
/// text, so a value can't put a forged `anchor=` line or a terminal escape
/// in the record or in what a reader prints.
pub fn named_preview(value: &str) -> String {
    let plain = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        value.chars().take(NAMED_PREVIEW_CHARS).collect()
    } else {
        format!("sha256:{} ({} bytes)", digest(value), value.len())
    }
}

/// One `koto session anchor open`.
#[derive(Debug, Clone)]
pub struct OpenRequest {
    pub harness_session: String,
    pub source: Source,
    /// The process token, `<host>:<pid>:<epoch-start>`.
    pub process: Option<String>,
    /// The dispatcher value exactly as the caller gave it. An open never
    /// refuses over it: a valid name is recorded as `dispatched`, anything
    /// else as `unrecorded` with a fixed reason.
    pub dispatched_by: Option<String>,
    /// The dispatcher's workspace prefix in the shared bucket, as the
    /// caller resolved it (`--dispatcher-prefix`, else
    /// `KOTO_DISPATCHER_PREFIX`, else the anchor's own prefix). Recorded
    /// on the creating event beside a dispatcher that is recorded, when it
    /// has the shape of a prefix; otherwise dropped, never refused.
    pub dispatcher_prefix: Option<String>,
    pub observed_key: Option<String>,
    pub workspace: Option<PathBuf>,
    /// The harness's transcript path.
    pub transcript_path: Option<String>,
    /// `--record-authority`: the authority this start was handed, the
    /// `KOTO_AUTHORITY` value (empty when unset), recorded in the anchor the
    /// open resolves to. `None` leaves the anchor's record as it is.
    pub authority: Option<String>,
    /// The workspace prefix of the cloud store the open writes to, `None`
    /// for a local store. With it, an open creating an anchor with a
    /// recorded dispatcher marks the anchor's children pointer owed before
    /// it creates the anchor, so an open cut off before it writes the
    /// pointer leaves the pointer for the next command to write
    /// (koto#985). The write that follows the open clears the mark.
    pub pointer_prefix: Option<String>,
}

/// What an open did to the anchor it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    New,
    Continued,
    Reopened,
    Successor,
}

impl Opened {
    pub fn as_str(self) -> &'static str {
        match self {
            Opened::New => "new",
            Opened::Continued => "continued",
            Opened::Reopened => "reopened",
            Opened::Successor => "successor",
        }
    }
}

/// The result of an open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOutcome {
    pub anchor: String,
    pub opened: Opened,
    pub observed: bool,
    /// After a `/clear` that found its predecessor: the predecessor.
    pub previous: Option<String>,
    /// After such a `/clear`: until when the start hook keeps copying the
    /// predecessor's marker.
    pub inherit_until: Option<String>,
    /// The origin the open recorded, when it created the anchor: the one
    /// its `anchor_started` carries, or `unrecorded` when the dispatched-by
    /// link write then failed. `None` on a continue.
    pub origin: Option<AnchorOrigin>,
}

/// The process start a token carries, `<host>:<pid>:<epoch-start>`, as a
/// time. `None` when its last field isn't whole seconds.
fn token_start(token: &str) -> Option<SystemTime> {
    let (_, secs) = token.rsplit_once(':')?;
    let secs: u64 = secs.parse().ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// The file work [`find_clear_predecessor`] did: directory listings,
/// metadata reads, files opened and bytes read.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ClearScanIo {
    pub listings: usize,
    pub stats: usize,
    pub opens: usize,
    pub bytes: usize,
}

#[cfg(test)]
thread_local! {
    /// The clear scan's file work on this thread, for the test that bounds
    /// the scan by what it reads rather than by how long it takes.
    pub(crate) static CLEAR_SCAN_IO: std::cell::Cell<ClearScanIo> = const {
        std::cell::Cell::new(ClearScanIo { listings: 0, stats: 0, opens: 0, bytes: 0 })
    };
}

fn count_clear_scan(listings: usize, stats: usize, opens: usize, bytes: usize) {
    #[cfg(test)]
    CLEAR_SCAN_IO.with(|c| {
        let io = c.get();
        c.set(ClearScanIo {
            listings: io.listings + listings,
            stats: io.stats + stats,
            opens: io.opens + opens,
            bytes: io.bytes + bytes,
        });
    });
    // A non-test build counts nothing; this keeps the arguments used there.
    let _ = (listings, stats, opens, bytes);
}

/// The anchor a `/clear` continues from: among the anchors under `base`
/// whose log changed since the process start in `token`, the one created
/// last of those with an `anchor_started` that carries the token's digest.
///
/// "Created last" goes by the time each log records for the event that
/// created its anchor. The file's own time only narrows the search: a resume
/// or a correction of an older anchor writes to its log too, and doesn't
/// make it the latest. A token with no readable start time finds nothing.
/// Nor does a search that can't tell: two anchors created at the same time,
/// or a log changed since the start that can't be read. The new anchor's
/// `anchor_started` then has the source `clear` and no predecessor, which
/// `koto session origin` reports as not known.
///
/// Every listing, metadata read and log read here goes through
/// `count_clear_scan`: a test bounds the scan by those counts, so a new
/// file call belongs there too.
pub fn find_clear_predecessor(base: &Path, token: &str) -> Option<String> {
    let start = token_start(token)?;
    let want = digest(token);
    let entries = std::fs::read_dir(base).ok()?;
    count_clear_scan(1, 0, 0, 0);
    let mut latest: Option<(SystemTime, String)> = None;
    let mut tied = false;
    for entry in entries {
        let entry = entry.ok()?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with(ANCHOR_PREFIX) || name.ends_with(CLOSED_SUFFIX) {
            continue;
        }
        if crate::discover::validate_workflow_name(&name).is_err() {
            continue;
        }
        let path = entry.path().join(state_file_name(&name));
        count_clear_scan(0, 1, 0, 0);
        let modified = match std::fs::metadata(&path) {
            Ok(meta) => meta.modified().ok()?,
            // No log, so no anchor: a directory being created or removed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        if modified < start {
            continue;
        }
        let mut text = String::new();
        let read = std::fs::File::open(&path).and_then(|mut f| f.read_to_string(&mut text));
        count_clear_scan(0, 0, 1, text.len());
        match read {
            Ok(_) => {}
            // Removed since it was listed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
        let mut lines = text.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next()?).ok()?;
        if header.get("kind").and_then(|k| k.as_str()) != Some(SessionKind::ANCHOR)
            || !text.contains(&want)
        {
            continue;
        }
        let mut carries = false;
        let mut created = None;
        for line in lines.filter(|l| l.contains(ANCHOR_STARTED)) {
            // Stricter than the ties in `origin.rs` on purpose: in a log that
            // already holds this process's digest, a last start still being
            // written ends the search too, since naming nobody is better than
            // guessing. Cut off before the digest, it leaves the log out
            // above, like one that never named this process.
            let event: serde_json::Value = serde_json::from_str(line).ok()?;
            if event.get("type").and_then(|t| t.as_str()) != Some(ANCHOR_STARTED) {
                continue;
            }
            let field = |at: &str| event.pointer(at).and_then(|v| v.as_str());
            carries |= field("/payload/process") == Some(want.as_str());
            if created.is_none() && field("/payload/opened")? != "continued" {
                created = Some(crate::engine::wake::parse_rfc3339_millis(field(
                    "/timestamp",
                )?)?);
            }
        }
        if !carries {
            continue;
        }
        let created = created?;
        match &latest {
            Some((at, _)) if created < *at => {}
            Some((at, _)) if created == *at => tied = true,
            _ => {
                latest = Some((created, name));
                tied = false;
            }
        }
    }
    latest.filter(|_| !tied).map(|(_, name)| name)
}

/// The predecessor of a resume under a new id, through hints only: the
/// newest anchor whose `anchor_started` recorded the transcript path's
/// digest, or else the current anchor of the family whose harness id is
/// the transcript path's stem.
fn find_resume_predecessor<S: ContextStore + SessionBackend + ?Sized>(
    store: &S,
    harness: &str,
    transcript: &str,
) -> Option<String> {
    let base = base_dir(store);
    let want = digest(transcript);
    let mut matches: Vec<(SystemTime, String)> = list_anchors(&base)
        .into_iter()
        .filter(|name| is_anchor(store, name))
        .filter(|name| {
            started_events(store, name)
                .iter()
                .any(|s| s.transcript.as_deref() == Some(want.as_str()))
        })
        .map(|name| {
            let modified = std::fs::metadata(state_path(store, &name))
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (modified, name)
        })
        .collect();
    matches.sort_by(|a, b| b.cmp(a));
    if let Some((_, name)) = matches.into_iter().next() {
        return Some(name);
    }
    let stem = Path::new(transcript).file_stem()?.to_str()?;
    if stem == harness || validate_harness_session(stem).is_err() {
        return None;
    }
    let family = anchor_name(stem);
    if !is_anchor(store, &family) {
        return None;
    }
    let recorded = started_events(store, &family)
        .iter()
        .any(|s| s.harness_session == stem);
    recorded.then(|| current_of_family(store, &family))
}

/// Whether a missing first anchor `base` existed before: its close session
/// or a successor is still there, or the start is one that only an
/// existing agent session makes (a compaction, or a resume of the same
/// conversation). A compaction or same-id resume with no anchor can also
/// be the first open on a host that never ran the hook before; it reads
/// `reopened` then, which changes the label and nothing else.
fn existed_before<S: SessionBackend + ?Sized>(store: &S, base: &str, req: &OpenRequest) -> bool {
    if state_path(store, &close_name(base)).exists()
        || state_path(store, &successor_name(base, 2)).exists()
    {
        return true;
    }
    match req.source {
        Source::Compact => true,
        Source::Resume => {
            req.transcript_path
                .as_deref()
                .and_then(|t| Path::new(t).file_stem().and_then(|s| s.to_str()))
                == Some(req.harness_session.as_str())
        }
        _ => false,
    }
}

/// The next free successor name after `current` in `base`'s family.
fn next_successor<S: SessionBackend + ?Sized>(store: &S, base: &str, current: &str) -> String {
    let mut n = if current == base {
        2
    } else {
        successor_suffix(current).map_or(2, |n| n + 1)
    };
    loop {
        let name = successor_name(base, n);
        if !store.session_dir(&name).exists() {
            return name;
        }
        n += 1;
    }
}

/// Open or continue the anchor for `req.harness_session`, under the
/// family's lock. Never reads `KOTO_ANCHOR`.
pub fn open<S: ContextStore + SessionBackend>(
    store: &S,
    req: &OpenRequest,
) -> anyhow::Result<OpenOutcome> {
    validate_harness_session(&req.harness_session)?;
    if let Some(k) = &req.observed_key {
        if !valid_token(k) {
            return refuse(format!(
                "--observed-key '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
                preview(k)
            ));
        }
    }
    let base = anchor_name(&req.harness_session);
    if let Some(kind) = kind_of(store, &base) {
        if kind != SessionKind::Anchor {
            return refuse(format!(
                "session '{base}' exists and isn't an anchor; koto won't open an anchor under its \
                 name"
            ));
        }
    } else if state_path(store, &base).exists() {
        return refuse(format!(
            "session '{base}' exists and its header can't be read; koto won't open an anchor \
             under its name"
        ));
    }
    let _lock = lock_family(store, &base)?;
    let outcome = open_locked(store, req, base)?;
    if let Some(raw) = &req.authority {
        record_start_authority(store, &outcome.anchor, raw, req.source);
    }
    Ok(outcome)
}

/// The body of [`open`], run under the family's lock: continue the anchor
/// family `base` names, or create its first anchor or a successor.
fn open_locked<S: ContextStore + SessionBackend>(
    store: &S,
    req: &OpenRequest,
    base: String,
) -> anyhow::Result<OpenOutcome> {
    let dispatcher = Dispatcher::classify(req.dispatched_by.as_deref());
    let mut started = AnchorStarted {
        source: req.source.as_str().to_string(),
        harness_session: req.harness_session.clone(),
        opened: String::new(),
        process: req.process.as_deref().map(digest),
        workspace: req
            .workspace
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        transcript: req.transcript_path.as_deref().map(digest),
        predecessor: None,
        reason: None,
        dispatched_by: None,
        dispatcher_prefix: None,
        origin: None,
    };

    if store.exists(&base) {
        let current = current_of_family(store, &base);
        let reason = if close_check(store, &current).is_closed() {
            Some(REASON_CLOSED)
        } else if is_migrated(store, &current) {
            Some(REASON_MIGRATED)
        } else {
            None
        };
        if let Some(reason) = reason {
            let name = next_successor(store, &base, &current);
            started.opened = Opened::Successor.as_str().to_string();
            started.predecessor = Some(current.clone());
            started.reason = Some(reason.to_string());
            let origin = create_anchor(
                store,
                &name,
                &base,
                req,
                &dispatcher,
                started,
                Some(&current),
                None,
            )?;
            return Ok(OpenOutcome {
                observed: read_marker(store, &name).is_some(),
                anchor: name,
                opened: Opened::Successor,
                previous: None,
                inherit_until: None,
                origin: Some(origin),
            });
        }
        // A continue: the event records the inherited dispatcher when it is
        // a valid one, and neither an origin nor a link is written; the
        // creating event's origin stands. A link to the dispatcher that
        // event names, lost when its open was cut off, is
        // [`repair_dispatcher_link`]'s to write.
        started.opened = Opened::Continued.as_str().to_string();
        started.dispatched_by = dispatcher.peer_for(&current, &base).map(str::to_string);
        store.append_event(
            &current,
            &EventPayload::AnchorStarted(started),
            &now_iso8601(),
        )?;
        if let Some(key) = &req.observed_key {
            if read_marker(store, &current).is_none() {
                write_marker(store, &current, key)?;
            }
        }
        return Ok(OpenOutcome {
            observed: read_marker(store, &current).is_some(),
            anchor: current,
            opened: Opened::Continued,
            previous: None,
            inherit_until: None,
            origin: None,
        });
    }

    let predecessor = match (req.source, &req.process, &req.transcript_path) {
        (Source::Clear, Some(token), _) => {
            find_clear_predecessor(&base_dir(store), token).map(|p| (p, REASON_CLEAR))
        }
        (Source::Resume, _, Some(transcript)) => {
            find_resume_predecessor(store, &req.harness_session, transcript)
                .map(|p| (p, REASON_RESUME))
        }
        _ => None,
    };
    if let Some((pred, reason)) = predecessor {
        started.opened = Opened::Successor.as_str().to_string();
        started.predecessor = Some(pred.clone());
        started.reason = Some(reason.to_string());
        // Only a `/clear` copies the predecessor's marker: a resume hint can
        // be wrong, so a resume successor takes a marker only from its own
        // environment or its own watcher.
        let inherited = if reason == REASON_CLEAR {
            read_marker(store, &pred).map(|m| m.key)
        } else {
            None
        };
        let origin = create_anchor(
            store,
            &base,
            &base,
            req,
            &dispatcher,
            started,
            Some(&pred),
            inherited,
        )?;
        let clear = reason == REASON_CLEAR;
        return Ok(OpenOutcome {
            observed: read_marker(store, &base).is_some(),
            anchor: base,
            opened: Opened::Successor,
            previous: clear.then(|| pred.clone()),
            inherit_until: clear.then(|| iso8601_at(SystemTime::now() + INHERIT_WINDOW)),
            origin: Some(origin),
        });
    }

    let opened = if existed_before(store, &base, req) {
        Opened::Reopened
    } else {
        Opened::New
    };
    started.opened = opened.as_str().to_string();
    let origin = create_anchor(store, &base, &base, req, &dispatcher, started, None, None)?;
    Ok(OpenOutcome {
        observed: read_marker(store, &base).is_some(),
        anchor: base,
        opened,
        previous: None,
        inherit_until: None,
        origin: Some(origin),
    })
}

/// Create the anchor `name`, of the family whose first anchor is `base`,
/// with its first `anchor_started` carrying its origin, then its
/// dispatched-by links (to `predecessor` and to the caller's dispatcher)
/// and its observed marker: `--observed-key` first, else `inherited`.
///
/// Returns the origin as it stands once the call is done. A failed write
/// of the dispatcher's link doesn't fail the open: the anchor exists and
/// its creating event already says who was named, so the failure is
/// recorded as one `origin_unrecorded` event with a fixed reason and the
/// origin reads `unrecorded`. The error itself is dropped, never written,
/// since a store's error text can carry endpoints or credentials. A failed
/// predecessor link still fails the open, as before.
// Each of the three creating paths calls this with its own name, predecessor
// and marker; bundling them in a struct would only move the same fields.
#[allow(clippy::too_many_arguments)]
fn create_anchor<S: ContextStore + SessionBackend>(
    store: &S,
    name: &str,
    base: &str,
    req: &OpenRequest,
    dispatcher: &Dispatcher,
    mut started: AnchorStarted,
    predecessor: Option<&str>,
    inherited: Option<String>,
) -> anyhow::Result<AnchorOrigin> {
    let origin = dispatcher.origin_for(name, base);
    let peer = dispatcher.peer_for(name, base);
    started.dispatched_by = peer.map(str::to_string);
    // The prefix goes beside a recorded dispatcher only, and only in the
    // shape the bucket's keys take, so a reader can build a key from it.
    started.dispatcher_prefix = peer.and(
        req.dispatcher_prefix
            .as_deref()
            .filter(|p| crate::session::fleet::is_workspace_prefix(p))
            .map(str::to_string),
    );
    started.origin = Some(origin.clone());
    // A reopened anchor takes the name of one that was removed, and the
    // workflows held under that one lost their pointers with it, so only a
    // new anchor and a successor say their holds are recorded.
    let holds_recorded =
        started.opened == Opened::New.as_str() || started.opened == Opened::Successor.as_str();
    if let (Some(peer), Some(own)) = (peer, req.pointer_prefix.as_deref()) {
        let dispatcher_prefix = started.dispatcher_prefix.as_deref().unwrap_or(own);
        if let Some(key) = crate::session::fleet::pointer_key(dispatcher_prefix, peer, own, name) {
            // Best effort: a mark that can't be written leaves the open as
            // it was before marks were written here.
            let _ = crate::session::fleet::owed::mark(name, &key);
            hold_after_owed_mark();
        }
    }
    create_marked_session(
        store,
        name,
        ANCHOR_TEMPLATE,
        SessionKind::ANCHOR,
        req.workspace.clone(),
        vec![EventPayload::AnchorStarted(started)],
        holds_recorded,
    )
    .map_err(|e| anyhow::anyhow!("failed to create anchor '{name}': {e}"))?;
    if let Some(pred) = predecessor.filter(|p| *p != name) {
        write_dispatched_by(store, name, pred)?;
    }
    let mut origin = origin;
    if let Some(peer) = peer {
        if write_dispatched_by(store, name, peer).is_err() {
            let unrecorded = OriginUnrecorded {
                named: named_preview(peer),
                reason: ORIGIN_LINK_FAILED.to_string(),
            };
            // Best effort: if this append fails too, the creating event
            // still names the dispatcher with no link beside it, which a
            // reader of the origin must take as unrecorded all the same
            // (see `AnchorStarted::origin`).
            let _ = store.append_event(
                name,
                &EventPayload::OriginUnrecorded(unrecorded.clone()),
                &now_iso8601(),
            );
            origin = AnchorOrigin::Unrecorded {
                named: unrecorded.named,
                reason: unrecorded.reason,
            };
        }
    }
    if let Some(key) = req.observed_key.clone().or(inherited) {
        write_marker(store, name, &key)?;
    }
    Ok(origin)
}

/// Write the dispatched-by link an earlier open of `anchor` left out: a
/// creating open writes the event naming the dispatcher first and the link
/// second, so one killed in between leaves the first without the second
/// (koto#1111), and one whose link write failed leaves the first and an
/// `origin_unrecorded` event saying so (koto#1126). Returns that dispatcher
/// once its link is written, or `None` when no link was owed.
///
/// `koto session anchor open` calls this after a continuing [`open`] has
/// printed its answer, so a start hook that stops waiting for a slow store
/// has the anchor's name already.
///
/// The dispatcher is the one the creating event names, never one a later
/// open inherited. Whether a link to it is owed is the origin read's own
/// question ([`logged_origin`]): a dispatcher changed since (`continues`,
/// `correction`, `adopted`) owes none, so it is never touched; a link
/// recorded as failed is owed like any other missing one. The check that decides runs under the
/// family's lock, which every change of the dispatcher record takes too, so
/// none lands between it and the write.
///
/// An error, from a read or from the write, means nothing was decided and
/// nothing is recorded: the origin reads as it did (`link not found`, or
/// the recorded failure) and the next open tries again. So a store that fails once never settles an anchor
/// whose link is there, or could still be written.
pub fn repair_dispatcher_link<S: ContextStore + SessionBackend>(
    store: &S,
    anchor: &str,
) -> anyhow::Result<Option<String>> {
    // A link this host's manifest lists, as a whole open leaves it, settles
    // it from this host's files, with no lock taken and no request made.
    // Not listed there proves nothing: `meta` answers the same for a
    // manifest it can't read.
    let (_, events) = store.read_events_local(anchor)?;
    match logged_origin(&events) {
        LoggedOrigin::NeedsLink { dispatcher, .. }
            if store
                .meta(
                    anchor,
                    &links::link_key(LinkKind::DispatchedBy, &dispatcher),
                )
                .is_none() => {}
        _ => return Ok(None),
    }
    let _lock = lock_anchor(store, anchor)?;
    // Read again through the store, so a dispatcher changed from another
    // host, or while this waited, is seen.
    let (_, events) = store.read_events(anchor)?;
    let LoggedOrigin::NeedsLink { dispatcher, .. } = logged_origin(&events) else {
        return Ok(None);
    };
    // From the listing, which fails when the manifest can't be read.
    let key = links::link_key(LinkKind::DispatchedBy, &dispatcher);
    if store.list_keys(anchor, Some(&key))?.contains(&key) {
        return Ok(None);
    }
    write_dispatched_by(store, anchor, &dispatcher)?;
    Ok(Some(dispatcher))
}

/// A debug-build seam naming a file the open creates once it has written
/// a new anchor's owed-pointer mark, before it creates the anchor, and then
/// waits on until the file is gone, so a test can run another command in
/// that window. A release build never reads it.
const OWED_MARK_HOLD_ENV: &str = "KOTO_TEST_ANCHOR_OWED_MARK_HOLD";

/// Wait at [`OWED_MARK_HOLD_ENV`]'s file, in a debug build with the
/// variable set.
fn hold_after_owed_mark() {
    if let Some(file) = crate::test_hold::file_in(OWED_MARK_HOLD_ENV) {
        crate::test_hold::wait_at(&file, "");
    }
}

/// Write `name`'s dispatched-by link to `peer`, as the anchor writes it.
fn write_dispatched_by<S: ContextStore + SessionBackend>(
    store: &S,
    name: &str,
    peer: &str,
) -> anyhow::Result<()> {
    let hints = LinkHints::for_peer(store, peer);
    links::write_link_via(
        store,
        name,
        LinkKind::DispatchedBy,
        peer,
        &hints,
        Some("anchor"),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------
// Release authority
// ---------------------------------------------------------------------

/// The variable an agent session's start is handed authority in. Only
/// `koto session anchor open --record-authority` reads it; the start hook
/// unsets it in the session's shells, and `koto session unpin` never reads
/// it (DESIGN-session-pin.md, Decision 4).
pub const AUTHORITY_ENV: &str = "KOTO_AUTHORITY";

/// The anchor's record of the authorities its agent session's latest start
/// was handed.
pub const AUTHORITY_KEY: &str = "koto/anchor/authority";

/// The most names a record keeps; the rest of a longer list is dropped.
pub const MAX_AUTHORITY_NAMES: usize = 16;

/// The most characters a name keeps; a longer one is cut.
pub const MAX_AUTHORITY_NAME: usize = 64;

/// The largest authority record read; a larger one is unreadable.
const MAX_AUTHORITY_BYTES: u64 = 4 * 1024;

/// What [`AUTHORITY_KEY`] holds: the names koto knows (`names`), the ones
/// it doesn't (`unknown`), when the start recorded them and what kind of
/// start it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityRecord {
    pub v: u32,
    pub names: Vec<String>,
    pub unknown: Vec<String>,
    pub at: String,
    pub source: String,
}

impl AuthorityRecord {
    /// Whether the record holds no name at all.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.unknown.is_empty()
    }
}

/// What an anchor's authority record reads as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorityRead {
    /// No record: no start of this anchor was handed anything.
    Missing,
    Record(AuthorityRecord),
    /// A record is there and can't be read, for the reason given.
    Unreadable(&'static str),
}

/// Split a `KOTO_AUTHORITY` value into the names koto knows and the ones it
/// doesn't: comma-separated, each trimmed and lowercased, empty ones and
/// repeats dropped, at most [`MAX_AUTHORITY_NAMES`] of at most
/// [`MAX_AUTHORITY_NAME`] characters. Nothing is refused: a start that
/// can't open its anchor runs with no anchor at all, so a malformed value
/// is kept, cut to size, among the unknown names for the hierarchy query
/// to show.
pub fn parse_authority(raw: &str) -> (Vec<String>, Vec<String>) {
    let mut seen: Vec<String> = Vec::new();
    for name in raw.split(',') {
        let name: String = name
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take(MAX_AUTHORITY_NAME)
            .collect();
        if name.is_empty() || seen.contains(&name) {
            continue;
        }
        if seen.len() == MAX_AUTHORITY_NAMES {
            break;
        }
        seen.push(name);
    }
    seen.into_iter()
        .partition(|n| n == crate::session::pin::RELEASE_PIN)
}

/// The authority record of the session whose directory is `session_dir`,
/// read straight from its file with `lstat` first, so a symlink is never
/// followed. It logs no read and touches no manifest, so reading it leaves
/// the session's log and the host's read spool as they were.
pub fn read_authority(session_dir: &Path) -> AuthorityRead {
    let path = session_dir.join("ctx").join(AUTHORITY_KEY);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AuthorityRead::Missing,
        Err(_) => return AuthorityRead::Unreadable("its record can't be read"),
    };
    if !meta.file_type().is_file() {
        return AuthorityRead::Unreadable("its record isn't a file");
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_AUTHORITY_BYTES + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return AuthorityRead::Unreadable("its record can't be read");
    }
    if bytes.len() as u64 > MAX_AUTHORITY_BYTES {
        return AuthorityRead::Unreadable("its record is too large");
    }
    match serde_json::from_slice::<AuthorityRecord>(&bytes) {
        Ok(record) if record.v == 1 => AuthorityRead::Record(record),
        _ => AuthorityRead::Unreadable("its record isn't one this koto knows"),
    }
}

/// Record the authority a start was handed (`raw`, the `KOTO_AUTHORITY`
/// value) in `anchor`, replacing what an earlier start recorded. A start
/// handed nothing writes an empty record, so it clears an earlier start's
/// authority, and writes nothing at all when the anchor already records
/// none.
///
/// The record is a bare local file, written by temp file and rename: no
/// manifest entry, no event, and no store call, so it never reaches a
/// bucket. `unpin` reads it on the anchor's own host. A write that fails
/// removes the record, so the anchor holds no authority rather than a
/// stale one, and warns; the open itself still succeeds, since a start
/// with no anchor would release by hand anyway.
fn record_start_authority<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    raw: &str,
    source: Source,
) {
    let dir = store.session_dir(anchor);
    let (names, unknown) = parse_authority(raw);
    if names.is_empty() && unknown.is_empty() {
        match read_authority(&dir) {
            AuthorityRead::Missing => return,
            AuthorityRead::Record(r) if r.is_empty() => return,
            _ => {}
        }
    }
    let record = AuthorityRecord {
        v: 1,
        names,
        unknown,
        at: now_iso8601(),
        source: source.as_str().to_string(),
    };
    let path = dir.join("ctx").join(AUTHORITY_KEY);
    if let Err(e) = write_authority(&path, &record) {
        let _ = std::fs::remove_file(&path);
        eprintln!("warning: could not record the authority of anchor '{anchor}': {e:#}");
    }
}

fn write_authority(path: &Path, record: &AuthorityRecord) -> anyhow::Result<()> {
    write_bare(path, &serde_json::to_vec(record)?)
}

/// The anchor's mode record, presence leases and reported activity
/// (DESIGN-session-mode.md, Decision 1): host-local, like
/// [`AUTHORITY_KEY`], and written only by [`write_anchor_key`].
pub const MODE_KEY: &str = "koto/anchor/mode";

/// The path of `anchor`'s bare koto-owned key `key`.
pub fn anchor_key_path<S: SessionBackend + ?Sized>(store: &S, anchor: &str, key: &str) -> PathBuf {
    store.session_dir(anchor).join("ctx").join(key)
}

/// Write `bytes` as `anchor`'s bare koto-owned key `key`, the way the
/// authority record is written: a temporary file created exclusively
/// beside the key, fsynced and renamed over it, so a reader sees the old
/// bytes or the new ones and never a mix. No manifest entry and no event,
/// so the key never reaches a bucket. A caller doing read-modify-write
/// holds [`lock_anchor`] around both.
pub fn write_anchor_key<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    key: &str,
    bytes: &[u8],
) -> anyhow::Result<()> {
    write_bare(&anchor_key_path(store, anchor, key), bytes)
}

fn write_bare(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create {}", parent.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-record-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("failed to create a temp file in {}", parent.display()))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!("failed to write {}: {}", path.display(), e.error))?;
    Ok(())
}

// ---------------------------------------------------------------------
// observe
// ---------------------------------------------------------------------

/// What `observe` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observe {
    /// A key the watcher read.
    Key(String),
    /// The marker of the predecessor the anchor's own `anchor_started`
    /// recorded.
    Inherit,
}

/// The result of an observe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObserveOutcome {
    /// Whether the anchor holds a marker afterwards.
    pub observed: bool,
    /// Whether this call wrote it.
    pub written: bool,
}

/// Write an observed marker into `anchor`, and only there. An anchor that
/// already holds a marker keeps it, so a repeat changes nothing.
pub fn observe<S: ContextStore + SessionBackend>(
    store: &S,
    anchor: &str,
    what: &Observe,
) -> anyhow::Result<ObserveOutcome> {
    if let Observe::Key(key) = what {
        if !valid_token(key) {
            return refuse(format!(
                "--key '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
                preview(key)
            ));
        }
    }
    if crate::discover::validate_workflow_name(anchor).is_err() || !is_anchor(store, anchor) {
        return refuse(format!(
            "'{}' isn't an anchor: observe writes only into a session whose header has kind \
             \"anchor\"",
            preview(anchor)
        ));
    }
    let _lock = lock_family(store, family_base(anchor))?;
    if read_marker(store, anchor).is_some() {
        return Ok(ObserveOutcome {
            observed: true,
            written: false,
        });
    }
    let key = match what {
        Observe::Key(key) => Some(key.clone()),
        Observe::Inherit => match recorded_predecessor(store, anchor) {
            Some((pred, _)) => {
                crate::session::local::recorded_session_name(
                    anchor,
                    "anchor_started.predecessor",
                    &pred,
                )?;
                read_marker(store, &pred).map(|m| m.key)
            }
            None => None,
        },
    };
    match key {
        Some(key) => {
            write_marker(store, anchor, &key)?;
            Ok(ObserveOutcome {
                observed: true,
                written: true,
            })
        }
        None => Ok(ObserveOutcome {
            observed: false,
            written: false,
        }),
    }
}

// ---------------------------------------------------------------------
// close
// ---------------------------------------------------------------------

/// The anchors a close with `key` for `harness` records: the family's first
/// anchor, when its `anchor_started` recorded that harness id, and the
/// successors reached from it through `predecessor` after a `/clear` or a
/// resume under a new id; each only when its observed marker is `key`.
/// The walk doesn't pass an anchor whose marker differs: a different
/// marker means a different reap key owns that anchor, so it and whatever
/// succeeded it close when that key's session is reaped, never this one's.
pub fn close_targets<S: ContextStore + SessionBackend>(
    store: &S,
    key: &str,
    harness: &str,
) -> Vec<String> {
    let root = anchor_name(harness);
    if !is_anchor(store, &root)
        || !started_events(store, &root)
            .iter()
            .any(|s| s.harness_session == harness)
    {
        return Vec::new();
    }
    let marker_matches = |name: &str| read_marker(store, name).is_some_and(|m| m.key == key);
    if !marker_matches(&root) {
        return Vec::new();
    }

    // Who succeeds whom, through a `/clear` or a resume.
    let mut children: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for name in list_anchors(&base_dir(store)) {
        if !is_anchor(store, &name) {
            continue;
        }
        if let Some((pred, reason)) = recorded_predecessor(store, &name) {
            if matches!(reason.as_deref(), Some(REASON_CLEAR) | Some(REASON_RESUME)) {
                children.entry(pred).or_default().push(name);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut queue = vec![root];
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) || !marker_matches(&name) {
            continue;
        }
        if let Some(next) = children.get(&name) {
            queue.extend(next.iter().cloned());
        }
        out.push(name);
    }
    out.sort();
    out
}

/// Why a close with `key` for `harness` leaves that harness session's own
/// anchor open: `marker_mismatch` when it was observed with another key.
/// An observed anchor closes only through a close with its own key, so
/// this one would stay open for good, and the caller can't report
/// success (koto#1037). `None` when the anchor isn't on this host, wasn't
/// started by `harness`, is closed already, carries `key`, or carries no
/// marker at all: an unobserved anchor (a start hook cut off before it
/// wrote the marker, say) closes by itself once the idle period passes.
pub fn close_left_open<S: ContextStore + SessionBackend>(
    store: &S,
    key: &str,
    harness: &str,
) -> Option<(String, &'static str)> {
    let root = anchor_name(harness);
    if !is_anchor(store, &root)
        || !started_events(store, &root)
            .iter()
            .any(|s| s.harness_session == harness)
        || close_check(store, &root).is_closed()
    {
        return None;
    }
    match read_marker(store, &root) {
        Some(m) if m.key != key => Some((root, "marker_mismatch")),
        _ => None,
    }
}

/// What `close` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloseOutcome {
    /// The anchors this call recorded as closed.
    pub recorded: Vec<String>,
    /// The anchors that already held a valid close session.
    pub already: Vec<String>,
}

/// Remove staging entries under `base` older than [`STAGING_SWEEP_AGE`] at
/// `now`. An entry dated later than `now` has its time set back to `now`,
/// so it is swept once the age has passed rather than never.
pub fn sweep_staging(base: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with(STAGING_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified > now && !meta.file_type().is_symlink() {
            let _ = std::fs::File::open(&path).and_then(|f| f.set_modified(now));
            continue;
        }
        if now.duration_since(modified).unwrap_or_default() < STAGING_SWEEP_AGE {
            continue;
        }
        let _ = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

/// Refuse a close whose key or harness session id isn't a plain name, the
/// same check whether or not the store can be opened.
pub fn check_close_args(key: &str, harness: &str) -> anyhow::Result<()> {
    if !valid_token(key) {
        return refuse(format!(
            "--key '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
            preview(key)
        ));
    }
    if !valid_token(harness) {
        return refuse(format!(
            "--harness-session '{}' must match ^[A-Za-z0-9_-]{{1,128}}$",
            preview(harness)
        ));
    }
    Ok(())
}

/// Record every anchor [`close_targets`] names as closed, each in its own
/// close session. Never writes into an anchor.
pub fn close<S: ContextStore + SessionBackend>(
    store: &S,
    key: &str,
    harness: &str,
) -> anyhow::Result<CloseOutcome> {
    close_with_hook(store, key, harness, &|_| Ok(()))
}

/// [`close`], calling `before_rename` with each staged close session's path
/// just before it is renamed into place. Tests use it to interrupt a close.
pub fn close_with_hook<S: ContextStore + SessionBackend>(
    store: &S,
    key: &str,
    harness: &str,
    before_rename: &dyn Fn(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<CloseOutcome> {
    check_close_args(key, harness)?;
    let base = base_dir(store);
    sweep_staging(&base, SystemTime::now());

    let mut outcome = CloseOutcome::default();
    for anchor in close_targets(store, key, harness) {
        if close_check(store, &anchor).is_closed() {
            outcome.already.push(anchor);
            continue;
        }
        if close_one(store, &base, &anchor, key, before_rename)? {
            outcome.recorded.push(anchor);
        } else {
            outcome.already.push(anchor);
        }
    }
    Ok(outcome)
}

/// Stage `anchor`'s close session and rename it into place. `Ok(false)`
/// when a valid one appeared meanwhile, which another close wrote.
fn close_one<S: ContextStore + SessionBackend>(
    store: &S,
    base: &Path,
    anchor: &str,
    key: &str,
    before_rename: &dyn Fn(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let closed = close_name(anchor);
    crate::discover::validate_workflow_name(&closed)
        .map_err(|e| anyhow::anyhow!("close session name '{closed}': {e}"))?;
    let anchor_header =
        local_header(store, anchor).with_context(|| format!("anchor '{anchor}' can't be read"))?;

    let staging_root = base.join(format!(
        "{STAGING_PREFIX}{closed}-{}",
        &generate_session_id()[..8]
    ));
    std::fs::create_dir_all(&staging_root)
        .with_context(|| format!("failed to create {}", staging_root.display()))?;
    let staged_store = LocalBackend::with_base_dir(staging_root.clone());
    let staged = staged_store.session_dir(&closed);
    let result = (|| -> anyhow::Result<bool> {
        create_kind_session(
            &staged_store,
            &closed,
            ANCHOR_CLOSE_TEMPLATE,
            SessionKind::ANCHOR_CLOSE,
            anchor_header.execution_dir.clone(),
            Vec::new(),
        )
        .map_err(|e| anyhow::anyhow!("failed to stage the close session of '{anchor}': {e}"))?;
        let hints = LinkHints::for_peer(store, anchor);
        links::write_link(&staged_store, &closed, LinkKind::Closes, anchor, &hints)?;
        let record = CloseRecord {
            v: 1,
            anchor: anchor.to_string(),
            anchor_session_id: anchor_header.session_id.clone(),
            kind: "observed".to_string(),
            key: key.to_string(),
            at: now_iso8601(),
        };
        let content = serde_json::to_vec(&record)?;
        staged_store.add_with_writer(&closed, CLOSE_RECORD_KEY, &content, WRITER_KOTO)?;
        append_to_session_best_effort(
            &staged_store,
            &closed,
            &added_event(CLOSE_RECORD_KEY, &content, WRITER_KOTO),
        );

        before_rename(&staged)?;
        let target = store.session_dir(&closed);
        loop {
            if !staged.join(state_file_name(&closed)).exists() {
                anyhow::bail!(
                    "the staged close session of '{anchor}' at {} is missing; run the close \
                     again",
                    staged.display()
                );
            }
            if target.exists() {
                if close_check(store, anchor).is_closed() {
                    return Ok(false);
                }
                // A stale close session: one rename swaps the fresh one in,
                // and the stale one lands in the staging entry.
                crate::engine::atomic_fs::exchange_dirs(&staged, &target).with_context(|| {
                    format!(
                        "failed to replace the stale close session {}",
                        target.display()
                    )
                })?;
                store.home_wake().session_changed(anchor);
                return Ok(true);
            }
            match crate::engine::atomic_fs::atomic_rename_dir(&staged, &target) {
                Ok(()) => {
                    store.home_wake().session_changed(anchor);
                    return Ok(true);
                }
                Err(crate::engine::atomic_fs::AtomicCreateError::Collision) => continue,
                Err(crate::engine::atomic_fs::AtomicCreateError::Io(e)) => {
                    return Err(anyhow::Error::new(e).context(format!(
                        "failed to rename the close session of '{anchor}' into place"
                    )))
                }
            }
        }
    })();
    match &result {
        // A failed run leaves its staging entry for a later close to sweep
        // once it is old enough, so a reader never meets a half-written
        // close session and a concurrent close's entry is never touched.
        Err(_) => {}
        Ok(_) => {
            let _ = std::fs::remove_dir_all(&staging_root);
        }
    }
    result
}

// ---------------------------------------------------------------------
// held-by and activity at init and next
// ---------------------------------------------------------------------

/// What [`hold`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HoldOutcome {
    /// The anchors `session` now holds held-by links to that it didn't
    /// before.
    pub linked: Vec<String>,
    /// The anchor that got an `anchor_activity` event.
    pub activity: Option<String>,
    /// The anchor this call wrote a holds pointer under, when it wrote one.
    /// That is always the live anchor, the same one that gets the activity
    /// event. It is `None` when the live anchor already had the pointer or
    /// the write failed ([`ensure_holds_pointer`]).
    pub pointer: Option<String>,
    /// Why the bucket didn't take the holds pointer under the live anchor.
    /// `--offline` counts too: then nothing was sent. One that couldn't be
    /// written for another reason isn't owed: waiting for the bucket doesn't
    /// help there ([`bucket_refused`]).
    pub pointer_owed: Option<String>,
}

/// The anchor `KOTO_ANCHOR` names, when it is set to a session name.
pub fn anchor_from_env() -> Option<String> {
    let value = std::env::var(ANCHOR_ENV).ok()?;
    let value = value.trim();
    (!value.is_empty() && crate::discover::validate_workflow_name(value).is_ok())
        .then(|| value.to_string())
}

/// Where a session's commands run, from its local header: its execution
/// directory, else the directory its origin recorded.
fn recorded_dir(header: &StateFileHeader) -> Option<PathBuf> {
    header
        .execution_dir
        .clone()
        .or_else(|| header.origin.as_ref().map(|o| o.anchor.clone()))
}

/// When `session` lies outside the workspace `anchor` recorded, that
/// workspace and the session's directory; `None` when it lies inside, or
/// when either can't be told.
///
/// An anchor records its agent session's workspace when it opens. A
/// session made somewhere else, a scratch directory most often, inherits
/// the agent's `KOTO_ANCHOR` all the same, and a held-by link would put
/// it, and every question it raises, in that agent's tree (koto#1036). The
/// session's directory is its recorded execution directory, else the one
/// this process runs in. Both are compared canonicalized, by whole path
/// components.
pub fn outside_workspace<S: SessionBackend + ?Sized>(
    store: &S,
    session: &str,
    anchor: &str,
) -> Option<(PathBuf, PathBuf)> {
    let workspace = recorded_dir(&local_header(store, anchor)?)?;
    let dir = local_header(store, session)
        .and_then(|h| recorded_dir(&h))
        .or_else(|| std::env::current_dir().ok())?;
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canonical(&dir).starts_with(canonical(&workspace)) {
        None
    } else {
        Some((workspace, dir))
    }
}

/// Record that the agent session whose anchor is `anchor` opened or ticked
/// `session` (`command` is `init` or `next`): a held-by link in `session`
/// when it has none, and, when `anchor` reads closed by an observed close
/// and its family has a later anchor, a held-by link to that one too. Then,
/// in the live anchor only, a holds pointer naming `session` when it has
/// none ([`ensure_holds_pointer`]) and an `anchor_activity` event, at most
/// once per tenth of the idle period. The live anchor is `anchor` itself,
/// unless it reads closed and its family has a later anchor: then it is
/// that later anchor, and the closed one is left as it is. A closed anchor
/// with no later anchor is the live one, so it gets the pointer beside its
/// activity. A name that isn't an anchor, or is `session` itself, writes
/// nothing.
///
/// A failed link fails the call, as it always has; a failed pointer write
/// doesn't: when the bucket didn't take it, the outcome says why
/// ([`HoldOutcome::pointer_owed`]), and the next call finds the pointer
/// missing and writes it then. The bucket has [`POINTER_WAIT`] to take it.
pub fn hold<S: ContextStore + SessionBackend>(
    store: &S,
    session: &str,
    anchor: &str,
    command: &str,
) -> anyhow::Result<HoldOutcome> {
    hold_waiting(store, session, anchor, command, PointerWait::Short)
}

/// [`hold`], with as long as `wait` says for the bucket to take the pointer.
pub(crate) fn hold_waiting<S: ContextStore + SessionBackend>(
    store: &S,
    session: &str,
    anchor: &str,
    command: &str,
    wait: PointerWait,
) -> anyhow::Result<HoldOutcome> {
    hold_parts(store, session, anchor, command, Some(wait))
}

/// [`hold`] without its pointer, for a command that wrote that one, and the
/// links on this host, before it printed its answer ([`point`]): it sends
/// the links to the bucket.
pub fn hold_but_point<S: ContextStore + SessionBackend>(
    store: &S,
    session: &str,
    anchor: &str,
    command: &str,
) -> anyhow::Result<HoldOutcome> {
    hold_parts(store, session, anchor, command, None)
}

/// The holds pointer [`hold`] writes: the live anchor's name and what became
/// of the write, `None` when `hold` would write nothing.
///
/// The held-by links go to this host's disk before it, with no request. A
/// caller stopped while the bucket takes the pointer then leaves a session
/// this home lists under the anchor, and the next comparison
/// ([`crate::session::holds_check`]) writes its pointer. A link that can't
/// be written doesn't stop the pointer: [`hold_but_point`] tries it again
/// and reports it.
pub fn point(
    store: &CloudBackend,
    session: &str,
    anchor: &str,
) -> Option<(String, anyhow::Result<PointerWrite>)> {
    let (live, session_id) = holder(store, session, anchor)?;
    for peer in held_by(anchor, &live) {
        let hints = LinkHints::for_peer(store, peer);
        let _ = links::write_link_here(store, session, LinkKind::HeldBy, peer, &hints);
    }
    let written = ensure_holds_pointer(store, &live, session, &session_id);
    Some((live, written))
}

/// The anchors a session gets a held-by link to: the one its command ran
/// under, and the live one, when that is another.
fn held_by<'a>(anchor: &'a str, live: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::once(anchor).chain((live != anchor).then_some(live))
}

/// The live anchor `session` is held through when a command runs under
/// `anchor` ([`hold`]), and the session id its header records; `None` when
/// `anchor` isn't an anchor or `session` is one of koto's own.
pub fn holder<S: ContextStore + SessionBackend>(
    store: &S,
    session: &str,
    anchor: &str,
) -> Option<(String, String)> {
    if anchor == session || !is_anchor(store, anchor) {
        return None;
    }
    // One header read serves the kind check and the pointer's session id.
    let header = local_header(store, session);
    if header
        .as_ref()
        .is_some_and(|h| h.session_kind().is_koto_owned())
    {
        return None;
    }
    // The activity and the pointer go to the anchor that is still alive. A
    // closed anchor's agent session ended, and the session whose shells
    // still name it now lives in its family's later anchor: that is the
    // running agent session's own anchor, and writing there leaves the
    // closed one as it is.
    let mut live = anchor.to_string();
    if close_check(store, anchor).is_closed() {
        let current = current_of_family(store, family_base(anchor));
        if current != session {
            live = current;
        }
    }
    Some((live, header.map(|h| h.session_id).unwrap_or_default()))
}

/// The workspace prefix `name`'s local header says the bucket keeps it
/// under; `None` when it has no readable header, or one that records no
/// prefix of the shape koto derives.
pub(crate) fn recorded_prefix<S: SessionBackend + ?Sized>(store: &S, name: &str) -> Option<String> {
    local_header(store, name)?
        .origin?
        .store
        .prefix
        .filter(|p| crate::session::continues_bucket::is_workspace_prefix(p))
}

/// Where `bucket` keeps the session `name`, by its local header: its prefix
/// there and its session id. `None` when it has no readable header, is one
/// of koto's own, records another bucket or no prefix, or has no session id
/// a holds pointer can record.
pub(crate) fn bucket_identity<S: SessionBackend + ?Sized>(
    store: &S,
    name: &str,
    bucket: &str,
) -> Option<(String, String)> {
    use crate::session::continues_bucket::{is_session_id, is_workspace_prefix};

    let header = local_header(store, name)?;
    if header.session_kind().is_koto_owned() || !is_session_id(&header.session_id) {
        return None;
    }
    let at = header.origin?.store;
    if at.bucket.is_some_and(|b| b != bucket) {
        return None;
    }
    let prefix = at.prefix.filter(|p| is_workspace_prefix(p))?;
    Some((prefix, header.session_id))
}

/// `pointer` is the wait for the pointer, `None` to write none.
fn hold_parts<S: ContextStore + SessionBackend>(
    store: &S,
    session: &str,
    anchor: &str,
    command: &str,
    pointer: Option<PointerWait>,
) -> anyhow::Result<HoldOutcome> {
    let mut outcome = HoldOutcome::default();
    let Some((live, session_id)) = holder(store, session, anchor) else {
        return Ok(outcome);
    };
    for peer in held_by(anchor, &live) {
        let hints = LinkHints::for_peer(store, peer);
        if links::write_link(store, session, LinkKind::HeldBy, peer, &hints)?.written() {
            outcome.linked.push(peer.to_string());
        } else if let Some(cloud) = store.as_cloud().filter(|_| pointer.is_none()) {
            cloud.push_link(session, &links::link_key(LinkKind::HeldBy, peer))?;
        }
    }
    // The pointer goes where the activity goes, and nowhere else.
    if let Some(wait) = pointer {
        match ensure_pointer_within(store, &live, session, &session_id, wait) {
            Ok(PointerWrite::Written) => outcome.pointer = Some(live.clone()),
            Ok(PointerWrite::Present | PointerWrite::Lost) => {}
            Err(e) if bucket_refused(&e) => outcome.pointer_owed = Some(format!("{e:#}")),
            Err(_) => {}
        }
    }
    if record_activity(
        store,
        &live,
        session,
        command,
        idle_period(),
        SystemTime::now(),
    )? {
        outcome.activity = Some(live);
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------
// Holds pointers
// ---------------------------------------------------------------------

/// Where an anchor keeps a pointer for each workflow held through it, under
/// its `ctx/` (DESIGN-koto-session-workflow-read.md, Decision 1). It sits
/// under `koto/`, so `koto context` can't touch it, and outside
/// `koto/links/`, so retention and `hierarchy` never read it as an edge.
pub const HOLDS_AREA: &str = "koto/holds";

/// A holds pointer's body. The field order is the one the design states.
#[derive(Serialize)]
struct HoldsPointer<'a> {
    v: u32,
    holder_session_id: &'a str,
    at: &'a str,
}

/// What [`ensure_holds_pointer`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerWrite {
    /// Something was already at the pointer's path: no write.
    Present,
    /// This call published the pointer.
    Written,
    /// Another writer published it between this call's check and its
    /// publish; the first pointer stays.
    Lost,
}

/// The bucket doesn't have a holds pointer yet: it refused the pointer or
/// didn't answer in time, koto couldn't look up where it goes, or `--offline`
/// was given and nothing was sent. Most writes that fail any other way fail
/// the same way again: for good when the session has no session id, and until
/// somebody repairs it when this home's holds directory can't be used, a
/// symlink for example. A [`PointerSent`] one needs no second write to the
/// bucket.
#[derive(Debug)]
pub(crate) struct PointerRefused(String);

impl PointerRefused {
    /// `why` is kept on one line, as the warnings that carry it are.
    pub(crate) fn new(why: &str) -> Self {
        Self(crate::session::holds_check::one_line(why))
    }
}

impl std::fmt::Display for PointerRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PointerRefused {}

/// Whether a holds pointer failed on the bucket, a lookup of its place there
/// included, or was held back by `--offline` ([`PointerRefused`]), so that
/// writing it again later can succeed.
pub(crate) fn bucket_refused(e: &anyhow::Error) -> bool {
    e.is::<PointerRefused>()
}

/// The context of a [`write_holds_pointer`] that failed only once the bucket
/// had taken the pointer: what's missing is this home's copy of it.
#[derive(Debug)]
pub(crate) struct PointerSent;

impl std::fmt::Display for PointerSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the bucket has the pointer, but this home's copy couldn't be written")
    }
}

#[cfg(test)]
thread_local! {
    /// The existence checks and publishes [`ensure_holds_pointer`] made on
    /// this thread, for the tests that count a tick's work.
    pub(crate) static HOLDS_IO: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

fn count_holds_io(checks: usize, writes: usize) {
    #[cfg(test)]
    HOLDS_IO.with(|c| {
        let (a, b) = c.get();
        c.set((a + checks, b + writes));
    });
    let _ = (checks, writes);
}

/// Make sure anchor `anchor` holds the pointer naming workflow `workflow`,
/// whose header records `session_id`: one existence check, and when nothing
/// is there, one create-only write of
/// `{"v":1,"holder_session_id":"<id>","at":"<RFC 3339 ms>"}` at
/// `<sessions>/<anchor>/ctx/koto/holds/<workflow>`.
///
/// On the cloud backend the check reads this host's mirror. A missing
/// pointer is first PUT to the bucket at
/// `<Ap>/<anchor>/ctx/koto/holds/<Wp>/<workflow>`, and only once the bucket
/// confirms it is the same body written to the mirror, so the next tick's
/// check finds it without a request; a failed PUT, or one the bucket
/// doesn't answer in time, writes no mirror copy and the next tick tries
/// again. The time is [`POINTER_WAIT`] here; [`hold_waiting`] takes it from
/// its caller. The mirror keeps the pointer at the flat local
/// path, the one a read of the mirror lists. It says nothing about a
/// pointer the bucket lost since: [`crate::session::holds_check`] does.
///
/// Nothing here appends to the anchor's log or touches its manifest, so its
/// activity throttle and its context are as they were.
pub fn ensure_holds_pointer<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    workflow: &str,
    session_id: &str,
) -> anyhow::Result<PointerWrite> {
    ensure_pointer_within(store, anchor, workflow, session_id, PointerWait::Short)
}

/// [`ensure_holds_pointer`], with as long as `wait` says for the bucket.
fn ensure_pointer_within<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    workflow: &str,
    session_id: &str,
    wait: PointerWait,
) -> anyhow::Result<PointerWrite> {
    anyhow::ensure!(
        crate::discover::validate_workflow_name(anchor).is_ok()
            && crate::discover::validate_workflow_name(workflow).is_ok(),
        "a holds pointer needs two valid session names"
    );
    anyhow::ensure!(
        crate::session::continues_bucket::is_session_id(session_id),
        "'{workflow}' has no session id a holds pointer can record"
    );
    let path = base_dir(store)
        .join(anchor)
        .join("ctx")
        .join(HOLDS_AREA)
        .join(workflow);
    count_holds_io(1, 0);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => return Ok(PointerWrite::Present),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    write_holds_pointer(store, anchor, workflow, session_id, PointerPut::Own(wait))
}

/// How long a command that still has to answer waits for the bucket to take
/// one holds pointer, once it knows where the pointer goes: a tick, and a
/// `koto init` that creates a session ([`PointerWait::Short`]). A pointer
/// that didn't go up is written again later.
pub const POINTER_WAIT: Duration = Duration::from_secs(5);

/// How long the bucket has to take a command's own holds pointer. The
/// command says which, since it knows whether its answer is still to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerWait {
    /// [`POINTER_WAIT`]: the answer comes after the pointer.
    Short,
    /// As long as any other request to the bucket: the answer is out, so
    /// nobody waits for it, and no later command may come to write the
    /// pointer.
    Full,
}

/// How [`write_holds_pointer`] puts a pointer in the bucket.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PointerPut {
    /// A command's own session: over whatever is there. The bucket's time to
    /// take it starts after the lookup an anchor may need that records no
    /// prefix.
    Own(PointerWait),
    /// One a listing didn't show, by `until`, and only where still none is.
    /// Another home may have written it since, for a newer session of that
    /// name, and what this home knows of the name can be older.
    Missing { until: std::time::Instant },
}

/// Write the pointer [`ensure_holds_pointer`] describes without looking for
/// one first: to the bucket, on the cloud backend, as `put` says, and then
/// here. When the bucket turns out to have one, nothing is written here
/// either, since that one can name another session; a copy already here
/// stays as it is. Both are [`PointerWrite::Lost`]. A pointer written
/// again keeps its time ([`held_since`]). A failure after the bucket took it
/// is a [`PointerSent`]. The names and the session id are the caller's to
/// check.
pub(crate) fn write_holds_pointer<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    workflow: &str,
    session_id: &str,
    put: PointerPut,
) -> anyhow::Result<PointerWrite> {
    let base = base_dir(store);
    let at = held_since(&base, anchor, workflow, session_id).unwrap_or_else(now_iso8601);
    let body = serde_json::to_vec(&HoldsPointer {
        v: 1,
        holder_session_id: session_id,
        at: &at,
    })?;
    count_holds_io(0, 1);
    // The bucket's copy goes up only once the local holds directory is open,
    // so this write sends nothing for an anchor whose directory is gone or
    // whose holds area is a symlink. The comparison still lists the anchor's
    // pointers, once per check window while one is missing.
    let sent = std::cell::Cell::new(None);
    let published = publish_holds_pointer(&base, anchor, workflow, &body, || {
        if let Some(cloud) = store.as_cloud() {
            sent.set(Some(cloud.put_holds_pointer(anchor, workflow, &body, put)?));
        }
        // An error here is what keeps this home from getting a copy.
        anyhow::ensure!(sent.get() != Some(false), "the bucket has a pointer there");
        Ok(())
    });
    match (published, sent.get()) {
        (Err(_), Some(false)) => Ok(PointerWrite::Lost),
        (Err(e), Some(true)) => Err(e.context(PointerSent)),
        (published, _) => published,
    }
}

/// Since when `anchor` holds `workflow`, by this home's files: its copy of
/// the pointer, when that names the same session, and otherwise the
/// workflow's held-by link. A read shows this time and sorts by it, so a
/// pointer written again must not make the session look newer.
fn held_since(base: &Path, anchor: &str, workflow: &str, session_id: &str) -> Option<String> {
    let read = |session: &str, key: &str| -> Option<serde_json::Value> {
        let path = base.join(session).join("ctx").join(key);
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    };
    let time = |body: serde_json::Value| -> Option<String> {
        let at = body["at"].as_str()?;
        crate::engine::wake::parse_rfc3339_millis(at)?;
        Some(at.to_string())
    };
    read(anchor, &format!("{HOLDS_AREA}/{workflow}"))
        .filter(|copy| copy["holder_session_id"] == session_id)
        .and_then(time)
        .or_else(|| time(read(workflow, &links::link_key(LinkKind::HeldBy, anchor))?))
}

/// Publish `body` as `<base>/<anchor>/ctx/koto/holds/<workflow>`, never
/// replacing a pointer that is already there.
///
/// Every step goes from a directory handle. The anchor's directory is
/// opened by name and never created, and its state file must be there, so a
/// write racing the anchor's removal can't bring it back. `ctx`, `koto` and
/// `holds` are opened or created below it with `O_NOFOLLOW`, so a symlink
/// at any of them is refused, never followed, and a directory owned by
/// another user is refused too. `before` runs once that directory is open
/// (the bucket's PUT on the cloud backend); its error stops the publish, so
/// no local copy claims a pointer the bucket never got. The body goes to a
/// dot-named temporary file
/// created with `O_EXCL` and mode 0600 in the holds directory, and `linkat`
/// publishes it: it fails on an existing name, so of two racing writers the
/// first pointer stays. The temporary name is removed on every path.
#[cfg(unix)]
fn publish_holds_pointer(
    base: &Path,
    anchor: &str,
    workflow: &str,
    body: &[u8],
    before: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<PointerWrite> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    fn c(name: &[u8]) -> std::io::Result<CString> {
        CString::new(name).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    }
    fn check(ret: libc::c_int) -> std::io::Result<libc::c_int> {
        if ret < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(ret)
        }
    }
    /// Open directory `name` under `dir` without following a symlink.
    fn open_dir(dir: libc::c_int, name: &CString, nofollow: bool) -> std::io::Result<OwnedFd> {
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if nofollow {
            flags |= libc::O_NOFOLLOW;
        }
        // SAFETY: `name` is a valid C string; a returned descriptor is
        // owned by nothing else, so `OwnedFd` takes it.
        let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags) })?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
    /// Refuse `fd` unless this process's user owns it.
    fn own(fd: &OwnedFd) -> std::io::Result<()> {
        // SAFETY: `stat` is plain data, and `fd` is open for the call.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
        if st.st_uid != unsafe { libc::geteuid() } {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        }
        Ok(())
    }
    /// Open directory `name` under `dir`, creating it (mode 0700) first
    /// when it is missing.
    fn open_or_make(dir: &OwnedFd, name: &str) -> std::io::Result<OwnedFd> {
        let cname = c(name.as_bytes())?;
        // SAFETY: `cname` is a valid C string and `dir` is open.
        let made = check(unsafe { libc::mkdirat(dir.as_raw_fd(), cname.as_ptr(), 0o700) });
        match made {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let fd = open_dir(dir.as_raw_fd(), &cname, true)?;
        own(&fd)?;
        Ok(fd)
    }

    // The store's own root is trusted as configured; everything below it is
    // opened without following a link.
    let sessions = open_dir(libc::AT_FDCWD, &c(base.as_os_str().as_bytes())?, false)?;
    let anchor_dir = open_dir(sessions.as_raw_fd(), &c(anchor.as_bytes())?, true)?;
    own(&anchor_dir)?;
    let state = c(crate::session::state_file_name(anchor).as_bytes())?;
    // SAFETY: plain data out-parameter; `anchor_dir` is open.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe {
        libc::fstatat(
            anchor_dir.as_raw_fd(),
            state.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    if st.st_mode & libc::S_IFMT != libc::S_IFREG {
        anyhow::bail!("the state file of '{anchor}' isn't a regular file");
    }
    let mut dir = anchor_dir;
    for part in std::iter::once("ctx").chain(HOLDS_AREA.split('/')) {
        dir = open_or_make(&dir, part)?;
    }

    before()?;

    let tmp = c(format!(".koto-holds-{}", generate_session_id()).as_bytes())?;
    let target = c(workflow.as_bytes())?;
    let unlink_tmp = |dir: &OwnedFd| {
        // SAFETY: `tmp` is a valid C string and `dir` is open.
        unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
    };
    // SAFETY: as above; the descriptor is owned by the `File` built from it.
    let fd = check(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    })?;
    let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    if let Err(e) = file.write_all(body).and_then(|_| file.sync_all()) {
        unlink_tmp(&dir);
        return Err(e.into());
    }
    drop(file);
    // SAFETY: both names are valid C strings and `dir` is open.
    let linked = check(unsafe {
        libc::linkat(
            dir.as_raw_fd(),
            tmp.as_ptr(),
            dir.as_raw_fd(),
            target.as_ptr(),
            0,
        )
    });
    unlink_tmp(&dir);
    match linked {
        Ok(_) => {
            // SAFETY: `dir` is open; a failed sync only loses durability.
            unsafe { libc::fsync(dir.as_raw_fd()) };
            Ok(PointerWrite::Written)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(PointerWrite::Lost),
        Err(e) => Err(e.into()),
    }
}

/// Without directory handles there is no safe create-only publish, so no
/// pointer is written; the read then misses the workflow on such a host.
#[cfg(not(unix))]
fn publish_holds_pointer(
    _base: &Path,
    _anchor: &str,
    _workflow: &str,
    _body: &[u8],
    _before: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<PointerWrite> {
    anyhow::bail!("holds pointers are written on unix hosts only")
}

/// The time of the last event in the log at `path`, clamped to `now`.
fn last_event_time(path: &Path, now: SystemTime) -> Option<SystemTime> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let ts = value.get("timestamp")?.as_str()?;
    let at = crate::engine::wake::parse_rfc3339_millis(ts)?;
    Some(at.min(now))
}

/// Append an `anchor_activity` event to `anchor` unless its last event is
/// less than a tenth of `idle` old. The throttle keeps no state of its own.
pub fn record_activity<S: SessionBackend + ?Sized>(
    store: &S,
    anchor: &str,
    session: &str,
    command: &str,
    idle: Duration,
    now: SystemTime,
) -> anyhow::Result<bool> {
    let gap = idle / 10;
    if let Some(last) = last_event_time(&state_path(store, anchor), now) {
        if now.duration_since(last).unwrap_or_default() < gap {
            return Ok(false);
        }
    }
    store.append_event(
        anchor,
        &EventPayload::AnchorActivity(AnchorActivity {
            session: session.to_string(),
            command: command.to_string(),
        }),
        &iso8601_at(now),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests;
