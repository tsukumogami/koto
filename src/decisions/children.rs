//! The reserved area a child's decision copies land in
//! (DESIGN-teardown-handoff.md, Decision 1 and Key Interfaces).
//!
//! Every record a session writes while some session is responsible for it
//! is copied, at record time, into that receiving session's
//! `ctx/koto/children/`, so the parent can still find the decision, and the
//! context around it, after the child is gone. A copy is one create-only
//! object, a *bundle*, at
//! `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>`: `<C-prefix>/<C>`
//! is the child's position (the segments of its children pointer), `<D>` is
//! the deciding session's id and `<record-id>` its decision id. A carried
//! entry is an *envelope* around the original bundle's bytes, at the flat
//! `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D-session-id>/<record-id>`.
//!
//! This module is the only place a `koto/children/` key is built and
//! [`put_copy`] the only routine that puts one. Every key comes from checked
//! segments ([`is_workspace_prefix`], [`is_session_name`], [`is_target_id`],
//! [`is_decision_id`]); none is ever taken from a bundle.
//!
//! The receiving session is the one responsible for the child
//! ([`route::responsible_for`]): the nearest reachable session up its chain,
//! past a gone session along the child's recorded owner chain. When none is
//! reachable the record is written with no copy and no spool. A spooled
//! copy is re-aimed at the session responsible when it is retried, with the
//! same bytes and the same key.
//!
//! The receiving session accepts a copy only from a child session it has a
//! record of ([`read::membership`]): the children pointer the child's anchor
//! wrote as it opened, or a *delivery link*. [`admit`] writes the link,
//! create-only, under the session routing has just found, when the pointer
//! doesn't name the child's current session: it was redirected here, no
//! anchor holds it, or its anchor was reopened. A copy is delivered only
//! once the receiving session accepts it. One it refuses leaves the child
//! marked unchecked ([`unchecked`]) rather than its spool in place, which
//! would refuse every later record.
//!
//! The child keeps two records of its own beside its state file, outside
//! `ctx/`, so no context-store write reaches them: its owner chain
//! ([`owner_chain`]), rewritten at each copy write, and its first-copy time,
//! written once and carried in every bundle as `first_copy_at`. The owner
//! chain's entry type ([`Holder`]) and its read live in
//! [`super::owner_chain`], below both this module and routing; the write is
//! here.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

pub use super::owner_chain::Holder;
pub(crate) use super::owner_chain::{read_bounded, read_bounded_if_present};

use super::body::DecisionBody;
use super::route::{self, Place, Responsible, RouteError, StoreReads, TreeReads};
use super::store::{is_target_id, key_path, Area};
use super::{is_decision_id, DecisionError, DECISIONS_AREA};
use crate::session::fleet::{
    child_link_key, is_session_name, is_workspace_prefix, pointer_bytes, FleetBucket, PointerBody,
};
use crate::session::local::LocalBackend;
use crate::session::{Backend, SessionBackend};

pub mod carry;
pub mod orphaned;
pub mod owed;
pub mod read;
pub(crate) mod settlers;
pub mod spool;
pub mod start_copy;
pub(crate) mod unchecked;
pub(crate) mod whereabouts;

#[cfg(test)]
pub(crate) mod tests;

pub use read::{
    enumerate, enumerate_in, original_in, read_copy, read_copy_in, source_for, Accepted,
    BucketSource, Carried, Conflict, Copies, CopyKey, CopySource, Filters, Item, LocalSource,
    MayBeMissing, PointerRead, Refusal, Refused, Standing, MAX_KEY_DEPTH,
};

/// The reserved area's root, under the receiving session's `ctx/`.
pub const AREA: &str = "koto/children";

/// The path segment a carried envelope sits under.
pub const CARRIED: &str = "carried";

/// The bundle format version.
pub const BUNDLE_VERSION: u32 = 1;

/// The envelope format version.
pub const ENVELOPE_VERSION: u32 = 1;

/// The most bytes a serialized bundle may hold.
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024;

/// The most bytes a serialized envelope may hold.
pub const MAX_ENVELOPE_BYTES: usize = 72 * 1024;

/// How many hex digits of the bundle's sha256 a suffixed key carries.
const SUFFIX_HEX: usize = 16;

/// The first-copy-time record's file, in the child's session directory.
const FIRST_COPY_FILE: &str = "children-first-copy-at";

/// The error codes a copy refusal carries.
pub mod codes {
    /// A copy is still owed, so the next record that needs one is refused.
    pub const COPY_OWED: &str = "decision_copy_owed";
    /// The receiving session couldn't be resolved, so nothing was written.
    pub const COPY_UNRESOLVED: &str = "decision_copy_unresolved";
    /// The copy couldn't be spooled, so nothing was written.
    pub const COPY_SPOOL_FAILED: &str = "decision_copy_spool_failed";
    /// The copy asked for isn't accepted: its key failed its checks, it is
    /// unlinked, or its key and bundle disagree.
    pub const COPY_NOT_ACCEPTED: &str = "decision_copy_not_accepted";
    /// The reserved area or a children pointer couldn't be read, so nothing
    /// is reported as accepted or as missing.
    pub const COPIES_UNREAD: &str = "decision_copies_unread";
}

// ===== Format =====

/// The deciding session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decider {
    pub prefix: String,
    pub name: String,
    pub session_id: String,
    /// The directory the session's template was loaded from, or empty.
    pub template: String,
    pub template_hash: String,
    /// The decider's owner chain at write time, nearest first.
    pub owner_chain: Vec<Holder>,
}

/// A stored record: its area root, its id and its exact stored bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordPart {
    pub area: String,
    pub id: String,
    pub body: String,
}

/// A child's decision copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub v: u32,
    pub koto_version: String,
    pub written_at: String,
    pub first_copy_at: String,
    /// The pointer holder: the child's position.
    pub position: Holder,
    pub decider: Decider,
    pub record: RecordPart,
    /// Question content (`koto/packets/<id>`) by escalation id.
    pub packets: BTreeMap<String, String>,
    /// The decider's own entries aimed at the record at write time.
    pub aimed: Vec<RecordPart>,
    /// The events the record cites, inlined.
    pub events: Vec<serde_json::Value>,
}

impl Bundle {
    /// The bundle as it is stored and put.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("the copy can't be serialized: {e}"))
    }
}

fn cap_text(what: &str, cap: usize) -> String {
    format!("the {what} is larger than {cap} bytes, the most a {what} may hold")
}

