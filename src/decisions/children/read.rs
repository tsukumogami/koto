//! The reader of a session's reserved area (DESIGN-teardown-handoff.md,
//! phase 3 and Key Interfaces): it lists the copies a session's children
//! wrote into its `ctx/koto/children/`, and accepts one only through the
//! membership check against the receiving session's own children pointer.
//!
//! Anyone who can put an object under that prefix can make one appear
//! there, so sitting under it proves nothing. A copy is accepted when:
//!
//! - its key parses: every segment passes [`is_workspace_prefix`],
//!   [`is_session_name`], [`is_target_id`] or [`is_decision_id`], and a
//!   suffix is 16 lowercase hex digits. A key that doesn't is listed as
//!   invalid and is never read, and no key is ever built from its text;
//! - the receiving session's pointer at `koto/dispatched/<C-prefix>/<C>`
//!   exists (read once per `<C-prefix>/<C>` group) and its
//!   `holder_session_id` is the bundle's `position.session_id` (for a
//!   carried envelope, the key's carrier session id);
//! - the bundle parses within its cap, and its position, decider and record
//!   id are the key's segments, with a suffix that is the first 16 hex
//!   digits of the bytes' sha256.
//!
//! A missing pointer, or one naming another holder, makes the copy
//! unlinked; a pointer that can't be read makes it unread, never empty; a
//! key and a bundle that disagree make it unreadable. A plain copy and a
//! suffixed copy of one record whose bytes differ are conflicting. A
//! carried envelope's outer level is checked here; the levels inside it are
//! vouched for by the carrier, never checked by the reader.
//!
//! The reader opens nothing for writing and builds no standing index of
//! the store: copies never count in `koto decisions open` or a gate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use super::{
    area_of_root, hex_prefix, local_of, parse_bundle, parse_envelope, read_bounded, suffixed_key,
    Bundle, Holder, Kind, AREA, CARRIED, MAX_ENVELOPE_BYTES, SUFFIX_HEX,
};
use crate::decisions::body::{DecisionBody, MAX_BODY_BYTES};
use crate::decisions::is_decision_id;
use crate::decisions::questions::{self, QuestionHost, RaiserTree, Runs};
use crate::decisions::read::Entry;
use crate::decisions::route::{Place, REQUEST_WAIT};
use crate::decisions::standing::Index;
use crate::decisions::store::{is_target_id, key_path};
use crate::session::fleet::{
    is_session_name, is_workspace_prefix, parse_pointer_body, pointer_key, shown, FleetBucket,
    PointerBody, DISPATCHED_AREA, MAX_POINTER_BYTES,
};
use crate::session::{Backend, SessionBackend};

#[cfg(test)]
mod tests;

/// How deep a copy key goes under the area: a carried envelope's six
/// segments. The local listing descends no further.
const MAX_DEPTH: usize = 6;

/// Why a copy wasn't accepted. Each is a fixed text.
pub mod reasons {
    pub const KEY_AREA: &str = "the key isn't under koto/children/";
    pub const KEY_CONTROL: &str = "the key holds a control character";
    pub const KEY_SHAPE: &str = "the key isn't <prefix>/<session>/<session id>/<record id>, \
         or <prefix>/<session>/<session id>/carried/<session id>/<record id>";
    pub const KEY_PREFIX: &str = "the key's prefix isn't 16 lowercase hex digits";
    pub const KEY_NAME: &str = "the key's session name fails the session-name rule";
    pub const KEY_SESSION_ID: &str = "the key's session id can't name a key segment";
    pub const KEY_RECORD: &str = "the key's record id isn't a decision id";
    pub const KEY_SUFFIX: &str = "the key's suffix isn't 16 lowercase hex digits";
    pub const SUFFIX_MISMATCH: &str =
        "the key's suffix isn't the first 16 hex digits of the copy's sha256";
    pub const POINTER_MISSING: &str = "the receiving session holds no children pointer for it";
    pub const POINTER_OTHER: &str = "the children pointer names another holder";
    pub const COPY_GONE: &str = "the copy was listed and then couldn't be found";
    pub const POSITION: &str = "the bundle's position isn't the key's";
    pub const DECIDER: &str = "the bundle's decider session id isn't the key's";
    pub const RECORD_ID: &str = "the bundle's record id isn't the key's";
    pub const CARRIER: &str = "the envelope's outer level isn't the key's carrier";
    pub const RECORD_BODY: &str = "the bundle's record doesn't parse as a decision";
    pub const RECORD_SELF: &str =
        "the bundle's record names another id, session or session id than the bundle";
}

// ===== The source =====

/// What a pointer read found. A failed read is never folded into
/// [`PointerRead::Missing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerRead {
    /// No object at the pointer key.
    Missing,
    /// The pointer's bytes, within [`MAX_POINTER_BYTES`].
    Bytes(Vec<u8>),
    /// The read failed or timed out.
    Failed(String),
}

/// The reads the reader makes, every one of them for the one receiving
/// session the source was built for.
pub trait CopySource {
    /// Every key under the receiving session's reserved area, relative to
    /// its `ctx/` (each starts `koto/children/`), as listed: unchecked.
    fn list(&self) -> Result<Vec<String>, String>;

    /// The copy at `key`, within [`MAX_ENVELOPE_BYTES`]; `Ok(None)` when it
    /// is gone. Takes a parsed key only, so nothing is read at a key that
    /// failed its checks.
    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String>;

