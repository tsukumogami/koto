//! Where a session came from: the read behind `koto session origin`
//! (DESIGN-koto-session-dispatcher-origin.md, Decision 3).
//!
//! An anchor's origin is what its creating `anchor_started` event recorded
//! (the `origin` field `koto session anchor open` writes), taken together
//! with the dispatched-by link to the dispatcher it names. An
//! `origin_unrecorded` event, which an open appends when that link could not
//! be written, gives the reason while the link is still missing and says
//! nothing once it is there. A workflow
//! session's origin comes from a dispatched-by link of its own when it has
//! one (written by `koto init --dispatched-by` or `koto session link`), and
//! otherwise from the anchor that held it when it was opened.
//!
//! Everything here reads through the store's own methods ([`OriginStore`]),
//! so under the cloud backend it reads what `koto status` reads, and none of
//! it writes to the store: no event, no key, no link, and no push to the
//! bucket. A context key's content is read with [`OriginStore::read_key`],
//! never `ContextStore::get`, because the cloud backend's `get` pushes this
//! host's copy of a key the bucket lacks or holds an older copy of.

use serde::Serialize;
use std::cell::RefCell;
use std::collections::HashMap;

use crate::engine::types::{AnchorOrigin, AnchorStarted, Event, EventPayload, SessionKind};
use crate::session::anchor::{named_preview, ORIGIN_LINK_FAILED};
use crate::session::context::ContextStore;
use crate::session::links::{self, Link, LinkBody, LinkKind};
use crate::session::local::LocalBackend;
use crate::session::{Backend, SessionBackend};

/// The store the origin read goes through: its session and context reads,
/// plus a read of a key's content that never writes to the store.
pub trait OriginStore: SessionBackend + ContextStore {
    /// `key`'s content in `session`, read without writing anything to the
    /// store. It has no default on purpose: a store whose `get` can write
    /// (the cloud backend's pushes) must say how it reads without writing,
    /// so a new implementor can't inherit a read that writes.
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>>;
}

/// A local store keeps no copy elsewhere, so its `get` writes nothing.
impl OriginStore for LocalBackend {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.get(session, key)
    }
}

impl OriginStore for Backend {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        match self {
            Backend::Local(b) => b.get(session, key),
            Backend::Cloud(b) => b.get_without_push(session, key),
        }
    }
}

/// A held-by link names an anchor the store doesn't hold (it was removed
/// after the link was written), or a session that isn't an anchor. Both say
/// the same thing to a reader: there is no anchor to take the origin from.
pub const REASON_ANCHOR_NOT_FOUND: &str = "anchor not found";
/// The creating event names a dispatcher, the anchor holds no dispatched-by
/// link to it, and no `origin_unrecorded` event recorded the link's write
/// as failed.
pub const REASON_LINK_NOT_FOUND: &str = "link not found";
/// An anchor written before koto recorded origin whose creating event names
/// no dispatcher. Its dispatcher may have been lost, so it isn't shown as a
/// root.
pub const REASON_LEGACY: &str = "recorded before koto tracked origin";

/// What `dispatcher` names in a `dispatched` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatcherKind {
    /// The answer came through an anchor: the dispatcher is the anchor of
    /// the agent session that started it.
    Anchor,
    /// The answer came from a dispatched-by link on the workflow session
    /// itself, as `koto init --dispatched-by` or `koto session link` write
    /// it: the dispatcher is whatever session that link names.
    Workflow,
}

/// A session's origin, in one of three states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Origin {
    /// The starting environment named `dispatcher`, and its link is there.
    /// An unauthenticated claim: any process in that environment could have
    /// set the name.
    Dispatched {
        dispatcher: String,
        dispatcher_kind: DispatcherKind,
        /// The dispatcher's workspace prefix, when the anchor's record
        /// names one.
        #[serde(skip_serializing_if = "Option::is_none")]
        dispatcher_prefix: Option<String>,
        /// What set the dispatcher after the anchor was created:
        /// `continues`, `correction`, `adopted` or `raise`. Absent when
        /// the creating event's dispatcher stands.
        #[serde(skip_serializing_if = "Option::is_none")]
        changed_by: Option<String>,
    },
    /// Nothing named a dispatcher.
    #[serde(rename = "none")]
    NoDispatcher,
    /// A dispatcher may have been named and wasn't recorded. `named` is the
    /// bounded preview of what was named, empty when nothing was; `reason`
    /// is a fixed text.
    Unrecorded { named: String, reason: String },
}