/// Parse `bytes` as a bundle: within [`MAX_BUNDLE_BYTES`], the format's
/// version, every holder's segments checked, and a decision id and area
/// root that can name a record.
pub fn parse_bundle(bytes: &[u8]) -> Result<Bundle, String> {
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(cap_text("decision copy", MAX_BUNDLE_BYTES));
    }
    let bundle: Bundle =
        serde_json::from_slice(bytes).map_err(|e| format!("the copy doesn't parse: {e}"))?;
    if bundle.v != BUNDLE_VERSION {
        return Err(format!(
            "the copy's version {} isn't {BUNDLE_VERSION}",
            bundle.v
        ));
    }
    if let Some(p) = bundle.position.problem() {
        return Err(format!("the copy's position doesn't check out: {p}"));
    }
    let decider = Holder {
        prefix: bundle.decider.prefix.clone(),
        name: bundle.decider.name.clone(),
        session_id: bundle.decider.session_id.clone(),
    };
    if let Some(p) = decider.problem() {
        return Err(format!("the copy's decider doesn't check out: {p}"));
    }
    if let Some(p) = bundle.decider.owner_chain.iter().find_map(Holder::problem) {
        return Err(format!("the copy's owner chain doesn't check out: {p}"));
    }
    if !is_decision_id(&bundle.record.id) {
        return Err("the copy's record id isn't a decision id".to_string());
    }
    if area_of_root(&bundle.record.area).is_none() {
        return Err("the copy's record area isn't a decision area".to_string());
    }
    Ok(bundle)
}

/// The area whose root is `root` (`koto/decisions` or
/// `koto/aimed/<target>`), or `None`.
pub fn area_of_root(root: &str) -> Option<Area> {
    let (area, id) = Area::of_key(&format!("{root}/000000000001"))?;
    let ok = id == "000000000001"
        && match &area {
            Area::Decisions => true,
            Area::Aimed(t) => is_target_id(t),
            // Only a replace files a record under `koto/copies/`; a child's
            // copy never comes from there.
            Area::Copies(_) => false,
        };
    ok.then_some(area)
}

/// The root of `area` (its key without the id).
pub fn area_root(area: &Area) -> String {
    match area {
        Area::Decisions => DECISIONS_AREA.to_string(),
        Area::Aimed(_) | Area::Copies(_) => area
            .key("x")
            .strip_suffix("/x")
            .expect("an area key ends in its id")
            .to_string(),
    }
}

/// A carried entry: the original bundle's bytes, unchanged, the sessions
/// it passed through (nearest first) and the children pointer body it was
/// accepted under at each of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub bundle: Vec<u8>,
    pub via: Vec<Holder>,
    pub pointers: Vec<PointerBody>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeWire {
    v: u32,
    bundle: Box<RawValue>,
    via: Vec<Holder>,
    pointers: Vec<PointerBody>,
}

impl Envelope {
    /// Wrap the bundle `bundle` for its first carry, through `via`, accepted
    /// under `pointer`. Refused when `bundle` isn't a bundle.
    pub fn wrap(bundle: &[u8], via: Holder, pointer: PointerBody) -> Result<Envelope, String> {
        parse_bundle(bundle)?;
        if let Some(p) = via.problem() {
            return Err(format!("the envelope's holder doesn't check out: {p}"));
        }
        Ok(Envelope {
            bundle: bundle.to_vec(),
            via: vec![via],
            pointers: vec![pointer],
        })
    }

    /// The same envelope carried one more hop, through `via`, accepted under
    /// `pointer`: the bundle's bytes stay as they were and the new level goes
    /// first. Its key keeps the same flat tail ([`Target::carried`]).
    pub fn rewrap(mut self, via: Holder, pointer: PointerBody) -> Result<Envelope, String> {
        if let Some(p) = via.problem() {
            return Err(format!("the envelope's holder doesn't check out: {p}"));
        }
        self.via.insert(0, via);
        self.pointers.insert(0, pointer);
        Ok(self)
    }

    /// The envelope as it is stored and put, refused past
    /// [`MAX_ENVELOPE_BYTES`].
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let text = String::from_utf8(self.bundle.clone())
            .map_err(|_| "the envelope's bundle isn't UTF-8".to_string())?;
        let wire = EnvelopeWire {
            v: ENVELOPE_VERSION,
            bundle: RawValue::from_string(text)
                .map_err(|e| format!("the envelope's bundle isn't JSON: {e}"))?,
            via: self.via.clone(),
            pointers: self.pointers.clone(),
        };
        let bytes = serde_json::to_vec(&wire)
            .map_err(|e| format!("the envelope can't be serialized: {e}"))?;
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(cap_text("carried envelope", MAX_ENVELOPE_BYTES));
        }
        Ok(bytes)
    }

    /// The bundle the envelope carries.
    pub fn inner(&self) -> Result<Bundle, String> {
        parse_bundle(&self.bundle)
    }
}

/// Parse `bytes` as an envelope: within [`MAX_ENVELOPE_BYTES`], one pointer
/// per level, every level's segments checked, and a `bundle` that parses as
/// a bundle ([`parse_bundle`]).
pub fn parse_envelope(bytes: &[u8]) -> Result<Envelope, String> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(cap_text("carried envelope", MAX_ENVELOPE_BYTES));
    }
    let wire: EnvelopeWire =
        serde_json::from_slice(bytes).map_err(|e| format!("the envelope doesn't parse: {e}"))?;
    if wire.v != ENVELOPE_VERSION {
        return Err(format!(
            "the envelope's version {} isn't {ENVELOPE_VERSION}",
            wire.v
        ));
    }
    if wire.via.is_empty() || wire.via.len() != wire.pointers.len() {
        return Err("the envelope doesn't hold one pointer for each level".to_string());
    }
    if let Some(p) = wire.via.iter().find_map(Holder::problem) {
        return Err(format!("the envelope's via doesn't check out: {p}"));
    }
    let bundle = wire.bundle.get().as_bytes().to_vec();
    parse_bundle(&bundle).map_err(|e| format!("the envelope's bundle is refused: {e}"))?;
    Ok(Envelope {
        bundle,
        via: wire.via,
        pointers: wire.pointers,
    })
}

// ===== Keys =====

/// What a copy object holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Bundle,
    Envelope,
}

/// Where a copy goes: the receiving session and the key under its `ctx/`.
/// Built only from checked segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    receiver: Place,
    key: String,
    kind: Kind,
}

/// Whether `receiver` can receive a copy: a session name, and a prefix that
/// is empty (the local backend) or 16 lowercase hex digits.
fn receiver_ok(receiver: &Place) -> bool {
    is_session_name(&receiver.name)
        && (receiver.prefix.is_empty() || is_workspace_prefix(&receiver.prefix))
}