    /// The receiving session's children pointer for the child at
    /// `child_prefix`/`child` (both checked), within [`MAX_POINTER_BYTES`].
    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead;
}

/// The reserved area as files on this host: a session's `ctx/` directory.
pub struct LocalSource {
    ctx: PathBuf,
}

impl LocalSource {
    pub fn new(ctx: PathBuf) -> LocalSource {
        LocalSource { ctx }
    }
}

/// Collect every entry under `dir` (at `depth`, with key `prefix`), without
/// following a symlink, descending no further than [`MAX_DEPTH`].
fn walk(
    dir: &std::path::Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{prefix} can't be listed: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{prefix} can't be listed: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = format!("{prefix}/{name}");
        let kind = entry
            .file_type()
            .map_err(|e| format!("{prefix} can't be listed: {e}"))?;
        if kind.is_dir() && depth < MAX_DEPTH {
            walk(&entry.path(), &key, depth + 1, out)?;
        } else {
            out.push(key);
        }
    }
    Ok(())
}

impl CopySource for LocalSource {
    fn list(&self) -> Result<Vec<String>, String> {
        let root = key_path(&self.ctx, AREA);
        match std::fs::symlink_metadata(&root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{AREA} can't be read: {e}")),
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(format!("{AREA} isn't a real directory"))
            }
            Ok(_) => {}
        }
        let mut out = Vec::new();
        walk(&root, AREA, 1, &mut out)?;
        Ok(out)
    }

    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String> {
        let path = key_path(&self.ctx, &key.key());
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => {}
        }
        read_bounded(&path, MAX_ENVELOPE_BYTES as u64).map(Some)
    }

    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead {
        if !is_workspace_prefix(child_prefix) || !is_session_name(child) {
            return PointerRead::Failed("the pointer key can't be built".to_string());
        }
        let path = key_path(
            &self.ctx,
            &format!("{DISPATCHED_AREA}/{child_prefix}/{child}"),
        );
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PointerRead::Missing,
            Err(e) => return PointerRead::Failed(format!("the pointer can't be read: {e}")),
            Ok(_) => {}
        }
        match read_bounded(&path, MAX_POINTER_BYTES as u64) {
            Ok(bytes) => PointerRead::Bytes(bytes),
            Err(e) => PointerRead::Failed(format!("the pointer {e}")),
        }
    }
}

/// The reserved area in the bucket, under `<prefix>/<receiver>/ctx/`,
/// merged with this host's own copy of the receiving session's `ctx/` when
/// there is one. A key both hold is listed once and read from the bucket.
pub struct BucketSource<'a> {
    bucket: &'a dyn FleetBucket,
    prefix: String,
    receiver: String,
    local: Option<LocalSource>,
    wait: Duration,
}

impl<'a> BucketSource<'a> {
    /// The receiving session `receiver` at workspace prefix `prefix`, with
    /// this host's `ctx/` for it when given. `None` when the prefix or the
    /// name doesn't check out.
    pub fn new(
        bucket: &'a dyn FleetBucket,
        prefix: &str,
        receiver: &str,
        local_ctx: Option<PathBuf>,
        wait: Duration,
    ) -> Option<BucketSource<'a>> {
        (is_workspace_prefix(prefix) && is_session_name(receiver)).then(|| BucketSource {
            bucket,
            prefix: prefix.to_string(),
            receiver: receiver.to_string(),
            local: local_ctx.map(LocalSource::new),
            wait,
        })
    }

    fn root(&self) -> String {
        format!("{}/{}/ctx/", self.prefix, self.receiver)
    }
}

impl CopySource for BucketSource<'_> {
    fn list(&self) -> Result<Vec<String>, String> {
        let root = self.root();
        let listed = self
            .bucket
            .fleet_list_within(&format!("{root}{AREA}/"), self.wait)
            .map_err(|e| format!("the bucket's {AREA} can't be listed: {e}"))?;
        let mut keys: BTreeSet<String> = listed
            .into_iter()
            .filter_map(|l| l.key.strip_prefix(&root).map(str::to_string))
            .collect();
        if let Some(local) = &self.local {
            keys.extend(local.list()?);
        }
        Ok(keys.into_iter().collect())
    }

    fn get_copy(&self, key: &CopyKey) -> Result<Option<Vec<u8>>, String> {
        let object = format!("{}{}", self.root(), key.key());
        let from_bucket = self
            .bucket
            .fleet_get_within(&object, MAX_ENVELOPE_BYTES, self.wait);
        match (from_bucket, &self.local) {
            (Ok(Some(bytes)), _) => Ok(Some(bytes)),
            (Ok(None), Some(local)) => local.get_copy(key),
            (Ok(None), None) => Ok(None),
            (Err(e), Some(local)) => match local.get_copy(key) {
                Ok(Some(bytes)) => Ok(Some(bytes)),
                _ => Err(e),
            },
            (Err(e), None) => Err(e),
        }
    }

    fn get_pointer(&self, child_prefix: &str, child: &str) -> PointerRead {
        let Some(key) = pointer_key(&self.prefix, &self.receiver, child_prefix, child) else {
            return PointerRead::Failed("the pointer key can't be built".to_string());
        };
        match self
            .bucket
            .fleet_get_within(&key, MAX_POINTER_BYTES, self.wait)
        {
            Ok(None) => PointerRead::Missing,
            Ok(Some(bytes)) => PointerRead::Bytes(bytes),
            Err(e) => PointerRead::Failed(e),
        }
    }
}