impl Origin {
    fn unrecorded(named: impl Into<String>, reason: impl Into<String>) -> Self {
        Origin::Unrecorded {
            named: named.into(),
            reason: reason.into(),
        }
    }
}

/// The answer `koto session origin` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OriginReport {
    /// The session asked about.
    pub session: String,
    /// The anchor the answer came from: the session itself when it is an
    /// anchor, the anchor its held-by link names otherwise, and `null` when
    /// no anchor was read (a workflow session's own dispatched-by link, or
    /// no link at all).
    pub via: Option<String>,
    pub origin: Origin,
}

/// Why no origin could be given at all, which is not one of the three
/// states: the name isn't a session name, or no session holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginRefusal {
    InvalidName(String),
    NoSuchSession,
}

impl std::fmt::Display for OriginRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OriginRefusal::InvalidName(e) => write!(f, "invalid session name: {e}"),
            OriginRefusal::NoSuchSession => f.write_str("the session does not exist"),
        }
    }
}

impl std::error::Error for OriginRefusal {}

/// Report where `name` came from.
///
/// Refuses with an [`OriginRefusal`] a name that fails the session-name rule
/// and a name with no session. A read that fails for any other reason (an
/// unreachable store, a log that can't be parsed) is returned as is.
pub fn origin_of<S: OriginStore>(store: &S, name: &str) -> anyhow::Result<OriginReport> {
    origin_in(&Reads::new(store), name)
}

/// The reads one walk shares: each session's links of each kind, and each
/// anchor's origin, read from the store the first time they are asked for
/// and answered from here after. [`below`] runs every session's
/// [`above`] through one of these, so an anchor holding many sessions has
/// its log read once rather than once per session (koto#837). A failed
/// read is kept as its message and fails every later ask the same way.
struct Reads<'s, S> {
    store: &'s S,
    links: RefCell<LinkReads>,
    anchors: RefCell<HashMap<String, Kept<AnchorRead>>>,
}

/// A read [`Reads`] keeps: its answer, or the message of its failure.
type Kept<T> = Result<T, String>;

/// Each session's links of one kind, as [`Reads`] keeps them.
type LinkReads = HashMap<(String, LinkKind), Kept<Vec<Link>>>;

impl<'s, S: OriginStore> Reads<'s, S> {
    fn new(store: &'s S) -> Self {
        Self {
            store,
            links: RefCell::new(HashMap::new()),
            anchors: RefCell::new(HashMap::new()),
        }
    }

    fn links(&self, session: &str, kind: LinkKind) -> anyhow::Result<Vec<Link>> {
        let key = (session.to_string(), kind);
        if let Some(kept) = self.links.borrow().get(&key) {
            return kept.clone().map_err(anyhow::Error::msg);
        }
        let read = links_of(self.store, session, kind);
        let kept = match &read {
            Ok(links) => Ok(links.clone()),
            Err(e) => Err(format!("{e:#}")),
        };
        self.links.borrow_mut().insert(key, kept);
        read
    }

    fn anchor(&self, anchor: &str) -> anyhow::Result<AnchorRead> {
        if let Some(kept) = self.anchors.borrow().get(anchor) {
            return kept.clone().map_err(anyhow::Error::msg);
        }
        let read = anchor_read(self.store, anchor);
        let kept = match &read {
            Ok(r) => Ok(r.clone()),
            Err(e) => Err(format!("{e:#}")),
        };
        self.anchors.borrow_mut().insert(anchor.to_string(), kept);
        read
    }

    fn anchor_origin(&self, anchor: &str) -> anyhow::Result<Origin> {
        self.anchor(anchor).map(|r| r.origin)
    }
}