impl Target {
    /// A direct child's bundle: `koto/children/<C-prefix>/<C>/<D>/<record>`.
    pub fn copy(
        receiver: Place,
        position: &Holder,
        decider_session_id: &str,
        record_id: &str,
    ) -> Option<Target> {
        (receiver_ok(&receiver)
            && position.problem().is_none()
            && is_target_id(decider_session_id)
            && is_decision_id(record_id))
        .then(|| Target {
            key: format!(
                "{AREA}/{}/{}/{decider_session_id}/{record_id}",
                position.prefix, position.name
            ),
            receiver,
            kind: Kind::Bundle,
        })
    }

    /// A carried envelope, under the segments of `holder`, the session being
    /// carried for:
    /// `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D>/<record>`.
    /// A second hop builds the same tail under the new holder.
    pub fn carried(
        receiver: Place,
        holder: &Holder,
        decider_session_id: &str,
        record_id: &str,
    ) -> Option<Target> {
        (receiver_ok(&receiver)
            && holder.problem().is_none()
            && is_target_id(decider_session_id)
            && is_decision_id(record_id))
        .then(|| Target {
            key: format!(
                "{AREA}/{}/{}/{}/{CARRIED}/{decider_session_id}/{record_id}",
                holder.prefix, holder.name, holder.session_id
            ),
            receiver,
            kind: Kind::Envelope,
        })
    }

    pub fn receiver(&self) -> &Place {
        &self.receiver
    }

    /// The key under the receiving session's `ctx/`.
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The same key in another receiving session: a re-aim.
    pub fn reaimed(&self, receiver: Place) -> Option<Target> {
        receiver_ok(&receiver).then(|| Target {
            receiver,
            key: self.key.clone(),
            kind: self.kind,
        })
    }
}

/// The key `plain` with the first 16 hex digits of `bytes`' sha256: where a
/// copy goes when different bytes already hold the plain key.
pub fn suffixed_key(plain: &str, bytes: &[u8]) -> String {
    let hash = crate::cache::sha256_hex(bytes);
    format!("{plain}~{}", &hash[..SUFFIX_HEX])
}

// ===== The put =====

/// What [`put_copy`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Put {
    /// The copy was created at its key.
    Written { key: String },
    /// The same bytes were already there: written.
    Present { key: String },
    /// Different bytes held the plain key, so the copy went to the suffixed
    /// key ([`suffixed_key`]).
    Suffixed { key: String },
}

/// The re-check a put into a workflow position runs once the copy is put:
/// `None`, the default, re-checks nothing.
pub type Fence<'a> = Option<&'a dyn Fn(&Target) -> Result<(), String>>;

enum Created {
    Yes,
    Held(Vec<u8>),
}

/// Put `bytes` at `target`, create-only: the one routine that puts a copy.
/// The bytes must parse as the target's kind. A key already holding the
/// same bytes counts as written; one holding different bytes sends the copy
/// to the hash-suffixed key, also create-only. A copy it created is told
/// to [`super::question_line`], which writes the home wake file's line when
/// it is about a question; a held one, or a second put of the same bytes,
/// isn't. `fence` runs after the put.
pub(crate) fn put_copy(
    backend: &Backend,
    target: &Target,
    bytes: &[u8],
    fence: Fence<'_>,
) -> Result<Put, String> {
    match target.kind {
        Kind::Bundle => parse_bundle(bytes).map(drop)?,
        Kind::Envelope => parse_envelope(bytes).map(drop)?,
    }
    let put_at = |key: &str| {
        let created = create(backend, &target.receiver, key, bytes)?;
        if matches!(created, Created::Yes) {
            super::question_line::copied(backend, &target.receiver, target.kind, bytes);
        }
        Ok::<_, String>(created)
    };
    let put = match put_at(&target.key)? {
        Created::Yes => Put::Written {
            key: target.key.clone(),
        },
        Created::Held(held) if held == bytes => Put::Present {
            key: target.key.clone(),
        },
        Created::Held(_) => {
            let alt = suffixed_key(&target.key, bytes);
            match put_at(&alt)? {
                Created::Yes => Put::Suffixed { key: alt },
                Created::Held(held) if held == bytes => Put::Suffixed { key: alt },
                Created::Held(_) => {
                    return Err(format!(
                        "other bytes hold both {} and {alt} in '{}'",
                        target.key, target.receiver.name
                    ))
                }
            }
        }
    };
    if let Some(check) = fence {
        check(target)?;
    }
    Ok(put)
}

fn create(backend: &Backend, receiver: &Place, key: &str, bytes: &[u8]) -> Result<Created, String> {
    match backend {
        Backend::Local(local) => create_local(local, receiver, key, bytes),
        Backend::Cloud(cloud) => {
            if !is_workspace_prefix(&receiver.prefix) {
                return Err(format!(
                    "the receiving session '{}' has no workspace prefix",
                    receiver.name
                ));
            }
            let object = format!("{}/{}/ctx/{key}", receiver.prefix, receiver.name);
            if cloud.fleet_create_checked(&object, bytes)? {
                return Ok(Created::Yes);
            }
            match cloud.fleet_get(&object, MAX_ENVELOPE_BYTES)? {
                Some(held) => Ok(Created::Held(held)),
                None => Err(format!("{object} refused the put but holds nothing")),
            }
        }
    }
}

fn create_local(
    local: &LocalBackend,
    receiver: &Place,
    key: &str,
    bytes: &[u8],
) -> Result<Created, String> {
    if !local.exists(&receiver.name) {
        return Err(format!(
            "the receiving session '{}' isn't in this host's store",
            receiver.name
        ));
    }
    let session_dir = SessionBackend::session_dir(local, &receiver.name);
    let ctx = local.ctx_path(&receiver.name);
    if let Err(e) = std::fs::create_dir(&ctx) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(format!(
                "the receiving session's context can't be made: {e}"
            ));
        }
    }
    match super::store::publish_create_only(&session_dir, &ctx, key, bytes) {
        Ok(true) => Ok(Created::Yes),
        Ok(false) => read_bounded(&key_path(&ctx, key), MAX_ENVELOPE_BYTES as u64)
            .map(Created::Held)
            .map_err(|e| format!("{key} in '{}' {e}", receiver.name)),
        Err(e) => Err(format!("{e:#}")),
    }
}

// ===== The receiving session =====

/// Who receives a session's copies, and the chain above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Receiving {
    pub receiver: Place,
    pub position: Holder,
    pub owner_chain: Vec<Holder>,
}