/// The source for `receiver`'s reserved area under `backend`: its files on
/// this host under the local backend, the bucket merged with this host's
/// files under the cloud one.
pub fn source_for<'a>(
    backend: &'a Backend,
    receiver: &str,
) -> Result<Box<dyn CopySource + 'a>, String> {
    match backend {
        Backend::Local(local) => Ok(Box::new(LocalSource::new(local.ctx_path(receiver)))),
        Backend::Cloud(cloud) => {
            let prefix = hex_prefix(backend, &Place::new("", receiver.to_string()))
                .ok_or_else(|| format!("'{}' has no workspace prefix", shown(receiver)))?;
            let local = cloud.local();
            let ctx = local.exists(receiver).then(|| local.ctx_path(receiver));
            BucketSource::new(cloud, &prefix, receiver, ctx, REQUEST_WAIT)
                .map(|s| Box::new(s) as Box<dyn CopySource + 'a>)
                .ok_or_else(|| format!("'{}' can't name a bucket key", shown(receiver)))
        }
    }
}

// ===== Keys =====

/// A copy key whose every segment checked out. Only a parsed key is ever
/// read, and every key the reader builds comes from these segments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CopyKey {
    /// `<C-prefix>`, or `<P-prefix>` for a carried envelope.
    pub child_prefix: String,
    /// `<C>`, or `<P>` for a carried envelope: the pointer's segments.
    pub child: String,
    /// `<P-session-id>` for a carried envelope.
    pub carrier_session_id: Option<String>,
    pub decider_session_id: String,
    pub record_id: String,
    /// The 16 hex digits after `~`, on a suffixed key.
    pub suffix: Option<String>,
}

fn is_suffix(s: &str) -> bool {
    s.len() == SUFFIX_HEX && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl CopyKey {
    /// Parse `key` (relative to `ctx/`, starting `koto/children/`).
    pub fn parse(key: &str) -> Result<CopyKey, &'static str> {
        let rest = key
            .strip_prefix(AREA)
            .and_then(|r| r.strip_prefix('/'))
            .ok_or(reasons::KEY_AREA)?;
        if rest.chars().any(char::is_control) {
            return Err(reasons::KEY_CONTROL);
        }
        let parts: Vec<&str> = rest.split('/').collect();
        let (cp, c, carrier, d, last) = match parts.as_slice() {
            [cp, c, d, last] => (*cp, *c, None, *d, *last),
            [cp, c, p, carried, d, last] if *carried == CARRIED => (*cp, *c, Some(*p), *d, *last),
            _ => return Err(reasons::KEY_SHAPE),
        };
        if !is_workspace_prefix(cp) {
            return Err(reasons::KEY_PREFIX);
        }
        if !is_session_name(c) {
            return Err(reasons::KEY_NAME);
        }
        if carrier.is_some_and(|p| !is_target_id(p)) || !is_target_id(d) {
            return Err(reasons::KEY_SESSION_ID);
        }
        let (record, suffix) = match last.split_once('~') {
            Some((r, s)) => (r, Some(s)),
            None => (last, None),
        };
        if !is_decision_id(record) {
            return Err(reasons::KEY_RECORD);
        }
        if suffix.is_some_and(|s| !is_suffix(s)) {
            return Err(reasons::KEY_SUFFIX);
        }
        Ok(CopyKey {
            child_prefix: cp.to_string(),
            child: c.to_string(),
            carrier_session_id: carrier.map(str::to_string),
            decider_session_id: d.to_string(),
            record_id: record.to_string(),
            suffix: suffix.map(str::to_string),
        })
    }

    /// The key without its suffix.
    pub fn plain(&self) -> String {
        match &self.carrier_session_id {
            None => format!(
                "{AREA}/{}/{}/{}/{}",
                self.child_prefix, self.child, self.decider_session_id, self.record_id
            ),
            Some(p) => format!(
                "{AREA}/{}/{}/{p}/{CARRIED}/{}/{}",
                self.child_prefix, self.child, self.decider_session_id, self.record_id
            ),
        }
    }

    /// The whole key, built from the checked segments.
    pub fn key(&self) -> String {
        match &self.suffix {
            None => self.plain(),
            Some(s) => format!("{}~{s}", self.plain()),
        }
    }

    pub fn kind(&self) -> Kind {
        if self.carrier_session_id.is_some() {
            Kind::Envelope
        } else {
            Kind::Bundle
        }
    }

    /// The record's identity: `<decider session id>/<record id>`.
    pub fn identity(&self) -> String {
        format!("{}/{}", self.decider_session_id, self.record_id)
    }
}

// ===== The check =====

/// A carried envelope's levels: the outer one checked against the
/// receiving session's pointer, the rest vouched for by the carrier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    /// The outer level, which the reader checked.
    pub carrier: Holder,
    /// The levels inside it, nearest first, vouched for by the carrier.
    pub vouched: Vec<Holder>,
}