fn origin_in<S: OriginStore>(reads: &Reads<'_, S>, name: &str) -> anyhow::Result<OriginReport> {
    let store = reads.store;
    crate::discover::validate_workflow_name(name).map_err(OriginRefusal::InvalidName)?;
    if !store.exists(name) {
        return Err(OriginRefusal::NoSuchSession.into());
    }
    let header = store.read_header(name)?;
    if header.session_kind() == SessionKind::Anchor {
        return Ok(OriginReport {
            session: name.to_string(),
            via: Some(name.to_string()),
            origin: reads.anchor_origin(name)?,
        });
    }

    let dispatched_by = reads.links(name, LinkKind::DispatchedBy)?;
    if let Some(link) = earliest(&dispatched_by) {
        return Ok(OriginReport {
            session: name.to_string(),
            via: None,
            origin: Origin::Dispatched {
                dispatcher: link.peer.clone(),
                dispatcher_kind: DispatcherKind::Workflow,
                dispatcher_prefix: None,
                changed_by: None,
            },
        });
    }
    let held_by = reads.links(name, LinkKind::HeldBy)?;
    let Some(link) = earliest(&held_by) else {
        return Ok(OriginReport {
            session: name.to_string(),
            via: None,
            origin: Origin::NoDispatcher,
        });
    };
    let anchor = link.peer.clone();
    // Only an anchor the store doesn't hold, or a session that isn't an
    // anchor, reads as not found. A header that exists and can't be read is a
    // failed read, returned as one, so an unreachable store is never shown
    // as a lost dispatcher.
    let is_anchor =
        store.exists(&anchor) && store.read_header(&anchor)?.session_kind() == SessionKind::Anchor;
    let origin = if is_anchor {
        reads.anchor_origin(&anchor)?
    } else {
        Origin::unrecorded("", REASON_ANCHOR_NOT_FOUND)
    };
    Ok(OriginReport {
        session: name.to_string(),
        via: Some(anchor),
        origin,
    })
}

/// The sessions or anchors directly above `name`: the dispatcher its origin
/// names when it reads `dispatched`, and every anchor its held-by links
/// name, read directly so a held session that also has its own
/// dispatched-by link is below both. An anchor whose dispatched-by link is
/// missing stands below the dispatcher its creating event names
/// ([`AnchorRead::unlinked`]), as the origin read takes it from the
/// anchor's log; a dispatcher changed since reads `dispatched` and wins.
/// For every event koto writes that is the dispatcher routing and the cloud
/// walk take from the dispatcher record (`fleet::current`), so these lists
/// agree with them while `koto session origin` still reads `unrecorded`;
/// the two differ only for a hand-written legacy event whose dispatcher
/// isn't a valid name. A session
/// whose origin can't be read, or reads `none` or `unrecorded` for any other
/// reason with no holding anchor, has nothing above it. Names are the ones
/// the links and events carry, so a session recreated under a dispatcher's
/// name stands where the removed one stood.
pub fn above<S: OriginStore>(store: &S, name: &str) -> Vec<String> {
    above_in(&Reads::new(store), name)
}

fn above_in<S: OriginStore>(reads: &Reads<'_, S>, name: &str) -> Vec<String> {
    let Ok(report) = origin_in(reads, name) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Origin::Dispatched { dispatcher, .. } = &report.origin {
        out.push(dispatcher.clone());
    } else if report.via.as_deref() == Some(name) {
        // `name` is an anchor: one whose link is missing stands below the
        // dispatcher its log names. Its own read, already kept, says so.
        if let Some(dispatcher) = reads.anchor(name).ok().and_then(|r| r.unlinked) {
            out.push(dispatcher);
        }
    }
    if let Some(via) = report.via.filter(|v| v != name && !out.contains(v)) {
        out.push(via);
    }
    if let Ok(held_by) = reads.links(name, LinkKind::HeldBy) {
        for link in held_by {
            if link.peer != name && !out.contains(&link.peer) {
                out.push(link.peer);
            }
        }
    }
    out
}

/// Every session among `sessions` that sits below one of `positions`
/// through any number of [`above`] links, walked downward from the
/// positions. The positions themselves are never in the result, even when
/// a loop of links leads back to one.
pub fn below<S: OriginStore>(
    store: &S,
    sessions: &[String],
    positions: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    Children::read(store, sessions).below(positions)
}

/// The sessions directly below each session or anchor, read once from the
/// [`above`] links of `sessions`, for a caller that walks [`below`] from
/// more than one set of positions.
pub struct Children(std::collections::BTreeMap<String, Vec<String>>);

impl Children {
    /// Read the [`above`] links of every session in `sessions`.
    pub fn read<S: OriginStore>(store: &S, sessions: &[String]) -> Self {
        let reads = Reads::new(store);
        let mut children: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for s in sessions {
            for parent in above_in(&reads, s) {
                children.entry(parent).or_default().push(s.clone());
            }
        }
        Children(children)
    }