/// The workspace prefix of `place` as a key segment: the store's prefix
/// under the local backend, else the place's own or its home's.
pub(crate) fn hex_prefix(backend: &Backend, place: &Place) -> Option<String> {
    let prefix = match backend {
        Backend::Local(local) => crate::session::fleet::local_store_prefix(local)?,
        Backend::Cloud(cloud) if place.prefix.is_empty() => cloud.home(&place.name),
        Backend::Cloud(_) => place.prefix.clone(),
    };
    is_workspace_prefix(&prefix).then_some(prefix)
}

/// The session that receives copies of `session`'s records, the session
/// responsible for it ([`route::responsible_from`]), with the session's
/// position and owner chain; `None` when no session up its chain is
/// reachable, so nothing is copied. `Err` when a read failed and nothing
/// was decided.
pub(crate) fn receiving_session(
    backend: &Backend,
    session: &str,
) -> Result<Option<Receiving>, String> {
    Ok(match reception(backend, session)? {
        Reception::Receiving(r) => Some(r),
        Reception::Unreached { .. } | Reception::Unplaced => None,
    })
}

/// Where `session`'s copies go, as [`receiving_session`] reads it, keeping
/// apart the two ways nothing is copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reception {
    /// The session responsible for it is reachable.
    Receiving(Receiving),
    /// No session up its chain is reachable; `climbed` names the sessions
    /// passed on the way, nearest first.
    Unreached { climbed: Vec<String> },
    /// It has no position to judge from (not in the tree, or no live
    /// owner of its place): nothing it records is a child's to copy.
    Unplaced,
}

/// [`receiving_session`], telling an unreached session from an unplaced
/// one. `Err` when a read failed and nothing was decided.
pub(crate) fn reception(backend: &Backend, session: &str) -> Result<Reception, String> {
    let reads = StoreReads::new(backend);
    let me = reads.local_place(session);
    let (position, seen) = match route::position_of(&reads, &me) {
        Ok(found) => found,
        Err(RouteError::Unreadable(e)) => return Err(e),
        Err(_) => return Ok(Reception::Unplaced),
    };
    let receiver = match route::responsible_from(&reads, &me, &position, &seen)? {
        Responsible::Reached(p) => p,
        Responsible::Unreached { climbed } => return Ok(Reception::Unreached { climbed }),
    };
    let position = holder_of(backend, &position, seen.session_id.clone())?;
    let mut owner_chain = Vec::new();
    for place in route::chain_up(&reads, &receiver)? {
        let Some(s) = reads.read(&place)? else {
            break;
        };
        owner_chain.push(holder_of(backend, &place, s.session_id)?);
    }
    Ok(Reception::Receiving(Receiving {
        receiver,
        position,
        owner_chain,
    }))
}

/// The session at `place`, whose session id is `sid`, as a holder.
fn holder_of(backend: &Backend, place: &Place, sid: String) -> Result<Holder, String> {
    let prefix = hex_prefix(backend, place)
        .ok_or_else(|| format!("'{}' has no workspace prefix", place.name))?;
    Ok(Holder {
        prefix,
        name: place.name.clone(),
        session_id: sid,
    })
}

/// Where a session's copies go as routing has just resolved it: the only
/// session a delivery link may be written under, and the only holder one
/// may be written for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Aim {
    pub receiver: Place,
    /// The session's own position, when it has one to send from.
    pub position: Option<Holder>,
}

/// The aim of `session`'s spooled copies, asked again before a retry: the
/// session responsible for it ([`route::responsible_for`]). `None` when
/// none is reachable, so the spooled target is kept; `Err` when a read
/// failed, so nothing is known about where they go.
pub(crate) fn aim(backend: &Backend, session: &str) -> Result<Option<Aim>, String> {
    let reads = StoreReads::new(backend);
    let me = reads.local_place(session);
    let (responsible, position) = match route::position_of(&reads, &me) {
        Ok((place, seen)) => (
            route::responsible_from(&reads, &me, &place, &seen)?,
            Some(holder_of(backend, &place, seen.session_id.clone())?),
        ),
        Err(RouteError::Unreadable(e)) => return Err(e),
        Err(RouteError::Unknown) => (route::responsible_for(&reads, &me)?, None),
        Err(_) => return Ok(None),
    };
    Ok(match responsible {
        Responsible::Reached(receiver) => Some(Aim { receiver, position }),
        Responsible::Unreached { .. } => None,
    })
}

// ===== Delivery =====

/// What a receiving session says of a copy's holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admission {
    /// It vouches for the holder, by the record named.
    Accepted(read::Voucher),
    /// It doesn't, and no link may be written that would make it: why.
    Refused(String),
}

/// Ask `receiver` whether it vouches for `holder`, by the reader's own rule
/// ([`read::membership`]), writing the holder's delivery link when nothing
/// does and the link is the sender's to write: only when `aim` names both
/// this receiver and this holder, so a target or a holder that came from a
/// file is checked and never linked. `Err` when a read or the link's write
/// failed, so nothing was decided and the copy is still owed.
pub(crate) fn admit(
    backend: &Backend,
    aim: Option<&Aim>,
    receiver: &Place,
    holder: &Holder,
) -> Result<Admission, String> {
    let source = read::source_at(backend, receiver)?;
    let (prefix, name, sid) = (&holder.prefix, &holder.name, &holder.session_id);
    let ask = || {
        read::membership(
            &source.get_pointer(prefix, name),
            || source.get_link(prefix, name, sid),
            sid,
        )
    };
    let mut refusal = match ask() {
        Ok(by) => return Ok(Admission::Accepted(by)),
        Err(refusal) => refusal,
    };
    let own = aim.is_some_and(|a| &a.receiver == receiver && a.position.as_ref() == Some(holder));
    if let Some(key) = child_link_key(prefix, name, sid).filter(|_| own) {
        match create(backend, receiver, &key, &pointer_bytes(sid)?)? {
            Created::Yes => return Ok(Admission::Accepted(read::Voucher::Link)),
            // The link is there after all: another command wrote it since
            // the rule was asked, or the read of it failed then. Ask again.
            Created::Held(_) => match ask() {
                Ok(by) => return Ok(Admission::Accepted(by)),
                Err(again) => refusal = again,
            },
        }
    }
    match refusal {
        Refusal::Unread(why) => Err(why),
        Refusal::Unlinked(why) | Refusal::Unreadable(why) => Ok(Admission::Refused(why)),
        Refusal::Invalid(why) => Ok(Admission::Refused(why.to_string())),
    }
}