/// A copy that passed the membership check.
#[derive(Debug, Clone)]
pub struct Accepted {
    pub key: String,
    /// The pointer holder: the key's `<prefix>/<session>` with the
    /// pointer's holder session id.
    pub child: Holder,
    pub kind: Kind,
    /// The bundle, the envelope's inner one for a carried entry.
    pub bundle: Bundle,
    /// The bundle's record, parsed.
    pub record: DecisionBody,
    /// `<decider session id>/<record id>`.
    pub identity: String,
    /// The sha256 of the object's bytes, in hex.
    pub sha256: String,
    pub carried: Option<Carried>,
    /// Whether the deciding session is gone from this host's store (no
    /// session of that name with the decider's session id and prefix), as
    /// [`child_gone`] reads it. Set by the reads that take a backend
    /// ([`enumerate_in`], [`read_copy_in`]); `false` from a bare source.
    pub child_gone: bool,
}

/// Why a copy wasn't accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The key failed its checks; nothing was read.
    Invalid(&'static str),
    /// No pointer, or one naming another holder.
    Unlinked(String),
    /// The pointer couldn't be read.
    Unread(String),
    /// The copy couldn't be read, or its key and bundle disagree.
    Unreadable(String),
}

/// Parse `bytes` as a pointer body, or say why it can't be used.
fn pointer_of(read: PointerRead) -> Result<PointerBody, Refusal> {
    match read {
        PointerRead::Missing => Err(Refusal::Unlinked(reasons::POINTER_MISSING.to_string())),
        PointerRead::Failed(e) => Err(Refusal::Unread(format!(
            "the children pointer can't be read: {e}"
        ))),
        PointerRead::Bytes(bytes) => parse_pointer_body(&bytes)
            .map_err(|e| Refusal::Unread(format!("the children pointer can't be used: {e}"))),
    }
}

/// The membership check of the copy at `key`, under `pointer`, the
/// receiving session's pointer for the key's group.
fn check(
    source: &dyn CopySource,
    key: &CopyKey,
    pointer: &PointerBody,
) -> Result<Accepted, Refusal> {
    let unreadable = |m: &str| Refusal::Unreadable(m.to_string());
    let bytes = match source.get_copy(key) {
        Ok(Some(b)) => b,
        Ok(None) => return Err(unreadable(reasons::COPY_GONE)),
        Err(e) => return Err(Refusal::Unreadable(format!("the copy {e}"))),
    };
    if let Some(s) = &key.suffix {
        if suffixed_key("", &bytes) != format!("~{s}") {
            return Err(unreadable(reasons::SUFFIX_MISMATCH));
        }
    }
    let (bundle, carried) = match &key.carrier_session_id {
        None => {
            let bundle = parse_bundle(&bytes).map_err(Refusal::Unreadable)?;
            let at_key =
                bundle.position.prefix == key.child_prefix && bundle.position.name == key.child;
            if !at_key {
                return Err(unreadable(reasons::POSITION));
            }
            (bundle, None)
        }
        Some(p) => {
            let envelope = parse_envelope(&bytes).map_err(Refusal::Unreadable)?;
            let carrier = envelope.via[0].clone();
            let at_key = carrier.prefix == key.child_prefix
                && carrier.name == key.child
                && &carrier.session_id == p;
            if !at_key {
                return Err(unreadable(reasons::CARRIER));
            }
            let bundle = envelope.inner().map_err(Refusal::Unreadable)?;
            let vouched = envelope.via[1..].to_vec();
            (bundle, Some(Carried { carrier, vouched }))
        }
    };
    if bundle.decider.session_id != key.decider_session_id {
        return Err(unreadable(reasons::DECIDER));
    }
    if bundle.record.id != key.record_id {
        return Err(unreadable(reasons::RECORD_ID));
    }
    let record: DecisionBody =
        serde_json::from_str(&bundle.record.body).map_err(|_| unreadable(reasons::RECORD_BODY))?;
    if record.id != bundle.record.id
        || record.session.id != bundle.decider.session_id
        || record.session.name != bundle.decider.name
    {
        return Err(unreadable(reasons::RECORD_SELF));
    }
    // The holder the pointer must name: the child's own position for a
    // direct copy, the carrier for an envelope.
    let holder = match &carried {
        None => &bundle.position.session_id,
        Some(c) => &c.carrier.session_id,
    };
    if &pointer.holder_session_id != holder {
        return Err(Refusal::Unlinked(reasons::POINTER_OTHER.to_string()));
    }
    Ok(Accepted {
        key: key.key(),
        child: Holder {
            prefix: key.child_prefix.clone(),
            name: key.child.clone(),
            session_id: pointer.holder_session_id.clone(),
        },
        kind: key.kind(),
        identity: key.identity(),
        sha256: crate::cache::sha256_hex(&bytes),
        bundle,
        record,
        carried,
        child_gone: false,
    })
}

/// The membership-checked read of the one copy at `key` (relative to the
/// receiving session's `ctx/`, with or without its `koto/children/`
/// root): the pointer is read once, then the copy. Reads nothing from the
/// child's store, so it returns the same copy after the child is gone.
pub fn read_copy(source: &dyn CopySource, key: &str) -> Result<Accepted, Refusal> {
    let whole = if key.starts_with(&format!("{AREA}/")) {
        key.to_string()
    } else {
        format!("{AREA}/{key}")
    };
    let parsed = CopyKey::parse(&whole).map_err(Refusal::Invalid)?;
    let pointer = pointer_of(source.get_pointer(&parsed.child_prefix, &parsed.child))?;
    check(source, &parsed, &pointer)
}