    /// [`below`] over the links read.
    pub fn below(
        &self,
        positions: &std::collections::BTreeSet<String>,
    ) -> std::collections::BTreeSet<String> {
        let children = &self.0;
        let mut seen = std::collections::BTreeSet::new();
        let mut queue: Vec<String> = positions.iter().cloned().collect();
        while let Some(at) = queue.pop() {
            for child in children.get(&at).into_iter().flatten() {
                if !positions.contains(child) && seen.insert(child.clone()) {
                    queue.push(child.clone());
                }
            }
        }
        seen
    }
}

/// The peers `session`'s `kind` links name, in key order, from the store's
/// listing alone. A key whose shape isn't `<kind>/<peer>` is skipped, as
/// [`links::read_links`] skips it.
fn peers_of<S: OriginStore>(
    store: &S,
    session: &str,
    kind: LinkKind,
) -> anyhow::Result<Vec<String>> {
    let prefix = format!("{}{}/", links::LINKS_PREFIX, kind.as_str());
    Ok(store
        .list_keys(session, Some(&prefix))?
        .into_iter()
        .filter_map(|key| key.strip_prefix(&prefix).map(str::to_string))
        .filter(|peer| !peer.is_empty() && !peer.contains('/'))
        .collect())
}

/// `session`'s `kind` links. Their bodies are read only when there is more
/// than one, since only [`earliest`] needs them, and through
/// [`OriginStore::read_key`], so the read writes nothing. A body that can't
/// be read fails the read; one that is too large or isn't a link body is
/// kept as a link with no body, as [`links::read_links`] keeps it.
fn links_of<S: OriginStore>(store: &S, session: &str, kind: LinkKind) -> anyhow::Result<Vec<Link>> {
    let peers = peers_of(store, session, kind)?;
    let with_bodies = peers.len() > 1;
    peers
        .into_iter()
        .map(|peer| {
            let body = if with_bodies {
                let bytes = store.read_key(session, &links::link_key(kind, &peer))?;
                (bytes.len() <= links::MAX_LINK_BODY_BYTES)
                    .then(|| serde_json::from_slice::<LinkBody>(&bytes).ok())
                    .flatten()
            } else {
                None
            };
            Ok(Link { kind, peer, body })
        })
        .collect()
}

/// The link of `links` written first: the earliest `at`, and among links
/// whose `at` is equal or can't be read, the lowest peer name. A link with a
/// readable `at` comes before one without, so a body damaged later can't
/// displace the link written when the session opened.
fn earliest(links: &[Link]) -> Option<&Link> {
    links.iter().min_by(|a, b| {
        let at = |l: &Link| {
            l.body
                .as_ref()
                .and_then(|b| crate::engine::wake::parse_rfc3339_millis(&b.at))
        };
        match (at(a), at(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| a.peer.cmp(&b.peer))
    })
}

/// What one read of an anchor gives: its origin, and the dispatcher it
/// stands below while its link is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AnchorRead {
    origin: Origin,
    /// The full name of the dispatcher the creating event names, when the
    /// origin reads `unrecorded` only because the dispatched-by link to it
    /// is missing. The origin itself keeps only a bounded preview.
    unlinked: Option<String>,
}

/// The origin anchor `anchor` records, and the dispatcher it stands below
/// while its link is missing.
///
/// The creating event is the first `anchor_started` the open that created
/// the anchor wrote (`opened` is `new`, `reopened` or `successor`); a
/// `continued` event never supplies it, since a continue writes no origin
/// and its `dispatched_by` names whatever a later start inherited.
///
/// A creating event that names a dispatcher counts as `dispatched` when the
/// anchor holds a dispatched-by link to that same name. Without the link it
/// reads `unrecorded`: with the reason an `origin_unrecorded` event recorded
/// when the open's link write failed ([`ORIGIN_LINK_FAILED`]), else
/// [`REASON_LINK_NOT_FOUND`], since the event is appended best effort and
/// can be missing too. The event only explains a missing link: a link
/// written later, by the next open or by `koto session link`, makes the
/// anchor `dispatched` with no further event. Checking the one link to the
/// named dispatcher, and no other, is what keeps a successor's
/// dispatched-by link to its predecessor from being read as its
/// dispatcher's.
fn anchor_read<S: OriginStore>(store: &S, anchor: &str) -> anyhow::Result<AnchorRead> {
    let (_, events) = store.read_events(anchor)?;
    let (named, reason) = match logged_origin(&events) {
        LoggedOrigin::Settled(origin) => {
            return Ok(AnchorRead {
                origin,
                unlinked: None,
            })
        }
        LoggedOrigin::NeedsLink { dispatcher, reason } => (dispatcher, reason),
    };
    // From the listing, not `ctx_exists`, so a listing that fails is a
    // failed read rather than a missing link.
    let linked = peers_of(store, anchor, LinkKind::DispatchedBy)?.contains(&named);
    if linked {
        Ok(AnchorRead {
            origin: Origin::Dispatched {
                dispatcher: named,
                dispatcher_kind: DispatcherKind::Anchor,
                dispatcher_prefix: None,
                changed_by: None,
            },
            unlinked: None,
        })
    } else {
        Ok(AnchorRead {
            origin: Origin::unrecorded(named_preview(&named), reason),
            unlinked: Some(named),
        })
    }
}

