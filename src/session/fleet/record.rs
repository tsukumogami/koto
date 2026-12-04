//! Changes to an anchor's dispatcher record after it was created.
//!
//! An anchor's dispatcher is the latest of three records in its own log:
//! the dispatcher its creating `anchor_started` names, and each
//! `dispatcher_corrected` event after it ([`super::current`]). koto writes
//! that event for three causes:
//!
//! - `continues`: a session recording `continues <predecessor>` moves the
//!   anchors holding it under the predecessor's anchor's current
//!   dispatcher ([`follow_continues`]), so a successor lands under the
//!   lane's owner whichever launcher started it;
//! - `correction`: a launcher supplies an old/new pair, applied only when
//!   `old` is the dispatcher recorded now ([`correct`]);
//! - `adopted`: an owner's adoption writes an `adopted-by` link on the
//!   anchor and moves it under the adopter ([`adopt`]).
//!
//! Every change goes through [`set`]: the event is appended to the anchor's
//! log (which syncs it to the bucket under the cloud backend), then the
//! children pointer the new record calls for is written under the new
//! dispatcher through [`super::write_pointer`], create-only, with the owed
//! mark on failure. The pointer under the earlier dispatcher is left where
//! it is: a walk ignores it once the child's record names someone else.
//!
//! A dispatched-by link written on an anchor later is never read as the
//! record.

use super::{current, is_session_name, is_workspace_prefix, write_pointer};
use super::{DispatcherRecord, PointerWrite};
use crate::decisions::route::{self, Place, StoreReads, TreeReads};
use crate::engine::types::{DispatcherCorrected, EventPayload, SessionKind};
use crate::session::links::{self, LinkHints, LinkKind, LinkWrite};
use crate::session::{Backend, SessionBackend};

/// The `cause` a `dispatcher_corrected` event records.
pub mod cause {
    /// The anchor holds a session that recorded `continues`.
    pub const CONTINUES: &str = "continues";
    /// A launcher's correction (`koto session anchor correct`).
    pub const CORRECTION: &str = "correction";
    /// An owner's adoption (`koto session link --adopted-by`).
    pub const ADOPTED: &str = "adopted";
}

/// What [`set`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The record already named the dispatcher; nothing was written.
    Unchanged { record: Option<DispatcherRecord> },
    /// A `dispatcher_corrected` event was appended, and the pointer under
    /// the new dispatcher written as `pointer` says.
    Changed {
        old: Option<DispatcherRecord>,
        new: DispatcherRecord,
        pointer: PointerWrite,
    },
}

impl Change {
    pub fn changed(&self) -> bool {
        matches!(self, Change::Changed { .. })
    }
}