/// [`read_copy`] in `receiver`'s reserved area under `backend`.
pub fn read_copy_in(backend: &Backend, receiver: &str, key: &str) -> Result<Accepted, Refusal> {
    let source = source_for(backend, receiver).map_err(Refusal::Unread)?;
    let mut copy = read_copy(source.as_ref(), key)?;
    copy.child_gone = child_gone(backend, &copy.bundle);
    Ok(copy)
}

// ===== The enumeration =====

/// An accepted copy with how its item stands.
#[derive(Debug, Clone)]
pub struct Item {
    pub copy: Accepted,
    /// For a question or need: how it stands ([`questions::standing_kind`]).
    pub standing: Option<&'static str>,
    /// Whether it is a question or need that is still open.
    pub open: bool,
}

/// Accepted copies of one record whose bytes differ: a plain and a
/// suffixed key. The item counts as open.
#[derive(Debug, Clone)]
pub struct Conflict {
    pub identity: String,
    pub child: Holder,
    pub copies: Vec<Accepted>,
    /// Whether the record is a question or need in any of them.
    pub question: bool,
}

/// A listed key that wasn't accepted, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The key: built from checked segments, or for an invalid key its
    /// text escaped ([`shown`]).
    pub key: String,
    /// The key's `<prefix>/<session>`, when it parsed.
    pub child: Option<(String, String)>,
    pub reason: String,
}

/// A child whose first-copy time is later than its earliest copied record,
/// so records before that time may be missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayBeMissing {
    pub child: (String, String),
    pub decider: String,
    pub decider_session_id: String,
    pub first_copy_at: String,
    pub earliest: String,
}

impl MayBeMissing {
    pub fn line(&self) -> String {
        format!("records before {} may be missing", self.first_copy_at)
    }
}

/// A session's reserved area, read through the membership check.
#[derive(Debug, Clone, Default)]
pub struct Copies {
    pub accepted: Vec<Item>,
    pub conflicting: Vec<Conflict>,
    pub unlinked: Vec<Refused>,
    pub unread: Vec<Refused>,
    pub unreadable: Vec<Refused>,
    pub invalid: Vec<Refused>,
}

/// What the open state is judged against: the receiving session's own
/// entries (where an answer it gave sits) and the host reads.
pub struct Standing<'a> {
    pub receiver: String,
    pub own: Vec<Entry>,
    pub host: &'a dyn QuestionHost,
}

/// Every copy in the area `source` reads, through the membership check,
/// one pointer read per `<C-prefix>/<C>` group. `child` keeps only the
/// child with that name (from the key segments, reading no bundle) or, when
/// no group has that name, the one whose pointer holder or carrier session
/// id it is.
pub fn enumerate(
    source: &dyn CopySource,
    child: Option<&str>,
    standing: &Standing<'_>,
) -> Result<Copies, String> {
    let mut out = Copies::default();
    let mut groups: BTreeMap<(String, String), Vec<CopyKey>> = BTreeMap::new();
    let mut listed = source.list()?;
    listed.sort();
    listed.dedup();
    for key in listed {
        match CopyKey::parse(&key) {
            Ok(k) => groups
                .entry((k.child_prefix.clone(), k.child.clone()))
                .or_default()
                .push(k),
            Err(reason) if child.is_none() => out.invalid.push(Refused {
                key: shown(&key),
                child: None,
                reason: reason.to_string(),
            }),
            Err(_) => {}
        }
    }
    let by_name = child.is_some_and(|c| groups.keys().any(|(_, n)| n == c));
    let mut accepted = Vec::new();
    for ((cp, c), keys) in groups {
        if by_name && child != Some(c.as_str()) {
            continue;
        }
        let read = source.get_pointer(&cp, &c);
        let pointer = pointer_of(read);
        // The keys an id filter keeps: those whose carrier is the id, and
        // every key when the pointer holder is.
        let keys: Vec<CopyKey> = match (child, by_name) {
            (Some(id), false) => {
                let holder = pointer.as_ref().ok().map(|p| p.holder_session_id.as_str());
                let unread = matches!(pointer, Err(Refusal::Unread(_)));
                keys.into_iter()
                    .filter(|k| {
                        unread || holder == Some(id) || k.carrier_session_id.as_deref() == Some(id)
                    })
                    .collect()
            }
            _ => keys,
        };
        let refused = |k: &CopyKey, reason: String| Refused {
            key: k.key(),
            child: Some((cp.clone(), c.clone())),
            reason,
        };
        match &pointer {
            Err(Refusal::Unlinked(r)) => {
                out.unlinked
                    .extend(keys.iter().map(|k| refused(k, r.clone())));
            }
            Err(Refusal::Unread(r) | Refusal::Unreadable(r)) => {
                out.unread
                    .extend(keys.iter().map(|k| refused(k, r.clone())));
            }
            Err(Refusal::Invalid(r)) => {
                out.unread
                    .extend(keys.iter().map(|k| refused(k, r.to_string())));
            }
            Ok(p) => {
                for k in &keys {
                    match check(source, k, p) {
                        Ok(a) => accepted.push(a),
                        Err(Refusal::Unlinked(r)) => out.unlinked.push(refused(k, r)),
                        Err(Refusal::Unread(r)) => out.unread.push(refused(k, r)),
                        Err(Refusal::Unreadable(r)) => out.unreadable.push(refused(k, r)),
                        Err(Refusal::Invalid(r)) => out.invalid.push(refused(k, r.to_string())),
                    }
                }
            }
        }
    }

    // One record under one plain key: identical bytes are one copy,
    // different bytes a conflict.
    let mut by_plain: BTreeMap<String, Vec<Accepted>> = BTreeMap::new();
    for a in accepted {
        let plain = CopyKey::parse(&a.key)
            .map(|k| k.plain())
            .unwrap_or_else(|_| a.key.clone());
        let held = by_plain.entry(plain).or_default();
        if !held.iter().any(|h| h.sha256 == a.sha256) {
            held.push(a);
        }
    }
    let mut items = Vec::new();
    for (_, mut copies) in by_plain {
        if copies.len() == 1 {
            items.push(Item {
                copy: copies.remove(0),
                standing: None,
                open: false,
            });
        } else {
            out.conflicting.push(Conflict {
                identity: copies[0].identity.clone(),
                child: copies[0].child.clone(),
                question: copies.iter().any(|a| questions::is_question(&a.record)),
                copies,
            });
        }
    }
    judge(&mut items, standing);
    out.accepted = items;
    Ok(out)
}