/// The two writes a delivery makes: straight to the store ([`Direct`]), or
/// through a stand-in that counts or refuses them. `koto session ensure`
/// passes one that refuses once its deadline has passed.
pub(crate) trait Deliver {
    fn admit(
        &mut self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String>;
    fn put(&mut self, target: &Target, bytes: &[u8]) -> Result<Put, String>;
}

/// [`Deliver`] over the backend itself.
pub(crate) struct Direct<'b>(pub &'b Backend);

impl Deliver for Direct<'_> {
    fn admit(
        &mut self,
        aim: Option<&Aim>,
        receiver: &Place,
        holder: &Holder,
    ) -> Result<Admission, String> {
        admit(self.0, aim, receiver, holder)
    }

    fn put(&mut self, target: &Target, bytes: &[u8]) -> Result<Put, String> {
        put_handing_over(self.0, target, bytes)
    }
}

/// [`put_copy`] with the late-copy re-check as its fence
/// ([`start_copy::recheck`]): a copy that lands in a run already handed to
/// its successor goes to the successor too. Every writer that puts a copy
/// outside a test puts it here.
pub(crate) fn put_handing_over(
    backend: &Backend,
    target: &Target,
    bytes: &[u8],
) -> Result<Put, String> {
    let check = |t: &Target| start_copy::recheck(backend, t, bytes);
    put_copy(backend, target, bytes, Some(&check))
}

/// How a send that didn't fail ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sent {
    /// The copy is in place and the receiving session accepts it.
    Delivered(Put),
    /// The receiving session doesn't accept it: why. Sending the same bytes
    /// again can't change that.
    Refused(String),
}

/// One run of sends, asking each receiving session about each holder once.
struct Sender<'d> {
    by: &'d mut dyn Deliver,
    asked: Vec<((Place, Holder), Result<Admission, String>)>,
}

impl<'d> Sender<'d> {
    fn new(by: &'d mut dyn Deliver) -> Sender<'d> {
        Sender {
            by,
            asked: Vec::new(),
        }
    }

    /// Put `bytes` at `target` and say whether the receiving session
    /// accepts them, by the reader's whole check. Bytes that fail the check
    /// themselves aren't put. A copy nothing vouches for is put all the
    /// same, so it shows as unlinked where a person looks for it. `Err` when
    /// a read or a write failed: the copy is still owed.
    fn send(&mut self, aim: Option<&Aim>, target: &Target, bytes: &[u8]) -> Result<Sent, String> {
        let parsed = CopyKey::parse(target.key())
            .map_err(Refusal::Invalid)
            .and_then(|key| read::parse_copy(&key, bytes));
        let holder = match parsed {
            Ok(parsed) => parsed.holder,
            Err(Refusal::Invalid(why)) => return Ok(Sent::Refused(why.to_string())),
            Err(Refusal::Unlinked(why) | Refusal::Unread(why) | Refusal::Unreadable(why)) => {
                return Ok(Sent::Refused(why))
            }
        };
        let about = (target.receiver().clone(), holder);
        let admission = match self.asked.iter().find(|(asked, _)| *asked == about) {
            Some((_, answer)) => answer.clone(),
            None => {
                let answer = self.by.admit(aim, &about.0, &about.1);
                self.asked.push((about, answer.clone()));
                answer
            }
        }?;
        let put = self.by.put(target, bytes)?;
        Ok(match admission {
            Admission::Accepted(_) => Sent::Delivered(put),
            Admission::Refused(why) => Sent::Refused(why),
        })
    }
}

/// Record that the copy of `decider`'s record `record` was refused: the
/// session's unchecked mark first, then its spool removed. A spool would
/// refuse every later record in the session while it stayed, and sending it
/// again changes nothing; the mark keeps the session until `koto session
/// ensure` finds each copy accepted. Run under the session's lock, so no
/// run of `ensure` clears the mark in between. `Err`, with the spool left,
/// when the mark can't be made.
fn refuse_copy(
    local: &LocalBackend,
    session: &str,
    decider: &str,
    record: &str,
) -> Result<(), String> {
    unchecked::mark(local, session)?;
    spool::remove(local, decider, record);
    Ok(())
}

/// The warning for a copy that was sent and refused.
pub(crate) fn warn_refused(session: &str, key: &str, why: &str) {
    eprintln!(
        "warning: the decision copy at {key} from '{session}' isn't accepted by the session it \
         was sent to ({why}); '{session}' is kept until `koto session ensure` finds it accepted"
    );
}

// ===== The child's own records =====

fn record_path(local: &LocalBackend, session: &str, file: &str) -> PathBuf {
    SessionBackend::session_dir(local, session).join(file)
}

/// `session`'s recorded owner chain, nearest first: empty before its first
/// copy. Reads only ([`super::owner_chain::read`]); the resolver follows it
/// past a gone session.
pub fn owner_chain(local: &LocalBackend, session: &str) -> Result<Vec<Holder>, String> {
    super::owner_chain::read(local, session)
}

/// `session`'s first-copy time, when it has one.
pub fn first_copy_at(local: &LocalBackend, session: &str) -> Option<String> {
    let path = record_path(local, session, FIRST_COPY_FILE);
    let bytes = read_bounded(&path, 64).ok()?;
    String::from_utf8(bytes).ok().filter(|t| !t.is_empty())
}

/// Write `bytes` at `path` through a synced temporary file in its
/// directory.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().expect("a record file has a directory");
    let mut tmp = tempfile::Builder::new()
        .prefix(".koto-children-")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Record `chain` as `session`'s owner chain, and `first` as its first-copy
/// time when it has none yet. This module is the only writer of either.
fn remember(
    local: &LocalBackend,
    session: &str,
    chain: &[Holder],
    first: &str,
) -> Result<(), String> {
    let chain_bytes = serde_json::to_vec(chain)
        .map_err(|e| format!("the owner chain can't be serialized: {e}"))?;
    let chain_path = super::owner_chain::path(local, session);
    let unchanged = super::owner_chain::read_bounded(&chain_path, chain_bytes.len() as u64 + 1)
        .is_ok_and(|held| held == chain_bytes);
    // Skipping a rewrite of the same bytes is what lets a second `ensure`
    // over a path that owes nothing write nothing at all, which its tests
    // assert with a store hash.
    if !unchanged {
        replace_file(&chain_path, &chain_bytes)
            .map_err(|e| format!("the owner chain can't be written: {e}"))?;
    }
    if first_copy_at(local, session).is_none() {
        replace_file(
            &record_path(local, session, FIRST_COPY_FILE),
            first.as_bytes(),
        )
        .map_err(|e| format!("the first-copy time can't be written: {e}"))?;
    }
    Ok(())
}

// ===== Building a copy at record time =====

/// A copy built for a record and checked against every cap, ready to
/// spool.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub target: Target,
    pub bytes: Vec<u8>,
    pub decider_session_id: String,
    /// The child's own position, as routing resolved it with the target.
    position: Holder,
    owner_chain: Vec<Holder>,
    first_copy_at: String,
}