/// What an anchor's log says of its origin, before its links are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoggedOrigin {
    /// The log answers by itself: no dispatched-by link changes it.
    Settled(Origin),
    /// The creating event names `dispatcher` and nothing later replaced it,
    /// so the origin reads `dispatched` with a dispatched-by link to it, and
    /// `unrecorded` with `reason` without one: [`ORIGIN_LINK_FAILED`] when
    /// an `origin_unrecorded` event recorded the open's link write as
    /// failed, else [`REASON_LINK_NOT_FOUND`].
    NeedsLink {
        dispatcher: String,
        reason: &'static str,
    },
}

/// Read `events`' origin by [`anchor_read`]'s rules. The open that
/// continues an anchor asks this too (`anchor::repair_dispatcher_link`), so
/// the link it writes is always the one the origin read looks for.
pub(crate) fn logged_origin(events: &[Event]) -> LoggedOrigin {
    use LoggedOrigin::Settled;
    // A record changed after creation (a recorded continues, a launcher's
    // correction, an owner's adoption) names the dispatcher from then on,
    // whatever the creating event said; no dispatched-by link backs it,
    // and one written later is never read as the dispatcher.
    if let Some(c) = crate::session::fleet::latest_correction(events) {
        return Settled(Origin::Dispatched {
            dispatcher: c.new.clone(),
            dispatcher_kind: DispatcherKind::Anchor,
            dispatcher_prefix: c
                .new_prefix
                .clone()
                .filter(|p| crate::session::fleet::is_workspace_prefix(p)),
            changed_by: Some(c.cause.clone()),
        });
    }
    let mut creating: Option<&AnchorStarted> = None;
    let mut unrecorded = None;
    for event in events {
        match &event.payload {
            EventPayload::AnchorStarted(s) if creating.is_none() && s.opened != "continued" => {
                creating = Some(s)
            }
            EventPayload::OriginUnrecorded(o) if unrecorded.is_none() => unrecorded = Some(o),
            _ => {}
        }
    }

    let named = match creating.and_then(|s| s.origin.as_ref()) {
        Some(AnchorOrigin::NoDispatcher) => return Settled(Origin::NoDispatcher),
        Some(AnchorOrigin::Unrecorded { named, reason }) => {
            return Settled(Origin::unrecorded(named.clone(), reason.clone()))
        }
        Some(AnchorOrigin::Dispatched { dispatcher }) => dispatcher.clone(),
        // Recorded before koto wrote `origin`: the legacy field is the only
        // record of who was named, and an event naming nobody can't be told
        // apart from one whose dispatcher was lost. A named one goes through
        // the same link check below: the older koto wrote the link after the
        // event too, so the event alone never proves the link landed.
        None => match creating.and_then(|s| s.dispatched_by.as_ref()) {
            Some(d) => d.clone(),
            None => return Settled(Origin::unrecorded("", REASON_LEGACY)),
        },
    };

    // An open writes `origin_unrecorded` only when its link write failed,
    // and that is no reason to stop looking for the link: the next open
    // writes it, and so does `koto session link`. An event with any other
    // reason, which no koto writes, stays as it was read.
    let reason = match unrecorded {
        Some(o) if o.reason == ORIGIN_LINK_FAILED => ORIGIN_LINK_FAILED,
        Some(o) => return Settled(Origin::unrecorded(o.named.clone(), o.reason.clone())),
        None => REASON_LINK_NOT_FOUND,
    };
    LoggedOrigin::NeedsLink {
        dispatcher: named,
        reason,
    }
}

#[cfg(test)]
mod tests;