/// [`enumerate`] over `receiver`'s reserved area under `backend`, with
/// the open state judged against `receiver`'s own entries.
pub fn enumerate_in(
    backend: &Backend,
    receiver: &str,
    child: Option<&str>,
) -> Result<Copies, String> {
    let source = source_for(backend, receiver)?;
    let standing = Standing {
        receiver: receiver.to_string(),
        own: crate::decisions::read::read_session(backend, receiver),
        host: backend,
    };
    let mut copies = enumerate(source.as_ref(), child, &standing)?;
    mark_gone(backend, &mut copies);
    Ok(copies)
}

/// Set [`Accepted::child_gone`] on every accepted and conflicting copy in
/// `copies`, as `backend`'s store reads it now.
pub fn mark_gone(backend: &Backend, copies: &mut Copies) {
    for item in &mut copies.accepted {
        item.copy.child_gone = child_gone(backend, &item.copy.bundle);
    }
    for conflict in &mut copies.conflicting {
        for copy in &mut conflict.copies {
            copy.child_gone = child_gone(backend, &copy.bundle);
        }
    }
}

/// Why [`find_copy`] found no copy to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindError {
    /// No copy in the area carries the identity.
    NotFound,
    /// Copies of it are held, and none passed the membership check: each
    /// refused key with why.
    Refused(Vec<Refused>),
    /// Accepted copies of it differ.
    Conflicting,
    /// The area couldn't be listed.
    Unreadable(String),
}

/// The accepted copy of the record whose identity is `identity`
/// (`<decider session id>/<record id>`) in `receiver`'s reserved area,
/// with its open state judged as `koto decisions copies` judges it. A copy
/// that is unlinked, unread or unreadable is never used.
pub fn find_copy(backend: &Backend, receiver: &str, identity: &str) -> Result<Item, FindError> {
    let copies = enumerate_in(backend, receiver, None).map_err(FindError::Unreadable)?;
    if let Some(item) = copies
        .accepted
        .into_iter()
        .find(|i| i.copy.identity == identity)
    {
        return Ok(item);
    }
    if copies.conflicting.iter().any(|c| c.identity == identity) {
        return Err(FindError::Conflicting);
    }
    let names = |r: &Refused| {
        CopyKey::parse(&r.key)
            .is_ok_and(|k| format!("{}/{}", k.decider_session_id, k.record_id) == identity)
    };
    let refused: Vec<Refused> = copies
        .unlinked
        .iter()
        .chain(&copies.unread)
        .chain(&copies.unreadable)
        .filter(|r| names(r))
        .cloned()
        .collect();
    if refused.is_empty() {
        Err(FindError::NotFound)
    } else {
        Err(FindError::Refused(refused))
    }
}

/// The reads a copied record is judged by: an index of the copy's record
/// and the decider's aimed entries it carries, beside `receiver`'s own
/// entries, and the copy host (the decider's place on the tree as its
/// bundle records it). Read again after a write to judge what it wrote.
pub struct CopyReads<'a> {
    pub index: Index,
    host: CopyHost<'a>,
}

impl CopyReads<'_> {
    /// The question host reads over the copy.
    pub fn runs(&self) -> Runs<'_> {
        Runs::new(&self.host)
    }
}

/// [`CopyReads`] for `copy`, held in `receiver`'s reserved area.
pub fn copy_reads<'a>(backend: &'a Backend, receiver: &str, copy: &Accepted) -> CopyReads<'a> {
    let own = crate::decisions::read::read_session(backend, receiver);
    let bundle = &copy.bundle;
    let holder = bundle.decider.name.clone();
    let mut bodies = vec![Entry::Decision(Box::new(copy.record.clone()))];
    bodies.extend(
        aimed_of(bundle)
            .into_iter()
            .map(|b| Entry::Decision(Box::new(b))),
    );
    let mut sessions: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    if holder != receiver {
        sessions.insert(holder.clone(), bodies);
    }
    sessions.insert(receiver.to_string(), own);
    CopyReads {
        index: Index::from_sessions(sessions),
        host: CopyHost {
            inner: backend,
            copied: BTreeSet::from([holder.clone()]),
            copied_ids: BTreeSet::from([bundle.decider.session_id.clone()]),
            trees: BTreeMap::from([(holder, tree_of(bundle))]),
        },
    }
}