impl Prepared {
    /// Where this copy goes, resolved by the command that built it.
    fn aim(&self) -> Aim {
        Aim {
            receiver: self.target.receiver().clone(),
            position: Some(self.position.clone()),
        }
    }

    /// The record the copy is of, as its spool names it.
    fn record(&self) -> &str {
        self.target.key().rsplit('/').next().unwrap_or_default()
    }
}

fn local_of(backend: &Backend) -> &LocalBackend {
    match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    }
}

/// The text fields of `bundle` that [`super::typed::holds_secret`] finds a
/// secret in: the first one's name, or `None`.
fn secret_field(bundle: &Bundle) -> Option<String> {
    use super::typed::holds_secret;
    if holds_secret(&bundle.record.body) {
        return Some("record.body".to_string());
    }
    if let Some((id, _)) = bundle.packets.iter().find(|(_, c)| holds_secret(c)) {
        return Some(format!("packets.{id}"));
    }
    if let Some(i) = bundle.aimed.iter().position(|a| holds_secret(&a.body)) {
        return Some(format!("aimed[{i}].body"));
    }
    if let Some(i) = bundle
        .events
        .iter()
        .position(|e| holds_secret(&e.to_string()))
    {
        return Some(format!("events[{i}]"));
    }
    if holds_secret(&bundle.decider.template) {
        return Some("decider.template".to_string());
    }
    None
}

/// The question content of `id` in `session`'s store, as text. An `id` that
/// isn't a decision id has none: it can come from a record's `basis`, and
/// it becomes a file's name here.
fn stored_packet(local: &LocalBackend, session: &str, id: &str) -> Option<String> {
    if !is_decision_id(id) {
        return None;
    }
    let path = key_path(&local.ctx_path(session), &super::packets::key(id));
    let bytes = read_bounded(&path, super::packets::MAX_PACKET_BYTES as u64).ok()?;
    String::from_utf8(bytes).ok()
}

/// Build the copy of `body` (stored as `body_bytes` in `area`) for
/// `receiving`, and check it: the bundle cap and the secret check. A
/// refusal names the cap, or the check and the field. Writes nothing.
/// `content` is question content written with the record, carried under
/// the record's id.
pub(crate) fn prepare(
    backend: &Backend,
    session: &str,
    area: &Area,
    body: &DecisionBody,
    body_bytes: &[u8],
    content: Option<&[u8]>,
    receiving: &Receiving,
) -> Result<Prepared, DecisionError> {
    let local = local_of(backend);
    let failed = |m: String| DecisionError::new(codes::COPY_UNRESOLVED, m);
    let (header, events) = local
        .read_events_local(session)
        .map_err(|e| failed(format!("'{session}' can't be read for its copy: {e:#}")))?;
    let me = StoreReads::new(backend).local_place(session);
    let decider_prefix = hex_prefix(backend, &me)
        .ok_or_else(|| failed(format!("'{session}' has no workspace prefix")))?;
    let decider_session_id = header.session_id.clone();
    let now = crate::engine::types::now_iso8601();
    let first = first_copy_at(local, session).unwrap_or_else(|| now.clone());

    let mut packets = BTreeMap::new();
    let mut want = vec![body.id.clone()];
    want.extend(
        body.basis
            .iter()
            .filter(|b| b.session == decider_session_id)
            .map(|b| b.id.clone()),
    );
    for id in want {
        let text = if id == body.id {
            content
                .and_then(|c| String::from_utf8(c.to_vec()).ok())
                .or_else(|| stored_packet(local, session, &id))
        } else {
            stored_packet(local, session, &id)
        };
        if let Some(t) = text {
            packets.insert(id, t);
        }
    }

    let mut aimed = Vec::new();
    let own = Area::Aimed(decider_session_id.clone());
    let listing = super::store::list_local(&local.ctx_path(session));
    for found in &listing.found {
        if found.area != own || found.name == body.id {
            continue;
        }
        let Some(Ok(bytes)) = &found.bytes else {
            continue;
        };
        let Ok(entry) = serde_json::from_slice::<DecisionBody>(bytes) else {
            continue;
        };
        let aims_here = entry
            .target
            .as_ref()
            .is_some_and(|t| t.id == decider_session_id && t.decision == body.id);
        if aims_here {
            if let Ok(text) = String::from_utf8(bytes.clone()) {
                aimed.push(RecordPart {
                    area: area_root(&own),
                    id: found.name.clone(),
                    body: text,
                });
            }
        }
    }

    let cited: Vec<u64> = body
        .evidence
        .iter()
        .filter(|e| e["kind"] == "event" && e["session"] == session)
        .filter_map(|e| e["seq"].as_u64())
        .collect();
    let inlined: Vec<serde_json::Value> = events
        .iter()
        .filter(|e| cited.contains(&e.seq))
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();

    let bundle = Bundle {
        v: BUNDLE_VERSION,
        koto_version: env!("CARGO_PKG_VERSION").to_string(),
        written_at: now,
        first_copy_at: first.clone(),
        position: receiving.position.clone(),
        decider: Decider {
            prefix: decider_prefix,
            name: session.to_string(),
            session_id: decider_session_id.clone(),
            template: header
                .template_source_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            template_hash: header.template_hash.clone(),
            owner_chain: receiving.owner_chain.clone(),
        },
        record: RecordPart {
            area: area_root(area),
            id: body.id.clone(),
            body: String::from_utf8(body_bytes.to_vec())
                .map_err(|_| DecisionError::invalid("body", "the decision body isn't UTF-8"))?,
        },
        packets,
        aimed,
        events: inlined,
    };
    let bytes = bundle
        .to_bytes()
        .map_err(|e| DecisionError::invalid("bundle", e))?;
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(DecisionError::invalid(
            "bundle",
            format!(
                "nothing was written: {}",
                cap_text("decision copy", MAX_BUNDLE_BYTES)
            ),
        ));
    }
    if let Some(field) = secret_field(&bundle) {
        return Err(DecisionError::invalid(
            &field,
            format!(
                "nothing was written: the secret check found text shaped like a secret in the \
                 copy's {field}"
            ),
        ));
    }
    let target = Target::copy(
        receiving.receiver.clone(),
        &receiving.position,
        &decider_session_id,
        &body.id,
    )
    .ok_or_else(|| {
        DecisionError::invalid(
            "copy",
            "nothing was written: a segment of the copy's key doesn't check out",
        )
    })?;
    Ok(Prepared {
        target,
        bytes,
        decider_session_id,
        position: receiving.position.clone(),
        owner_chain: receiving.owner_chain.clone(),
        first_copy_at: first,
    })
}

