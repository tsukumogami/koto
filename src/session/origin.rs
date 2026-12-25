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
//! Everything here but one search reads through the store's own methods
//! ([`OriginStore`]), so under the cloud backend it reads what `koto status`
//! reads. The search for anchors a session's ties would miss (`skipped`)
//! reads this machine's sessions folder directly, on purpose: it looks at
//! every anchor's log, and says so in the ties when that isn't enough.
//!
//! None of it writes to the store: no event, no key, no link, and no push to
//! the bucket. A context key's content is read with
//! [`OriginStore::read_key`], never `ContextStore::get`, because the cloud
//! backend's `get` pushes this host's copy of a key the bucket lacks or holds
//! an older copy of.

use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use crate::engine::types::{
    AnchorOrigin, AnchorStarted, Event, EventPayload, SessionKind, ANCHOR_STARTED,
    DISPATCHER_CORRECTED,
};
use crate::session::anchor::{named_preview, ANCHOR_PREFIX, CLOSED_SUFFIX, ORIGIN_LINK_FAILED};
use crate::session::context::ContextStore;
use crate::session::fleet::{self, record::cause};
use crate::session::links::{self, Link, LinkBody, LinkKind};
use crate::session::local::LocalBackend;
use crate::session::validate::check_session_name;
use crate::session::{state_file_name, Backend, SessionBackend};

/// The store the origin read goes through: its session and context reads,
/// plus a read of a key's content that never writes to the store.
pub trait OriginStore: SessionBackend + ContextStore {
    /// `key`'s content in `session`, read without writing anything to the
    /// store. It has no default on purpose: a store whose `get` can write
    /// (the cloud backend's pushes) must say how it reads without writing,
    /// so a new implementor can't inherit a read that writes.
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>>;

    /// Whether what the store lists for `session` is all there is: `false`
    /// when its bucket couldn't be asked and this machine's copy stands in,
    /// and an error when the bucket answered but its list of keys can't be
    /// read. It has no default either, for the same reason.
    fn keys_answered(&self, session: &str) -> anyhow::Result<bool>;
}