// ===== Open or closed =====

/// The host reads for copied records: a decider known only from its copies
/// has no run, its person answers count as attested, and its place on the
/// tree is the one its bundle records. Everything else goes to `inner`.
struct CopyHost<'a> {
    inner: &'a dyn QuestionHost,
    copied: BTreeSet<String>,
    copied_ids: BTreeSet<String>,
    trees: BTreeMap<String, RaiserTree>,
}

impl QuestionHost for CopyHost<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        if self.copied.contains(session) {
            return Vec::new();
        }
        self.inner.run_predecessors(session)
    }

    // A person's answer in a copy reads as attested: it counts toward
    // closing the question it answers, the way the child could close it by
    // withdrawing, and it is never shown as verified.
    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        if self.copied.contains(holder) {
            return true;
        }
        self.inner.verified_in(holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        if self.copied_ids.contains(&body.session.id) {
            return true;
        }
        self.inner.attestation_verified(body, question)
    }

    fn raiser_tree(&self, raiser: &str) -> Option<RaiserTree> {
        match self.trees.get(raiser) {
            Some(t) => Some(t.clone()),
            None => self.inner.raiser_tree(raiser),
        }
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        match self.trees.get(raiser) {
            Some(t) => name == raiser || t.position == name || t.above.iter().any(|a| a == name),
            None => self.inner.in_raiser_tree(raiser, name),
        }
    }
}

/// The decider's place on the tree as `bundle` records it.
fn tree_of(bundle: &Bundle) -> RaiserTree {
    let above: Vec<String> = bundle
        .decider
        .owner_chain
        .iter()
        .map(|h| h.name.clone())
        .collect();
    let roots = vec![above
        .last()
        .cloned()
        .unwrap_or_else(|| bundle.position.name.clone())];
    RaiserTree {
        position: bundle.position.name.clone(),
        above,
        roots,
    }
}

/// The decider's entries a bundle carries beside its record: its aimed
/// entries, each kept only when it parses and names the decider.
fn aimed_of(bundle: &Bundle) -> Vec<DecisionBody> {
    bundle
        .aimed
        .iter()
        .filter(|a| area_of_root(&a.area).is_some() && is_decision_id(&a.id))
        .filter_map(|a| serde_json::from_str::<DecisionBody>(&a.body).ok())
        .filter(|b| {
            b.session.id == bundle.decider.session_id && b.session.name == bundle.decider.name
        })
        .collect()
}

/// Set each item's standing and open state: an index over the accepted
/// copies (never the conflicting ones) and the receiving session's own
/// entries, judged by the store's closing rule.
fn judge(items: &mut [Item], standing: &Standing<'_>) {
    let mut sessions: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut copied = BTreeSet::new();
    let mut copied_ids = BTreeSet::new();
    let mut trees = BTreeMap::new();
    for item in items.iter() {
        let bundle = &item.copy.bundle;
        let holder = bundle.decider.name.clone();
        if holder == standing.receiver {
            continue;
        }
        copied.insert(holder.clone());
        copied_ids.insert(bundle.decider.session_id.clone());
        trees
            .entry(holder.clone())
            .or_insert_with(|| tree_of(bundle));
        let mut bodies = vec![item.copy.record.clone()];
        bodies.extend(aimed_of(bundle));
        for body in bodies {
            let mark = (holder.clone(), body.session.id.clone(), body.id.clone());
            if seen.insert(mark) {
                sessions
                    .entry(holder.clone())
                    .or_default()
                    .push(Entry::Decision(Box::new(body)));
            }
        }
    }
    sessions.insert(standing.receiver.clone(), standing.own.clone());
    let index = Index::from_sessions(sessions);
    let host = CopyHost {
        inner: standing.host,
        copied,
        copied_ids,
        trees,
    };
    let runs = Runs::new(&host);
    for item in items.iter_mut() {
        let record = &item.copy.record;
        if !questions::is_question(record) {
            continue;
        }
        let resolution = questions::resolve(&index, &runs, record);
        item.standing = Some(questions::standing_kind(&resolution));
        item.open = questions::is_open(&index, &runs, record);
    }
}

// ===== Display helpers =====