/// Record the owner chain and first-copy time `prepared` was built with,
/// then spool it. Run under the session's lock, before the commit step.
pub(crate) fn spool_prepared(
    backend: &Backend,
    session: &str,
    prepared: &Prepared,
) -> Result<(), DecisionError> {
    let local = local_of(backend);
    let failed = |m: String| DecisionError::new(codes::COPY_SPOOL_FAILED, m);
    may_spool(local, session, &prepared.decider_session_id)
        .map_err(|e| failed(format!("nothing was written: {e}")))?;
    remember(
        local,
        session,
        &prepared.owner_chain,
        &prepared.first_copy_at,
    )
    .map_err(|e| failed(format!("nothing was written: {e}")))?;
    spool::write(
        local,
        &prepared.decider_session_id,
        &prepared.target,
        &prepared.bytes,
    )
    .map_err(|e| {
        failed(format!(
            "nothing was written: the copy can't be spooled: {e}"
        ))
    })
}

/// Send a spooled copy of `session`'s once its lock is released
/// ([`send_all_after_lock_with`], for one copy).
pub(crate) fn send_after_lock(
    backend: &Backend,
    session: &str,
    prepared: &Prepared,
) -> Result<Sent, String> {
    let one = std::slice::from_ref(prepared);
    send_all_after_lock_with(backend, session, one, &mut Direct(backend))
        .pop()
        .unwrap_or_else(|| Err("nothing was sent".to_string()))
}

/// Spool every copy in `prepared`, all built for `session`'s records under
/// one lock and one receiving session, before any is put: the owner chain
/// and first-copy time recorded once, each spool file synced, and the spool
/// directory synced once at the end. One result per copy, in order.
pub(crate) fn spool_all_prepared(
    backend: &Backend,
    session: &str,
    prepared: &[Prepared],
) -> Vec<Result<(), DecisionError>> {
    let local = local_of(backend);
    let failed = |m: String| DecisionError::new(codes::COPY_SPOOL_FAILED, m);
    let Some(first) = prepared.first() else {
        return Vec::new();
    };
    if let Err(e) = may_spool(local, session, &first.decider_session_id)
        .and_then(|()| remember(local, session, &first.owner_chain, &first.first_copy_at))
    {
        return prepared
            .iter()
            .map(|_| Err(failed(format!("nothing was written: {e}"))))
            .collect();
    }
    let out = prepared
        .iter()
        .map(|p| {
            spool::write_unsynced(local, &p.decider_session_id, &p.target, &p.bytes).map_err(|e| {
                failed(format!(
                    "nothing was written: the copy can't be spooled: {e}"
                ))
            })
        })
        .collect();
    spool::sync_dir(local, &first.decider_session_id);
    out
}

/// Send every copy in `prepared`, all spooled for `session`, once its lock
/// is released: each put in turn and its spool removed, with the spool
/// directory synced once at the end. One result per copy, in order. A copy
/// whose send fails keeps its spool, so it is owed; a refused one is
/// recorded as such ([`refuse_copy`]) under the lock, taken again for it,
/// and stays owed when that can't be done.
pub(crate) fn send_all_after_lock_with(
    backend: &Backend,
    session: &str,
    prepared: &[Prepared],
    by: &mut dyn Deliver,
) -> Vec<Result<Sent, String>> {
    let local = local_of(backend);
    let mut sender = Sender::new(by);
    let mut removed = false;
    let mut out: Vec<Result<Sent, String>> = prepared
        .iter()
        .map(|p| {
            let sent = sender.send(Some(&p.aim()), &p.target, &p.bytes)?;
            if matches!(sent, Sent::Delivered(_)) {
                removed |= spool::remove_unsynced(local, &p.decider_session_id, p.record());
            }
            Ok(sent)
        })
        .collect();
    if removed {
        if let Some(p) = prepared.first() {
            spool::sync_dir(local, &p.decider_session_id);
        }
    }
    if out.iter().any(|r| matches!(r, Ok(Sent::Refused(_)))) {
        let recorded = super::store::under_session_lock(backend, session, || {
            for (p, sent) in prepared.iter().zip(out.iter_mut()) {
                let Ok(Sent::Refused(why)) = &*sent else {
                    continue;
                };
                let sid = &p.decider_session_id;
                // Gone when another command retried it since: that command
                // recorded how it went.
                let spooled = spool::path(local, sid, p.record()).exists();
                if !spooled {
                    continue;
                }
                if let Err(e) = refuse_copy(local, session, sid, p.record()) {
                    *sent = Err(format!("{why}; {e}"));
                }
            }
            Ok(Ok(()))
        });
        if let Err(e) = recorded {
            for sent in out.iter_mut() {
                if let Ok(Sent::Refused(why)) = &*sent {
                    *sent = Err(format!("{why}; {}", e.message));
                }
            }
        }
    }
    out
}

/// `session`'s session id, read from its state file.
pub(crate) fn session_id_of(backend: &Backend, session: &str) -> Result<String, String> {
    local_of(backend)
        .read_events_local(session)
        .map(|(header, _)| header.session_id)
        .map_err(|e| format!("'{session}' can't be read: {e:#}"))
}

/// Whether `session`'s record holds exactly the bytes `bundle`
/// copied: the record a spooled copy was written for, committed.
fn record_matches(local: &LocalBackend, session: &str, bundle: &Bundle) -> bool {
    let Some(area) = area_of_root(&bundle.record.area) else {
        return false;
    };
    let path = key_path(&local.ctx_path(session), &area.key(&bundle.record.id));
    read_bounded(&path, super::body::MAX_BODY_BYTES as u64)
        .is_ok_and(|held| held == bundle.record.body.as_bytes())
}

/// Whether the owed copy `bytes`, kept under `session`'s id `id`, is
/// `session`'s to send or remove ([`crate::session::same_id`]).
fn may_settle(local: &LocalBackend, session: &str, id: &str, bytes: &[u8]) -> Result<(), String> {
    let named = parse_bundle(bytes)?.decider.name;
    crate::session::same_id::may_change(|name| local.session_dir(name), session, id, &named)
}