/// Why a correction or an adoption was refused, or couldn't be judged.
/// Nothing was written in any case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    /// What the caller named is wrong: exit 2.
    Caller(String),
    /// `old` isn't the dispatcher recorded now, which is `recorded`
    /// (`None` when the record names none): exit 2.
    Mismatch {
        recorded: Option<String>,
        message: String,
    },
    /// A read or a write failed: exit 3.
    Infrastructure(String),
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::Caller(m) | RecordError::Infrastructure(m) => f.write_str(m),
            RecordError::Mismatch { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for RecordError {}

/// The workspace prefix `anchor` lives under, empty under the local
/// backend: what a record with no prefix of its own stands for.
fn own_prefix(backend: &Backend, anchor: &str) -> String {
    match backend {
        Backend::Cloud(c) => c.home(anchor),
        Backend::Local(_) => String::new(),
    }
}

/// Whether `a` and `b`, read from an anchor whose own prefix is `own`,
/// name the same dispatcher.
fn same(a: &DispatcherRecord, b: &DispatcherRecord, own: &str) -> bool {
    a.name == b.name && a.prefix_or(own) == b.prefix_or(own)
}

/// Make `new` `anchor`'s dispatcher record, for `cause`.
///
/// When the record already names `new` (name and prefix), nothing is
/// written ([`Change::Unchanged`]). Otherwise a `dispatcher_corrected`
/// event naming the old and new dispatcher is appended to the anchor's log,
/// then the children pointer the new record calls for is written through
/// [`write_pointer`]: a create-only PUT that never overwrites, leaving the
/// owed mark when it fails. A failed append is returned and writes no
/// pointer; a failed pointer write is reported in the result, never as an
/// error, since the record already changed and the ensure step repairs the
/// pointer.
pub fn set(
    backend: &Backend,
    anchor: &str,
    new: &DispatcherRecord,
    cause: &str,
) -> anyhow::Result<Change> {
    let (_, events) = backend.read_events_local(anchor)?;
    let old = current(&events);
    let own = own_prefix(backend, anchor);
    if old.as_ref().is_some_and(|o| same(o, new, &own)) {
        return Ok(Change::Unchanged { record: old });
    }
    anyhow::ensure!(
        is_session_name(&new.name) && new.name != anchor,
        "'{}' can't be recorded as the dispatcher of '{anchor}'",
        new.name
    );
    let new_prefix = match backend {
        Backend::Cloud(_) => {
            Some(new.prefix_or(&own).to_string()).filter(|p| is_workspace_prefix(p))
        }
        Backend::Local(_) => None,
    };
    backend.append_event(
        anchor,
        &EventPayload::DispatcherCorrected(DispatcherCorrected {
            old: old.as_ref().map(|o| o.name.clone()),
            new: new.name.clone(),
            new_prefix: new_prefix.clone(),
            cause: cause.to_string(),
        }),
        &crate::engine::types::now_iso8601(),
    )?;
    let pointer = write_pointer(backend, anchor);
    Ok(Change::Changed {
        old,
        new: DispatcherRecord {
            name: new.name.clone(),
            prefix: new_prefix,
        },
        pointer,
    })
}

// ---------------------------------------------------------------------
// continues
// ---------------------------------------------------------------------

/// The anchors in this host's store that a `continues` recorded in
/// `session` moves: `session` itself when it is an anchor, else every
/// anchor its held-by links name, and `also` (the `KOTO_ANCHOR` of a
/// `koto init --continues`, which writes its held-by link only after the
/// relation). Sorted, without repeats.
pub fn successor_anchors(backend: &Backend, session: &str, also: Option<&str>) -> Vec<String> {
    let is_anchor = |name: &str| {
        is_session_name(name)
            && backend.exists(name)
            && backend
                .read_header(name)
                .is_ok_and(|h| h.session_kind() == SessionKind::Anchor)
    };
    if is_anchor(session) {
        return vec![session.to_string()];
    }
    let mut out: Vec<String> = links::read_links(backend, session)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.kind == LinkKind::HeldBy)
        .map(|l| l.peer)
        .chain(also.map(str::to_string))
        .filter(|a| is_anchor(a))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The current dispatcher record of the anchor holding `pred` (or of
/// `pred` itself when it is an anchor), read from this host's store or from
/// the bucket under `pred_prefix`. `Ok(None)` when `pred` is held by no
/// anchor, or its anchor's record names no dispatcher.
pub fn predecessor_record(
    backend: &Backend,
    pred: &str,
    pred_prefix: Option<&str>,
) -> Result<Option<DispatcherRecord>, String> {
    let reads = StoreReads::new(backend);
    let place = match (backend, pred_prefix) {
        (Backend::Cloud(_), Some(p)) => Place::new(p, pred),
        _ => reads.local_place(pred),
    };
    let (_, seen) = match route::position_of(&reads, &place) {
        Ok(found) => found,
        Err(route::RouteError::Unreadable(e)) => return Err(e),
        Err(_) => return Ok(None),
    };
    if seen.kind != SessionKind::Anchor {
        return Ok(None);
    }
    Ok(seen.record.map(|r| DispatcherRecord {
        prefix: Some(r.prefix).filter(|p| is_workspace_prefix(p)),
        name: r.name,
    }))
}

/// After `successor` recorded that it continues `pred` (at `pred_prefix`
/// under the cloud backend), move each anchor holding the successor
/// ([`successor_anchors`]) under the current dispatcher of the anchor
/// holding the predecessor ([`predecessor_record`]), with cause
/// `continues`.
///
/// A predecessor with no recorded dispatcher changes nothing, and so does
/// a successor anchor already under that dispatcher. Returns each anchor
/// tried with what happened to it, or the one read that failed before any
/// was tried; the relation itself is already recorded either way, and
/// recording it again tries again.
pub fn follow_continues(
    backend: &Backend,
    successor: &str,
    pred: &str,
    pred_prefix: Option<&str>,
    also: Option<&str>,
) -> Result<Vec<(String, anyhow::Result<Change>)>, String> {
    let Some(new) = predecessor_record(backend, pred, pred_prefix)? else {
        return Ok(Vec::new());
    };
    Ok(successor_anchors(backend, successor, also)
        .into_iter()
        .filter(|a| *a != new.name)
        .map(|a| {
            let change = set(backend, &a, &new, cause::CONTINUES);
            (a, change)
        })
        .collect())
}

// ---------------------------------------------------------------------
// The launcher's correction and the owner's adoption
// ---------------------------------------------------------------------

/// Check that `anchor` is an anchor in this host's store.
fn check_anchor(backend: &Backend, anchor: &str) -> Result<(), RecordError> {
    if !is_session_name(anchor) {
        return Err(RecordError::Caller(format!(
            "'{}' isn't a valid session name",
            super::shown(anchor)
        )));
    }
    if !backend.exists(anchor) {
        return Err(RecordError::Caller(format!(
            "session '{anchor}' does not exist"
        )));
    }
    if let Err(e) = backend.check_not_migrated(anchor) {
        return Err(RecordError::Caller(e.to_string()));
    }
    match backend.read_header(anchor) {
        Ok(h) if h.session_kind() == SessionKind::Anchor => Ok(()),
        Ok(_) => Err(RecordError::Caller(format!(
            "session '{anchor}' isn't an agent session's anchor; only an anchor has a \
             dispatcher record"
        ))),
        Err(e) => Err(RecordError::Infrastructure(format!(
            "the header of '{anchor}' can't be read: {e:#}"
        ))),
    }
}

/// Check the shape of a dispatcher `new` named for `anchor` by `kind`'s
/// link, at `prefix` when one is given: a valid session name that isn't the
/// anchor's own, and a prefix of 16 lowercase hex digits.
fn check_shape(
    kind: LinkKind,
    anchor: &str,
    new: &str,
    prefix: Option<&str>,
    flag: &str,
) -> Result<(), RecordError> {
    links::validate_peer(kind, new).map_err(|e| RecordError::Caller(format!("{flag}: {e}")))?;
    if new == anchor {
        return Err(RecordError::Caller(format!(
            "{flag}: '{anchor}' can't be its own dispatcher"
        )));
    }
    if let Some(p) = prefix {
        if !is_workspace_prefix(p) {
            return Err(RecordError::Caller(format!(
                "the prefix '{}' isn't 16 lowercase hex digits",
                super::shown(p)
            )));
        }
    }
    Ok(())
}

/// Check that `new`, at `prefix` (else `anchor`'s own workspace), is an
/// anchor this host or the bucket holds.
fn check_exists(
    backend: &Backend,
    anchor: &str,
    new: &str,
    prefix: Option<&str>,
    flag: &str,
) -> Result<(), RecordError> {
    let reads = StoreReads::new(backend);
    let place = match backend {
        Backend::Cloud(_) => Place::new(
            prefix
                .map(str::to_string)
                .unwrap_or_else(|| own_prefix(backend, anchor)),
            new,
        ),
        Backend::Local(_) => reads.local_place(new),
    };
    match reads.read(&place) {
        Ok(Some(seen)) if seen.kind == SessionKind::Anchor => Ok(()),
        Ok(Some(_)) => Err(RecordError::Caller(format!(
            "{flag}: '{new}' isn't an agent session's anchor"
        ))),
        Ok(None) => Err(RecordError::Caller(match prefix {
            Some(p) => format!("{flag}: no anchor named '{new}' in workspace {p}"),
            None => format!("{flag}: no anchor named '{new}'"),
        })),
        Err(e) => Err(RecordError::Infrastructure(format!(
            "{flag}: the bucket couldn't be read to look '{new}' up: {e}; nothing was written"
        ))),
    }
}

/// The record a correction or an adoption to `new` at `prefix` sets: with
/// no prefix given, a record that already names `new` keeps its prefix,
/// and any other takes the anchor's own.
fn record_for(
    current: Option<&DispatcherRecord>,
    new: &str,
    prefix: Option<&str>,
) -> DispatcherRecord {
    let prefix = match (prefix, current) {
        (Some(p), _) => Some(p.to_string()),
        (None, Some(c)) if c.name == new => c.prefix.clone(),
        (None, _) => None,
    };
    DispatcherRecord {
        name: new.to_string(),
        prefix,
    }
}

/// `koto session anchor correct`: make `new` (at `new_prefix`, else the
/// anchor's own workspace) `anchor`'s dispatcher, when `old` is the
/// dispatcher recorded now. An empty `old` stands for a record that names
/// none.
///
/// Refuses, writing nothing: an anchor that isn't one in this host's store;
/// an `old` that doesn't match ([`RecordError::Mismatch`] naming what is
/// recorded); a `new` that fails the session-name rule, names the anchor
/// itself or names no anchor; a malformed prefix. A `new` the record
/// already names writes nothing and succeeds.
pub fn correct(
    backend: &Backend,
    anchor: &str,
    old: &str,
    new: &str,
    new_prefix: Option<&str>,
) -> Result<Change, RecordError> {
    check_anchor(backend, anchor)?;
    check_shape(LinkKind::DispatchedBy, anchor, new, new_prefix, "--new")?;
    let current = read_current(backend, anchor)?;
    let recorded = current.as_ref().map(|r| r.name.clone());
    let expected = Some(old).filter(|o| !o.is_empty());
    if recorded.as_deref() != expected {
        let shown = recorded
            .as_deref()
            .map_or_else(|| "none".to_string(), |r| format!("'{r}'"));
        return Err(RecordError::Mismatch {
            message: format!(
                "--old '{}' isn't the dispatcher recorded for '{anchor}': the recorded \
                 dispatcher is {shown}; nothing was written",
                super::shown(old)
            ),
            recorded,
        });
    }
    let target = record_for(current.as_ref(), new, new_prefix);
    let own = own_prefix(backend, anchor);
    if let Some(c) = &current {
        if same(c, &target, &own) {
            return Ok(Change::Unchanged { record: current });
        }
    }
    check_exists(backend, anchor, new, new_prefix, "--new")?;
    set(backend, anchor, &target, cause::CORRECTION)
        .map_err(|e| RecordError::Infrastructure(format!("{e:#}")))
}

fn read_current(backend: &Backend, anchor: &str) -> Result<Option<DispatcherRecord>, RecordError> {
    backend
        .read_events_local(anchor)
        .map(|(_, events)| current(&events))
        .map_err(|e| RecordError::Infrastructure(format!("reading '{anchor}' failed: {e:#}")))
}

/// What [`adopt`] did: the link, and the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adoption {
    pub link: LinkWrite,
    pub change: Change,
}

/// `koto session link <anchor> --adopted-by <adopter>`: record that
/// `adopter` (at `prefix`, else the anchor's own workspace) adopted
/// `anchor`: an `adopted-by` link in the anchor, then the record moved
/// under the adopter with cause `adopted`, whatever it named before.
///
/// Refuses, writing nothing: an anchor that isn't one in this host's
/// store, and an adopter that fails the session-name rule, names the anchor
/// itself or names no anchor, or a malformed prefix. An adopter the record
/// already names writes the link alone.
pub fn adopt(
    backend: &Backend,
    anchor: &str,
    adopter: &str,
    prefix: Option<&str>,
) -> Result<Adoption, RecordError> {
    check_anchor(backend, anchor)?;
    check_shape(LinkKind::AdoptedBy, anchor, adopter, prefix, "--adopted-by")?;
    check_exists(backend, anchor, adopter, prefix, "--adopted-by")?;
    let current = read_current(backend, anchor)?;
    let target = record_for(current.as_ref(), adopter, prefix);
    let hints = LinkHints::for_peer(backend, adopter);
    let link = links::write_link_via(
        backend,
        anchor,
        LinkKind::AdoptedBy,
        adopter,
        &hints,
        Some("adopt"),
    )
    .map_err(|e| {
        RecordError::Infrastructure(format!("could not record the link in '{anchor}': {e:#}"))
    })?;
    let change = set(backend, anchor, &target, cause::ADOPTED)
        .map_err(|e| RecordError::Infrastructure(format!("{e:#}")))?;
    Ok(Adoption { link, change })
}

/// How a pointer write that didn't land is told on stderr, or `None` when
/// it did (or there was nothing to write).
pub fn pointer_warning(anchor: &str, pointer: &PointerWrite) -> Option<String> {
    let PointerWrite::Failed { key, reason } = pointer else {
        return None;
    };
    let owed = if key.is_some() {
        "; it is owed, and the next koto command writes it"
    } else {
        ""
    };
    let key = key.as_ref().map(|k| format!(" {k}")).unwrap_or_default();
    Some(format!(
        "warning: could not write the dispatched pointer{key} for anchor '{anchor}': \
         {reason}{owed}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{AnchorStarted, Event};

    fn started(opened: &str, by: Option<&str>, prefix: Option<&str>) -> Event {
        event(EventPayload::AnchorStarted(AnchorStarted {
            source: "startup".into(),
            harness_session: "h".into(),
            opened: opened.into(),
            process: None,
            workspace: None,
            transcript: None,
            predecessor: None,
            reason: None,
            dispatched_by: by.map(str::to_string),
            dispatcher_prefix: prefix.map(str::to_string),
            origin: None,
        }))
    }

    fn corrected(old: Option<&str>, new: &str, prefix: Option<&str>, cause: &str) -> Event {
        event(EventPayload::DispatcherCorrected(DispatcherCorrected {
            old: old.map(str::to_string),
            new: new.into(),
            new_prefix: prefix.map(str::to_string),
            cause: cause.into(),
        }))
    }

    fn event(payload: EventPayload) -> Event {
        Event {
            seq: 0,
            timestamp: "2026-12-01T00:00:00Z".into(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    const P1: &str = "0123456789abcdef";
    const P2: &str = "fedcba9876543210";

    #[test]
    fn the_latest_correction_wins_over_the_creating_event() {
        let events = vec![
            started("new", Some("w1"), Some(P1)),
            corrected(Some("w1"), "m", Some(P2), cause::CONTINUES),
            started("continued", Some("other"), None),
            corrected(Some("m"), "owner", None, cause::ADOPTED),
        ];
        assert_eq!(
            current(&events),
            Some(DispatcherRecord {
                name: "owner".into(),
                prefix: None
            })
        );
        assert_eq!(
            current(&events[..2]),
            Some(DispatcherRecord {
                name: "m".into(),
                prefix: Some(P2.into())
            })
        );
        assert_eq!(
            super::super::latest_correction(&events).map(|c| c.cause.as_str()),
            Some(cause::ADOPTED)
        );
    }

    #[test]
    fn a_correction_sets_a_record_the_creating_event_left_empty() {
        let events = vec![
            started("new", None, None),
            corrected(None, "m", Some(P1), cause::CORRECTION),
        ];
        assert_eq!(current(&events).unwrap().name, "m");
    }

    #[test]
    fn a_malformed_correction_is_skipped() {
        let events = vec![
            started("new", Some("w1"), None),
            corrected(Some("w1"), "../x", None, cause::CORRECTION),
            corrected(Some("w1"), "m", Some("not-a-prefix"), cause::CORRECTION),
        ];
        assert_eq!(
            current(&events),
            Some(DispatcherRecord {
                name: "m".into(),
                prefix: None
            })
        );
    }

    #[test]
    fn the_event_round_trips_and_an_older_shape_reads_as_unknown() {
        let line = serde_json::json!({
            "seq": 3, "timestamp": "2026-12-01T00:00:00Z", "type": "dispatcher_corrected",
            "payload": {"old": "w1", "new": "m", "new_prefix": P1, "cause": "continues"}
        });
        let e: Event = serde_json::from_value(line).unwrap();
        assert!(matches!(
            &e.payload,
            EventPayload::DispatcherCorrected(c) if c.old.as_deref() == Some("w1") && c.new == "m"
        ));
        let back = serde_json::to_value(&e).unwrap();
        assert_eq!(back["type"], "dispatcher_corrected");
        assert_eq!(back["payload"]["cause"], "continues");
        let bad = serde_json::json!({
            "seq": 3, "timestamp": "2026-12-01T00:00:00Z", "type": "dispatcher_corrected",
            "payload": {"new": 7}
        });
        let e: Event = serde_json::from_value(bad).unwrap();
        assert!(matches!(e.payload, EventPayload::Unknown { .. }));
    }

    #[test]
    fn record_for_keeps_the_prefix_of_a_record_naming_the_same_dispatcher() {
        let cur = DispatcherRecord {
            name: "m".into(),
            prefix: Some(P2.into()),
        };
        assert_eq!(
            record_for(Some(&cur), "m", None).prefix.as_deref(),
            Some(P2)
        );
        assert_eq!(record_for(Some(&cur), "n", None).prefix, None);
        assert_eq!(
            record_for(Some(&cur), "m", Some(P1)).prefix.as_deref(),
            Some(P1)
        );
    }
}