impl Copies {
    /// The children whose first-copy time is later than their earliest
    /// copied record: one per child and decider, direct copies only (a
    /// carried envelope's time is the carrier's to vouch for).
    ///
    /// The record whose copy started the copying is written a moment
    /// before its copy, so its time is always a little earlier than the
    /// first-copy time; its bundle is the one written at the first-copy
    /// time itself, and it doesn't count. Any other copied record from
    /// before the first-copy time was copied later, so the records around
    /// it may not all have been.
    pub fn may_be_missing(&self) -> Vec<MayBeMissing> {
        let mut by: BTreeMap<(String, String, String), MayBeMissing> = BTreeMap::new();
        for item in &self.accepted {
            let a = &item.copy;
            let b = &a.bundle;
            let earlier = a.record.time < b.first_copy_at && b.written_at != b.first_copy_at;
            if a.kind != Kind::Bundle || !earlier {
                continue;
            }
            let k = (
                a.child.prefix.clone(),
                a.child.name.clone(),
                b.decider.session_id.clone(),
            );
            let m = by.entry(k).or_insert_with(|| MayBeMissing {
                child: (a.child.prefix.clone(), a.child.name.clone()),
                decider: b.decider.name.clone(),
                decider_session_id: b.decider.session_id.clone(),
                first_copy_at: b.first_copy_at.clone(),
                earliest: a.record.time.clone(),
            });
            if a.record.time < m.earliest {
                m.earliest = a.record.time.clone();
            }
            if b.first_copy_at < m.first_copy_at {
                m.first_copy_at = b.first_copy_at.clone();
            }
        }
        by.into_values().collect()
    }
}

/// Whether `body` is a person's answer: shown as attested, never verified.
pub fn is_person_answer(body: &DecisionBody) -> bool {
    body.kind == "answer" && questions::person_handle(body).is_some()
}

/// Whether the session that decided `bundle`'s record is gone from this
/// host's store: no session of its name, or one whose session id or prefix
/// isn't the decider's. [`original_in`] reads the original only when this
/// is false.
pub fn child_gone(backend: &Backend, bundle: &Bundle) -> bool {
    let local = local_of(backend);
    let name = &bundle.decider.name;
    if !is_session_name(name) || !local.exists(name) {
        return true;
    }
    match super::session_id_of(backend, name) {
        Ok(sid) if sid == bundle.decider.session_id => {}
        _ => return true,
    }
    hex_prefix(backend, &Place::new("", name.clone())).as_deref()
        != Some(bundle.decider.prefix.as_str())
}

/// The record's original in its deciding session's store on this host,
/// while that session exists with the decider's session id and prefix: its
/// stored bytes, or `None` once it is gone (the copy is shown instead).
pub fn original_in(backend: &Backend, bundle: &Bundle) -> Option<String> {
    if child_gone(backend, bundle) {
        return None;
    }
    let local = local_of(backend);
    let name = &bundle.decider.name;
    let area = area_of_root(&bundle.record.area)?;
    let path = key_path(&local.ctx_path(name), &area.key(&bundle.record.id));
    let bytes = read_bounded(&path, MAX_BODY_BYTES as u64).ok()?;
    String::from_utf8(bytes).ok()
}

/// The filters `koto decisions copies` takes beside `--child`; each one
/// given must hold (AND).
#[derive(Debug, Clone, Default)]
pub struct Filters {
    /// A decision's name: its question, label, `what` or key subject
    /// field, or its record id. Entries aimed at a matching record match
    /// too.
    pub decision: Option<String>,
    /// The decider's session name or session id.
    pub decider: Option<String>,
    /// Text in the record, its question content or its aimed entries.
    pub grep: Option<String>,
    /// The record's time is at or after this.
    pub since: Option<String>,
    /// The record's time is before this.
    pub until: Option<String>,
}

fn named(body: &DecisionBody, name: &str) -> bool {
    body.id == name
        || ["question", "label", "what", "key"]
            .iter()
            .any(|f| body.subject.get(*f).and_then(|v| v.as_str()) == Some(name))
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        self.decision.is_none()
            && self.decider.is_none()
            && self.grep.is_none()
            && self.since.is_none()
            && self.until.is_none()
    }

    fn holds(&self, a: &Accepted, named_ids: &BTreeSet<(String, String)>) -> bool {
        let r = &a.record;
        let decision = self.decision.as_deref().is_none_or(|n| {
            named(r, n)
                || r.target
                    .as_ref()
                    .is_some_and(|t| named_ids.contains(&(t.id.clone(), t.decision.clone())))
        });
        let decider = self
            .decider
            .as_deref()
            .is_none_or(|d| a.bundle.decider.name == d || a.bundle.decider.session_id == d);
        let grep = self.grep.as_deref().is_none_or(|g| {
            a.bundle.record.body.contains(g)
                || a.bundle.packets.values().any(|p| p.contains(g))
                || a.bundle.aimed.iter().any(|x| x.body.contains(g))
        });
        let since = self.since.as_deref().is_none_or(|t| r.time.as_str() >= t);
        let until = self.until.as_deref().is_none_or(|t| r.time.as_str() < t);
        decision && decider && grep && since && until
    }

    /// Keep the accepted and conflicting copies every given filter holds
    /// for, judged by their records. The groups that weren't accepted have
    /// no record to judge, so these filters leave them listed; only
    /// `--child` narrows them.
    pub fn apply(&self, copies: &mut Copies) {
        if self.is_empty() {
            return;
        }
        let named_ids: BTreeSet<(String, String)> = match &self.decision {
            None => BTreeSet::new(),
            Some(n) => copies
                .accepted
                .iter()
                .map(|i| &i.copy)
                .chain(copies.conflicting.iter().flat_map(|c| c.copies.iter()))
                .filter(|a| named(&a.record, n))
                .map(|a| (a.record.session.id.clone(), a.record.id.clone()))
                .collect(),
        };
        copies.accepted.retain(|i| self.holds(&i.copy, &named_ids));
        copies
            .conflicting
            .retain(|c| c.copies.iter().any(|a| self.holds(a, &named_ids)));
    }
}