/// Whether `session` may add to the copies owed under its id `id`: not when
/// one there is another session's. One that can't be read says nothing
/// here; the retry reports it.
fn may_spool(local: &LocalBackend, session: &str, id: &str) -> Result<(), String> {
    for record in spool::list(local, id) {
        if let Ok(Some(held)) = spool::read(local, id, &record) {
            may_settle(local, session, id, &held.bytes)
                .map_err(|why| format!("{}: {why}", spool::path(local, id, &record).display()))?;
        }
    }
    Ok(())
}

/// Retry `session`'s spooled copies, under its lock and after repair:
/// a spool whose record was committed with its bytes is put (to the
/// session now responsible for it, when that changed) and removed;
/// one whose record never committed is discarded, and so is one whose id
/// a later record committed with other bytes: that spool came from a
/// failed attempt, and the record now at the id was written with its own
/// copy. A spool that can't be read stays owed rather than being deleted,
/// so nothing is put from, or silently dropped with, a tampered file, and so
/// does one that is another session's ([`may_settle`]); one
/// gone by the time it is read was removed by a command that settled its
/// copy, and isn't owed. A
/// copy the receiving session refuses is recorded ([`refuse_copy`]), said on
/// stderr, and no longer owed. Returns what is still owed: for each, the key
/// and why it is.
pub(crate) fn retry_spooled(
    backend: &Backend,
    session: &str,
    decider_session_id: &str,
) -> Vec<(String, String)> {
    // Copies an earlier command left owed.
    let _older = crate::session::store_context::push_older_writes();
    let retried = retry_spooled_with(backend, session, decider_session_id, &mut Direct(backend));
    for (key, why) in &retried.refused {
        warn_refused(session, key, why);
    }
    retried.owed
}

/// What a retry left undelivered: for each copy, its key and why.
#[derive(Debug, Default)]
pub(crate) struct Retried {
    /// Still spooled: the next retry sends them again.
    pub owed: Vec<(String, String)>,
    /// Refused by the receiving session: the session is marked unchecked
    /// and their spools are gone.
    pub refused: Vec<(String, String)>,
}

#[cfg(test)]
thread_local! {
    /// Run once by the next retry, between its listing of the spool and
    /// its reads, so a test can do there what a concurrent command does.
    pub(crate) static AFTER_SPOOL_LIST: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// [`retry_spooled`] through `by`, the routine `koto session ensure`
/// retries a session's owed copies with: the same discard, re-aim and
/// removal, with its own writes and its own report.
pub(crate) fn retry_spooled_with(
    backend: &Backend,
    session: &str,
    decider_session_id: &str,
    by: &mut dyn Deliver,
) -> Retried {
    let local = local_of(backend);
    let Retried {
        mut owed,
        mut refused,
    } = Retried::default();
    let mut sender = Sender::new(by);
    let mut resolved: Option<Result<Option<Aim>, String>> = None;
    let records = spool::list(local, decider_session_id);
    #[cfg(test)]
    if let Some(hook) = AFTER_SPOOL_LIST.with(|h| h.borrow_mut().take()) {
        hook();
    }
    for record in records {
        let spooled = match spool::read(local, decider_session_id, &record) {
            Ok(Some(s)) => s,
            // Removed since the list by a command that settled its copy.
            Ok(None) => continue,
            Err(e) => {
                owed.push((
                    spool::path(local, decider_session_id, &record)
                        .display()
                        .to_string(),
                    format!("the spool is refused: {e}"),
                ));
                continue;
            }
        };
        if let Err(why) = may_settle(local, session, decider_session_id, &spooled.bytes) {
            owed.push((
                spool::path(local, decider_session_id, &record)
                    .display()
                    .to_string(),
                format!("the spool is left as it is: {why}"),
            ));
            continue;
        }
        if spooled.target.kind() == Kind::Bundle {
            let committed = parse_bundle(&spooled.bytes)
                .is_ok_and(|bundle| record_matches(local, session, &bundle));
            if !committed {
                spool::remove(local, decider_session_id, &record);
                continue;
            }
        }
        let aim = match resolved.get_or_insert_with(|| aim(backend, session)) {
            Ok(aim) => aim.as_ref(),
            Err(e) => {
                owed.push((
                    spooled.target.key().to_string(),
                    format!("the session responsible for it can't be read: {e}"),
                ));
                continue;
            }
        };
        let target = match aim.map(|a| &a.receiver) {
            Some(now) if now != spooled.target.receiver() => spooled
                .target
                .reaimed(now.clone())
                .unwrap_or(spooled.target.clone()),
            _ => spooled.target.clone(),
        };
        let key = target.key().to_string();
        match sender.send(aim, &target, &spooled.bytes) {
            Ok(Sent::Delivered(_)) => spool::remove(local, decider_session_id, &record),
            Ok(Sent::Refused(why)) => {
                match refuse_copy(local, session, decider_session_id, &record) {
                    Ok(()) => refused.push((key, why)),
                    Err(e) => owed.push((key, format!("{why}; {e}"))),
                }
            }
            Err(e) => owed.push((key, e)),
        }
    }
    Retried { owed, refused }
}

/// Retry once what `session` owes, right before a removal by rule decides
/// whether to keep it, so one failed put doesn't hold a finished session.
/// Best effort: whatever stays owed is what the decision then reads
/// ([`owed`]), so a failure here only keeps the session. A session owing
/// nothing pays one look at its spool and takes no lock, and the unchecked
/// mark is left alone: only `koto session ensure` can clear it.
pub(crate) fn retry_before_removal(backend: &dyn SessionBackend, session: &str) {
    let Some(backend) = backend.as_backend() else {
        return;
    };
    let owes = owed::read(local_of(backend), session);
    if owes.records.is_empty() {
        return;
    }
    let _ = super::store::under_lock_repaired(backend, session, || {
        retry_spooled(backend, session, &owes.session_id)
    });
}

/// The refusal for a record that needs a copy while `owed` is still owed.
pub(crate) fn owed_error(session: &str, owed: &[(String, String)]) -> DecisionError {
    let (key, why) = &owed[0];
    DecisionError::new(
        codes::COPY_OWED,
        format!(
            "nothing was written in '{session}': its decision copy at {key} is still owed \
             ({why}); the next command retries it, and this record can be written once it is put"
        ),
    )
}

/// The label anything that renders a bundle shows beside it: the record is
/// the child's, written by its decider.
pub fn render_label(bundle: &Bundle) -> String {
    format!(
        "child-authored: {} ({})",
        bundle.decider.name, bundle.decider.session_id
    )
}