/// A local store keeps no copy elsewhere, so its `get` writes nothing.
impl OriginStore for LocalBackend {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        self.get(session, key)
    }
    fn keys_answered(&self, _session: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

impl OriginStore for Backend {
    fn read_key(&self, session: &str, key: &str) -> anyhow::Result<Vec<u8>> {
        match self {
            Backend::Local(b) => b.get(session, key),
            Backend::Cloud(b) => b.get_without_push(session, key),
        }
    }
    fn keys_answered(&self, session: &str) -> anyhow::Result<bool> {
        match self {
            Backend::Local(b) => b.keys_answered(session),
            Backend::Cloud(b) => b.keys_answered(session),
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

/// On a succession: the anchor belongs to the same agent process, or on a
/// resume to the same conversation, and was opened earlier, and nothing the
/// new anchor recorded leads back to it. A conversation resumed inside a
/// process that already had an anchor gives one, and so does a `/clear` by
/// an older koto, which named the anchor written to last and passed over a
/// newer one.
pub const REASON_SKIPPED: &str = "skipped";
/// The anchor didn't begin with a plain `startup`, or it was opened again
/// after the first of its name was removed, and its creating event names no
/// anchor before it.
pub const REASON_PREDECESSOR_NOT_RECORDED: &str = "predecessor not recorded";
/// The same agent session may have had an earlier anchor that isn't listed:
/// the logs that would show it aren't on this machine or can't be read, a
/// start of the anchor doesn't say which process it was in, or another
/// anchor joined the session in the same instant.
pub const REASON_SKIP_NOT_CHECKED: &str = "skipped anchors not checked";
/// A dispatched-by link that nothing the session recorded accounts for, as
/// `koto session link` writes one.
pub const REASON_LINK_UNEXPLAINED: &str = "link of unknown kind";
/// A change of dispatcher koto can't read: its event is malformed, or an
/// adopted-by link has no event beside it.
pub const REASON_CHANGE_UNREADABLE: &str = "dispatcher change not readable";
/// The bucket couldn't be asked about the session or its anchor, so the list
/// is what this machine's copy shows and may be short or out of date.
pub const REASON_BUCKET_NOT_READ: &str = "bucket not read";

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
        /// `continues`, `correction` or `adopted`. Absent when the
        /// creating event's dispatcher stands.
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
    /// Every tie from `via` (from the session itself when `via` is `null`)
    /// to a session above it, now or earlier, oldest first. Always printed:
    /// empty means koto knows of none, and a koto too old to know prints no
    /// field. See [`Tie`].
    pub ties: Vec<Tie>,
}

/// What a [`Tie`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TieKind {
    /// The dispatcher named when the session was opened.
    Dispatch,
    /// An earlier anchor of the same agent session.
    Succession,
    /// A dispatcher set by a recorded `continues`.
    Continues,
    /// A dispatcher set by a launcher's correction.
    Correction,
    /// A dispatcher set by an owner's adoption.
    Adopted,
    /// koto doesn't know, and `reason` says what it doesn't know. With no
    /// peer, a tie may be missing from the list.
    Unknown,
}

/// One tie between a session and one above it. There is one per tie, not
/// per peer, and a later one leaves those before it as they were, so a list
/// with no change and no `unknown` in it says the dispatcher never changed.
///
/// The exception is an `unknown` that a later change of dispatcher settles.
/// A link of unknown kind, or an adoption whose event was lost, is no longer
/// listed once a change names its peer as the new dispatcher. A dispatch
/// whose link wasn't found reads as a `dispatch` once a change names its
/// peer as the dispatcher before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tie {
    /// The session above, `null` when no name is known.
    pub peer: Option<String>,
    pub kind: TieKind,
    /// On a succession, why koto opened the new anchor (`clear`, `resume`,
    /// `closed` or `migrated`), or [`REASON_SKIPPED`]. On an unknown tie,
    /// what isn't known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Since when the tie has held, RFC 3339. Absent when that isn't known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// On the three changes only: the dispatcher this one replaced, `null`
    /// when there was none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Option<String>>,
}

impl Tie {
    fn new(kind: TieKind, peer: impl Into<Option<String>>, since: Option<String>) -> Self {
        Tie {
            peer: peer.into(),
            kind,
            reason: None,
            since: since.filter(|s| time(s).is_some()),
            replaced: None,
        }
    }

    fn because(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

fn time(at: &str) -> Option<SystemTime> {
    crate::engine::wake::parse_rfc3339_millis(at)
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
    let reads = Reads {
        logs: Some(RefCell::new(HashMap::new())),
        answered: Some(Cell::new(true)),
        ..Reads::new(store)
    };
    let Found { via, origin } = origin_in(&reads, name)?;
    // The ties list links straight from the store, not through `reads`, so
    // they may list only sessions `origin_in` has asked the store about: the
    // session itself, and the anchor it was answered through. Listing any
    // other here would drop a bucket that couldn't be read without a word.
    let mut ties = match &via {
        None => own_ties(store, name)?,
        Some(anchor) => match reads.take_log(anchor) {
            Some(events) => anchor_ties(store, anchor, &events)?,
            None => vec![Tie::new(TieKind::Unknown, None, None).because(REASON_ANCHOR_NOT_FOUND)],
        },
    };
    if reads.answered.as_ref().is_some_and(|a| !a.get()) {
        ties.push(Tie::new(TieKind::Unknown, None, None).because(REASON_BUCKET_NOT_READ));
    }
    Ok(OriginReport {
        session: name.to_string(),
        via,
        origin,
        ties,
    })
}

/// What [`origin_in`] finds: [`OriginReport`]'s fields of the same names.
struct Found {
    via: Option<String>,
    origin: Origin,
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
    /// The logs behind `anchors`, kept for [`origin_of`] alone, whose ties
    /// come from the same read as its origin.
    logs: Option<RefCell<HashMap<String, Vec<Event>>>>,
    /// Whether the bucket answered for every session read, for [`origin_of`]
    /// alone. `None` for [`above`] and [`below`], which take a listing as
    /// the store gives it.
    answered: Option<Cell<bool>>,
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
            logs: None,
            answered: None,
        }
    }

    /// Before `session`'s links are listed: note a bucket that couldn't be
    /// asked, and fail when it answered with a list that can't be read.
    fn ask(&self, session: &str) -> anyhow::Result<()> {
        if let Some(answered) = &self.answered {
            answered.set(self.store.keys_answered(session)? && answered.get());
        }
        Ok(())
    }

    /// Takes `anchor`'s log out, when this reader keeps logs and has read it.
    /// A second call for the same anchor finds nothing.
    fn take_log(&self, anchor: &str) -> Option<Vec<Event>> {
        self.logs.as_ref()?.borrow_mut().remove(anchor)
    }

    fn links(&self, session: &str, kind: LinkKind) -> anyhow::Result<Vec<Link>> {
        let key = (session.to_string(), kind);
        if let Some(kept) = self.links.borrow().get(&key) {
            return kept.clone().map_err(anyhow::Error::msg);
        }
        let read = self
            .ask(session)
            .and_then(|()| links_of(self.store, session, kind));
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
        let read = self.store.read_events(anchor).and_then(|(_, events)| {
            self.ask(anchor)?;
            let read = anchor_read(self.store, anchor, &events)?;
            if let Some(logs) = &self.logs {
                logs.borrow_mut().insert(anchor.to_string(), events);
            }
            Ok(read)
        });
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

fn origin_in<S: OriginStore>(reads: &Reads<'_, S>, name: &str) -> anyhow::Result<Found> {
    let store = reads.store;
    crate::discover::validate_workflow_name(name).map_err(OriginRefusal::InvalidName)?;
    if !store.exists(name) {
        return Err(OriginRefusal::NoSuchSession.into());
    }
    let header = store.read_header(name)?;
    if header.session_kind() == SessionKind::Anchor {
        return Ok(Found {
            via: Some(name.to_string()),
            origin: reads.anchor_origin(name)?,
        });
    }

    let dispatched_by = reads.links(name, LinkKind::DispatchedBy)?;
    if let Some(link) = earliest(&dispatched_by) {
        return Ok(Found {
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
        return Ok(Found {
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
    Ok(Found {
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
fn anchor_read<S: OriginStore>(
    store: &S,
    anchor: &str,
    events: &[Event],
) -> anyhow::Result<AnchorRead> {
    let (named, reason) = match logged_origin(events) {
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

// ---------------------------------------------------------------------
// Ties
// ---------------------------------------------------------------------

/// The ties of a session no anchor answers for: its own dispatched-by
/// links. Only a link `koto init --dispatched-by` or a request leg wrote is
/// known to be a dispatch.
fn own_ties<S: OriginStore>(store: &S, session: &str) -> anyhow::Result<Vec<Tie>> {
    let mut ties = Vec::new();
    for peer in peers_of(store, session, LinkKind::DispatchedBy)? {
        let body = link_body(store, session, LinkKind::DispatchedBy, &peer)?;
        let (at, via) = body.map_or((None, None), |b| (Some(b.at), b.via));
        ties.push(match via.as_deref() {
            Some("init" | "leg") => Tie::new(TieKind::Dispatch, peer, at),
            _ => Tie::new(TieKind::Unknown, peer, at).because(REASON_LINK_UNEXPLAINED),
        });
    }
    ties.sort_by_key(|t| {
        let at = t.since.as_deref().and_then(time);
        (at.is_none(), at)
    });
    Ok(ties)
}

/// The body of `session`'s `kind` link to `peer`, `None` when it isn't one.
fn link_body<S: OriginStore>(
    store: &S,
    session: &str,
    kind: LinkKind,
    peer: &str,
) -> anyhow::Result<Option<LinkBody>> {
    let bytes = store.read_key(session, &links::link_key(kind, peer))?;
    Ok((bytes.len() <= links::MAX_LINK_BODY_BYTES)
        .then(|| serde_json::from_slice::<LinkBody>(&bytes).ok())
        .flatten())
}

/// The event that created an anchor, with its timestamp: the first
/// `anchor_started` that isn't a continue.
fn creating(events: &[Event]) -> Option<(&AnchorStarted, &str)> {
    events.iter().find_map(|e| match &e.payload {
        EventPayload::AnchorStarted(s) if s.opened != "continued" => {
            Some((s, e.timestamp.as_str()))
        }
        _ => None,
    })
}

/// Anchor `anchor`'s ties, from its log `events` and its links.
///
/// The creating event gives the succession and the dispatch, each
/// `dispatcher_corrected` event one change, in the log's order. What the log
/// doesn't account for (a link written by hand, an older record, an anchor
/// passed over) is added as what is known of it, never as a guess.
fn anchor_ties<S: OriginStore>(
    store: &S,
    anchor: &str,
    events: &[Event],
) -> anyhow::Result<Vec<Tie>> {
    let linked = peers_of(store, anchor, LinkKind::DispatchedBy)?;
    let mut ties = Vec::new();
    let mut explained: Vec<&str> = Vec::new();
    // Ties the log doesn't give in order, each put where its own time falls.
    let mut loose = Vec::new();

    if let Some((started, at)) = creating(events) {
        let since = || Some(at.to_string());
        if let Some(p) = &started.predecessor {
            explained.push(p);
            let mut tie = Tie::new(TieKind::Succession, p.clone(), since());
            tie.reason = started.reason.clone();
            ties.push(tie);
        } else if started.opened == "reopened" || started.source != "startup" {
            ties.push(
                Tie::new(TieKind::Unknown, None, since()).because(REASON_PREDECESSOR_NOT_RECORDED),
            );
        }
        let (before, later) = skipped(store, anchor, events);
        ties.extend(before);
        loose.extend(later);

        let named = match &started.origin {
            Some(AnchorOrigin::Dispatched { dispatcher }) => Ok(Some(dispatcher)),
            Some(AnchorOrigin::NoDispatcher) => Ok(None),
            Some(AnchorOrigin::Unrecorded { reason, .. }) => Err(reason.as_str()),
            None => started
                .dispatched_by
                .as_ref()
                .map(Some)
                .ok_or(REASON_LEGACY),
        };
        match named {
            Ok(Some(d)) => {
                explained.push(d);
                // The reason the event gives is ignored: koto writes only
                // ORIGIN_LINK_FAILED, so any other one takes a log written
                // by hand.
                let failed = events
                    .iter()
                    .any(|e| matches!(&e.payload, EventPayload::OriginUnrecorded(_)));
                // A change that names it as the dispatcher before confirms
                // the dispatch, whatever became of the link since.
                let replaced = events.iter().any(|e| {
                    matches!(&e.payload, EventPayload::DispatcherCorrected(c)
                        if c.old.as_ref() == Some(d))
                });
                ties.push(if linked.contains(d) || (replaced && !failed) {
                    Tie::new(TieKind::Dispatch, d.clone(), since())
                } else {
                    Tie::new(TieKind::Unknown, d.clone(), since()).because(if failed {
                        ORIGIN_LINK_FAILED
                    } else {
                        REASON_LINK_NOT_FOUND
                    })
                });
            }
            Ok(None) => {}
            Err(reason) => ties.push(Tie::new(TieKind::Unknown, None, since()).because(reason)),
        }
    } else {
        ties.push(Tie::new(TieKind::Unknown, None, None).because(REASON_LEGACY));
    }

    for event in events {
        let since = Some(event.timestamp.clone());
        match &event.payload {
            EventPayload::DispatcherCorrected(c) => {
                let kind = match c.cause.as_str() {
                    cause::CONTINUES => TieKind::Continues,
                    cause::CORRECTION => TieKind::Correction,
                    cause::ADOPTED => TieKind::Adopted,
                    _ => TieKind::Unknown,
                };
                let valid = fleet::is_session_name(&c.new);
                explained.push(&c.new);
                let peer = valid.then(|| c.new.clone());
                ties.push(if valid && kind != TieKind::Unknown {
                    Tie {
                        replaced: Some(c.old.clone()),
                        ..Tie::new(kind, peer, since)
                    }
                } else {
                    Tie::new(TieKind::Unknown, peer, since).because(REASON_CHANGE_UNREADABLE)
                });
            }
            EventPayload::Unknown { type_name, .. } if type_name == DISPATCHER_CORRECTED => {
                ties.push(Tie::new(TieKind::Unknown, None, since).because(REASON_CHANGE_UNREADABLE))
            }
            _ => {}
        }
    }

    // Links nothing above accounts for.
    for peer in linked.iter().filter(|p| !explained.contains(&p.as_str())) {
        let at = link_body(store, anchor, LinkKind::DispatchedBy, peer)?.map(|b| b.at);
        loose.push(Tie::new(TieKind::Unknown, peer.clone(), at).because(REASON_LINK_UNEXPLAINED));
    }
    for peer in peers_of(store, anchor, LinkKind::AdoptedBy)? {
        // An adopter that already was the dispatcher gets the link alone.
        let known = |t: &Tie| t.kind != TieKind::Succession && t.peer.as_ref() == Some(&peer);
        if !ties.iter().any(known) {
            let at = link_body(store, anchor, LinkKind::AdoptedBy, &peer)?.map(|b| b.at);
            loose.push(
                Tie::new(TieKind::Unknown, peer.clone(), at).because(REASON_CHANGE_UNREADABLE),
            );
        }
    }
    for tie in loose {
        let after =
            |t: &Tie, at: SystemTime| t.since.as_deref().and_then(time).is_none_or(|m| m > at);
        let place = tie
            .since
            .as_deref()
            .and_then(time)
            .and_then(|at| ties.iter().position(|t| after(t, at)))
            .unwrap_or(ties.len());
        ties.insert(place, tie);
    }
    Ok(ties)
}

/// A time `anchor` joined an agent session that may have had other anchors
/// before: it was created, or continued in a process it hadn't named.
struct Join<'a> {
    /// The digest that session's anchors share: the process's, or the
    /// transcript's on a resume under a new id. `None` when none was given.
    key: Option<&'a str>,
    at: &'a str,
    /// The anchor was created at `startup`, which says that the process had
    /// just begun. It's believed unless a log shows an earlier anchor.
    startup: bool,
}

fn joins(events: &[Event]) -> Vec<Join<'_>> {
    let mut found: Vec<Join> = Vec::new();
    for event in events {
        let mut join = Join {
            key: None,
            at: &event.timestamp,
            startup: false,
        };
        let s = match &event.payload {
            EventPayload::AnchorStarted(s) => s,
            // A start koto can't read may be one in another process.
            EventPayload::Unknown { type_name, .. } if type_name == ANCHOR_STARTED => {
                found.push(join);
                continue;
            }
            _ => continue,
        };
        let created = s.opened != "continued";
        join.key = s.process.as_deref();
        join.startup = created && s.source == "startup";
        let known = match join.key {
            Some(_) => found.iter().any(|j| j.key == join.key),
            // A compaction stays in the process it happens in, and `other`
            // with no process is a program opening the anchor for a session
            // that runs already. Any other start may be in a new process.
            None => matches!(s.source.as_str(), "compact" | "other"),
        };
        if created || !known {
            found.push(join);
        }
        if created && s.source == "resume" && s.transcript.is_some() {
            found.push(Join {
                key: s.transcript.as_deref(),
                at: &event.timestamp,
                startup: false,
            });
        }
    }
    found
}

/// The earlier anchors of the agent sessions `anchor` was part of that
/// nothing recorded leads back to, each as a succession of reason
/// [`REASON_SKIPPED`]; and an unknown tie when there may be one that this
/// machine can't see. First those from when `anchor` was created, then those
/// from when it was resumed later.
///
/// An anchor that a later one joined the session after is left to that later
/// one, so going back anchor by anchor passes each once. The logs compared
/// are this machine's copies. An agent process and the anchors it opens are
/// on one machine, taken to be the one `anchor` was created on, so elsewhere
/// the copies can show an earlier anchor but not that there is none.
fn skipped<S: OriginStore>(store: &S, anchor: &str, events: &[Event]) -> (Vec<Tie>, Vec<Tie>) {
    let created_on = events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { machine, .. } => machine.as_deref(),
        _ => None,
    });
    let here = created_on == Some(crate::session::version::machine_name().as_str());
    let session_dir = store.session_dir(anchor);
    let base = session_dir.parent().unwrap_or(&session_dir);
    let mut logs = Logs::under(base, anchor);
    if !here {
        logs.add_dispatchers(store, anchor, events);
    }
    logs.warn_unread();

    let started = creating(events).map(|(s, _)| s);
    let mut reached = chain(base, started.and_then(|s| s.predecessor.as_deref()));
    let (mut before, mut later) = (Vec::new(), Vec::new());
    let mut said = false;
    let joins = joins(events);
    for join in &joins {
        let since = || Some(join.at.to_string());
        let mut ties = Vec::new();
        let mut undecided = false;
        let joined_at = join.key.zip(time(join.at));
        if let Some((key, at)) = joined_at {
            let siblings = logs.siblings(key);
            for (name, joined) in siblings.iter().filter(|(_, joined)| *joined <= at) {
                let taken_over = siblings.iter().any(|(_, j)| joined < j && *j < at);
                if taken_over || reached.iter().any(|r| r == name) {
                    continue;
                }
                if *joined == at {
                    // In the same instant: which came first isn't known.
                    undecided = true;
                    continue;
                }
                reached.push(name.to_string());
                ties.push(
                    Tie::new(TieKind::Succession, name.to_string(), since())
                        .because(REASON_SKIPPED),
                );
            }
        }
        // The list is short unless each of these holds: the join says which
        // session it was in and when, every log that could show an earlier
        // anchor was read, each one found is before or after it, and those
        // logs are all there are, or `startup` says that there is none.
        let complete = joined_at.is_some()
            && logs.unread.is_empty()
            && !undecided
            && (here || (join.startup && created_on.is_some()));
        // Once is enough: it says that the list may be short.
        if !complete && !said {
            said = true;
            ties.push(Tie::new(TieKind::Unknown, None, since()).because(REASON_SKIP_NOT_CHECKED));
        }
        if join.at == joins[0].at {
            before.extend(ties);
        } else {
            later.extend(ties);
        }
    }
    (before, later)
}

/// An `anchor_started` event with its time.
type Start = (AnchorStarted, SystemTime);

/// The logs an anchor is compared with.
struct Logs {
    /// Each other anchor's name and starts, as far as they can be read.
    starts: Vec<(String, Vec<Start>)>,
    /// What couldn't be read in full: an anchor, or the sessions folder.
    unread: Vec<String>,
}

impl Logs {
    /// The anchors in the sessions folder `base`, `anchor` left out.
    fn under(base: &Path, anchor: &str) -> Self {
        let mut logs = Logs {
            starts: Vec::new(),
            unread: Vec::new(),
        };
        let folder = || base.display().to_string();
        let Ok(entries) = std::fs::read_dir(base) else {
            logs.unread.push(folder());
            return logs;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                logs.unread.push(folder());
                continue;
            };
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name == anchor || !name.starts_with(ANCHOR_PREFIX) || name.ends_with(CLOSED_SUFFIX) {
                continue;
            }
            // A name koto gives no session, as a copy made by hand can have.
            if check_session_name(&name).is_err() {
                continue;
            }
            // No log, so no anchor: a directory being created or removed.
            let Some(log) = local_log(base, &name) else {
                continue;
            };
            let read = log.map_or((Vec::new(), false), |log| starts(&log));
            logs.add(name, read);
        }
        logs
    }

    fn add(&mut self, name: String, (starts, whole): (Vec<Start>, bool)) {
        if !whole {
            self.unread.push(name.clone());
        }
        self.starts.push((name, starts));
    }

    /// Add the dispatchers `anchor` has had, from the store: away from the
    /// machine it ran on they are the anchors whose names are known, and one
    /// opened by hand can name its own session's earlier anchor. One the
    /// store doesn't hold was removed, like any other earlier anchor that is
    /// gone.
    fn add_dispatchers<S: OriginStore>(&mut self, store: &S, anchor: &str, events: &[Event]) {
        let named = events.iter().flat_map(|e| match &e.payload {
            EventPayload::AnchorStarted(s) if s.opened != "continued" => {
                vec![s.dispatched_by.as_deref()]
            }
            EventPayload::DispatcherCorrected(c) => vec![c.old.as_deref(), Some(&c.new)],
            _ => Vec::new(),
        });
        for name in named.flatten() {
            let had = |(n, _): &(String, Vec<Start>)| n == name;
            if name == anchor || !fleet::is_session_name(name) || self.starts.iter().any(had) {
                continue;
            }
            let read = match store.exists_checked(name) {
                Ok(false) => continue,
                Ok(true) => store.read_events(name).ok().map(|(_, e)| starts_of(&e)),
                Err(_) => None,
            };
            self.add(name.to_string(), read.unwrap_or((Vec::new(), false)));
        }
    }

    /// Name on stderr what couldn't be read, so it can be repaired or
    /// removed: until then no list on this machine reads as complete.
    fn warn_unread(&self) {
        let shown = 5;
        if self.unread.is_empty() {
            return;
        }
        let more = match self.unread.len().saturating_sub(shown) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let names: Vec<&str> = self.unread.iter().take(shown).map(String::as_str).collect();
        eprintln!(
            "warning: can't read every anchor's log, so an earlier anchor may be missing from the \
             ties: {}{more}",
            names.join(", ")
        );
    }

    /// The anchors that belong to the agent session `key` names, oldest
    /// first, each with when it joined.
    fn siblings(&self, key: &str) -> Vec<(&str, SystemTime)> {
        let ours = |s: &AnchorStarted| {
            s.process.as_deref() == Some(key) || s.transcript.as_deref() == Some(key)
        };
        let mut found: Vec<(&str, SystemTime)> = self
            .starts
            .iter()
            .filter_map(|(name, starts)| {
                let (_, at) = starts.iter().find(|(s, _)| ours(s))?;
                Some((name.as_str(), *at))
            })
            .collect();
        found.sort_by_key(|(_, joined)| *joined);
        found
    }
}

/// An anchor's log as this machine holds it, or `None` when there is none.
fn local_log(base: &Path, name: &str) -> Option<std::io::Result<String>> {
    match std::fs::read_to_string(base.join(name).join(state_file_name(name))) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        read => Some(read),
    }
}

/// The starts in an anchor's `log`, and whether the log is whole: it has a
/// header and the event that created the anchor, and no line is damaged. A
/// last line with no newline is an append in progress and isn't counted as
/// damage, as koto's log reader doesn't. Only the lines that name the event
/// are parsed; the others are looked at from both ends, which finds a line
/// cut short at a fraction of the cost.
fn starts(log: &str) -> (Vec<Start>, bool) {
    let mut lines = log.split_inclusive('\n');
    let header = lines
        .next()
        .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok());
    let kind = header.as_ref().and_then(|h| h.get("kind"));
    match kind.and_then(|k| k.as_str()) {
        Some(SessionKind::ANCHOR) => {}
        // A session of another kind that has an anchor's prefix.
        _ if header.as_ref().is_some_and(|h| h.get("workflow").is_some()) => {
            return (Vec::new(), true)
        }
        _ => return (Vec::new(), false),
    }
    let (mut found, mut whole) = (Vec::new(), true);
    for line in lines.filter(|l| !l.trim().is_empty()) {
        let text = line.trim();
        let read = if text.contains(ANCHOR_STARTED) {
            start(text)
        } else if text.starts_with('{') && text.ends_with('}') {
            Ok(None)
        } else {
            Err(())
        };
        match read {
            Ok(started) => found.extend(started),
            Err(()) => whole &= !line.ends_with('\n'),
        }
    }
    whole &= found.iter().any(|(s, _)| s.opened != "continued");
    (found, whole)
}

/// The `anchor_started` event in `line`, `None` when it holds another event,
/// and an error when it can't be read.
fn start(line: &str) -> Result<Option<Start>, ()> {
    let mut event: serde_json::Value = serde_json::from_str(line).map_err(drop)?;
    if event.get("type").and_then(|t| t.as_str()) != Some(ANCHOR_STARTED) {
        return Ok(None);
    }
    let at = event.get("timestamp").and_then(|t| t.as_str());
    let at = at.and_then(time).ok_or(())?;
    let payload = event.get_mut("payload").ok_or(())?.take();
    let started = serde_json::from_value(payload).map_err(drop)?;
    Ok(Some((started, at)))
}

/// [`starts`], from a log read through the store.
fn starts_of(events: &[Event]) -> (Vec<Start>, bool) {
    let (mut found, mut whole) = (Vec::new(), true);
    for event in events {
        match &event.payload {
            EventPayload::AnchorStarted(s) => match time(&event.timestamp) {
                Some(at) => found.push((s.clone(), at)),
                None => whole = false,
            },
            EventPayload::Unknown { type_name, .. } if type_name == ANCHOR_STARTED => whole = false,
            _ => {}
        }
    }
    (found, whole)
}

/// The anchors reached from `from` by each one's recorded predecessor, as
/// far as this machine's copies lead.
fn chain(base: &Path, from: Option<&str>) -> Vec<String> {
    let mut reached: Vec<String> = Vec::new();
    let mut next = from.map(str::to_string);
    while let Some(name) = next
        .filter(|n| reached.len() < crate::session::anchor_chain::MAX_CHAIN && !reached.contains(n))
    {
        next = local_log(base, &name).and_then(Result::ok).and_then(|log| {
            let (starts, _) = starts(&log);
            starts
                .into_iter()
                .find(|(s, _)| s.opened != "continued")
                .and_then(|(s, _)| s.predecessor)
        });
        reached.push(name);
    }
    reached
}

#[cfg(test)]
mod tests;
