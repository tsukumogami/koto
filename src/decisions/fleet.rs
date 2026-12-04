//! The fleet tree's walk and the combined read behind
//! `koto decisions open --person <handle> --at <position> --format v1`.
//!
//! [`walk`] goes down from a position level by level through the children
//! pointers [`crate::session::fleet`] defines, across every workspace
//! prefix and machine sharing the bucket. Each pointer is validated before
//! any key is built from it, and trusted only when the child's own state
//! file, read from the bucket, carries the session id the pointer names
//! and a current dispatcher record naming the node the pointer sits under.
//! A pointer that fails the check is ignored; one that can't be read or
//! doesn't validate names its part in `unread`, never an empty branch. A
//! visited set stops a cycle, and caps on depth and fan-out name what they
//! leave out.
//!
//! [`open_fleet`] reads every node's decisions, resolves each question
//! with koto's one rule ([`super::questions::resolve`]) over an index
//! holding what the walk read, this host's local store and the records
//! the bucket's index says are aimed at each candidate question, and
//! lists the open ones that wait on the person.
//!
//! Nothing here writes, to the bucket or to this host.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{json, Value};

use super::body::{DecisionBody, Recipient};
use super::questions::{self, addressees, identity, is_open, label, subject_str, Runs};
use super::read::{self, Entry};
use super::standing::Index;
use super::store::{self, RemoteObject};
use super::{marker, AREAS, FORMAT_VERSION};
use crate::engine::types::{EventPayload, SessionKind};
use crate::session::fleet::{
    self, dispatched_root, parse_pointer_body, parse_pointer_key, reasons, shown, FleetBucket,
    MACHINE_NOT_KNOWN, MAX_POINTER_BYTES,
};
use crate::session::{state_file_name, Backend, SessionBackend};

/// The deepest level the walk reads below its position; the children of a
/// node at this depth are named unread.
pub const MAX_DEPTH: usize = 32;

/// The most pointers the walk takes under one node; the rest are named
/// unread.
pub const MAX_FANOUT: usize = 256;

/// The largest state file the walk reads to check a child's record.
pub const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

/// How many nodes of one level the walk reads at once.
const LEVEL_WORKERS: usize = 16;

/// One session the walk reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub prefix: String,
    pub name: String,
    /// The machine the pointer to it named, or this machine for the
    /// position.
    pub machine: String,
    /// The session id its header carries, when known.
    pub session_id: Option<String>,
    /// How many pointers below the position it sits.
    pub depth: usize,
    /// What its header says it is.
    pub kind: SessionKind,
    /// Whether its log records a cancel.
    pub cancelled: bool,
}

/// A part of the tree the walk or the read couldn't take: the machine it
/// lives on, or [`MACHINE_NOT_KNOWN`] when no pointer for it was read,
/// what part it is, and why. Never empty in any field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unread {
    pub machine: String,
    pub part: String,
    pub reason: String,
}

impl Unread {
    fn new(machine: &str, part: impl Into<String>, reason: impl Into<String>) -> Self {
        let machine = if machine.is_empty() {
            MACHINE_NOT_KNOWN
        } else {
            machine
        };
        Unread {
            machine: machine.to_string(),
            part: part.into(),
            reason: reason.into(),
        }
    }
}

/// What [`walk`] reached: the position first, then each level in turn,
/// and every part it couldn't read.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub unread: Vec<Unread>,
}

/// What one pointer under a node came to.
enum Child {
    Member(Node),
    /// Not a member: the child is gone, or its record or header doesn't
    /// match the pointer.
    Ignored,
    Unread(Unread),
}

/// The part a node's children are named by when they can't be listed.
fn children_part(node: &Node) -> String {
    format!("children of {}/{}", node.prefix, node.name)
}

/// Walk down from `root` through the children pointers.
///
/// Level by level: every node of a level has its pointers listed and
/// checked at once ([`LEVEL_WORKERS`] at a time), and the members found
/// make the next level. A child already reached is never read again, so a
/// cycle ends. Nothing a node's read fails on holds up its siblings.
pub fn walk<B: FleetBucket>(bucket: &B, root: Node) -> Tree {
    let mut tree = Tree::default();
    let mut visited: BTreeSet<(String, String)> = BTreeSet::new();
    visited.insert((root.prefix.clone(), root.name.clone()));
    let mut level = vec![root.clone()];
    tree.nodes.push(root);
    while !level.is_empty() {
        let (deep, readable): (Vec<Node>, Vec<Node>) =
            level.into_iter().partition(|n| n.depth >= MAX_DEPTH);
        for node in deep {
            tree.unread.push(Unread::new(
                MACHINE_NOT_KNOWN,
                children_part(&node),
                format!("past the walk's depth cap of {MAX_DEPTH}"),
            ));
        }
        let seen = visited.clone();
        let results = in_parallel(&readable, |node| children(bucket, node, &seen));
        let mut next = Vec::new();
        for children in results {
            for child in children {
                match child {
                    Child::Member(node) => {
                        if visited.insert((node.prefix.clone(), node.name.clone())) {
                            next.push(node.clone());
                            tree.nodes.push(node);
                        }
                    }
                    Child::Ignored => {}
                    Child::Unread(u) => tree.unread.push(u),
                }
            }
        }
        level = next;
    }
    tree
}

/// Run `read` over `nodes`, [`LEVEL_WORKERS`] at a time, returning the
/// results in the nodes' order.
fn in_parallel<T: Send>(nodes: &[Node], read: impl Fn(&Node) -> T + Sync) -> Vec<T> {
    if nodes.len() <= 1 {
        return nodes.iter().map(&read).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::with_capacity(nodes.len()));
    std::thread::scope(|scope| {
        for _ in 0..LEVEL_WORKERS.min(nodes.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(node) = nodes.get(i) else { break };
                let r = read(node);
                done.lock().unwrap_or_else(|p| p.into_inner()).push((i, r));
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(|p| p.into_inner());
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// The children `node`'s pointers name, each checked. A child in `seen`,
/// reached on an earlier level, isn't read again.
fn children<B: FleetBucket>(
    bucket: &B,
    node: &Node,
    seen: &BTreeSet<(String, String)>,
) -> Vec<Child> {
    let root = dispatched_root(&node.prefix, &node.name);
    let listed = match bucket.fleet_list(&root) {
        Ok(listed) => listed,
        Err(e) => {
            return vec![Child::Unread(Unread::new(
                MACHINE_NOT_KNOWN,
                children_part(node),
                format!("{}: {e}", reasons::CHILDREN_READ),
            ))]
        }
    };
    let mut out = Vec::new();
    for (i, obj) in listed.iter().enumerate() {
        let rest = obj.key.strip_prefix(&root).unwrap_or(&obj.key);
        if i >= MAX_FANOUT {
            out.push(Child::Unread(Unread::new(
                MACHINE_NOT_KNOWN,
                shown(rest),
                format!(
                    "past the walk's fan-out cap of {MAX_FANOUT} under {}",
                    node.name
                ),
            )));
            continue;
        }
        out.push(child(bucket, node, &obj.key, rest, obj.size, seen));
    }
    out
}

/// One pointer under `node`, at `key`, checked and verified.
fn child<B: FleetBucket>(
    bucket: &B,
    node: &Node,
    key: &str,
    rest: &str,
    size: u64,
    seen: &BTreeSet<(String, String)>,
) -> Child {
    let unread = |machine: &str, part: &str, reason: &str| {
        Child::Unread(Unread::new(machine, shown(part), reason))
    };
    let (prefix, name) = match parse_pointer_key(rest) {
        Ok(child) => child,
        Err(reason) => return unread(MACHINE_NOT_KNOWN, rest, reason),
    };
    if seen.contains(&(prefix.clone(), name.clone())) {
        return Child::Ignored;
    }
    let part = format!("{prefix}/{name}");
    if size > MAX_POINTER_BYTES as u64 {
        return unread(MACHINE_NOT_KNOWN, &part, reasons::BODY_SIZE);
    }
    let bytes = match bucket.fleet_get(key, MAX_POINTER_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return unread(MACHINE_NOT_KNOWN, &part, reasons::BODY_MISSING),
        Err(e) => {
            return unread(
                MACHINE_NOT_KNOWN,
                &part,
                &format!("{}: {e}", reasons::POINTER_READ),
            )
        }
    };
    let body = match parse_pointer_body(&bytes) {
        Ok(body) => body,
        Err(reason) => return unread(MACHINE_NOT_KNOWN, &part, reason),
    };
    let machine = shown(&body.machine);
    let state = format!("{prefix}/{name}/{}", state_file_name(&name));
    let log = match bucket.fleet_get(&state, MAX_STATE_BYTES) {
        // The child is gone: the pointer outlived it.
        Ok(None) => return Child::Ignored,
        Ok(Some(log)) if log.len() > MAX_STATE_BYTES => {
            return unread(&machine, &part, reasons::CHILD_SIZE)
        }
        Ok(Some(log)) => log,
        Err(e) => return unread(&machine, &part, &format!("{}: {e}", reasons::CHILD_READ)),
    };
    let Ok((header, events)) = crate::engine::persistence::parse_state_log(&log) else {
        return unread(&machine, &part, reasons::CHILD_PARSE);
    };
    if header.session_id != body.holder_session_id {
        return Child::Ignored;
    }
    let Some(record) = fleet::current(&events) else {
        return Child::Ignored;
    };
    if !record.names(&node.prefix, &node.name, &prefix) {
        return Child::Ignored;
    }
    Child::Member(Node {
        prefix,
        name,
        machine,
        session_id: Some(header.session_id.clone()),
        depth: node.depth + 1,
        kind: header.session_kind(),
        cancelled: events
            .iter()
            .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. })),
    })
}

/// The bucket's objects of the session at `<prefix>/<name>/` in `areas`,
/// as context keys with their bytes, read and capped as
/// [`crate::session::cloud::CloudBackend::decision_objects`] reads them.
pub fn objects_at<B: FleetBucket>(
    bucket: &B,
    prefix: &str,
    name: &str,
    areas: &[String],
) -> Result<Vec<RemoteObject>, String> {
    use super::body::MAX_BODY_BYTES;
    let ctx = format!("{prefix}/{name}/ctx/");
    let mut out = Vec::new();
    for area in areas {
        let listed = bucket.fleet_list(&format!("{ctx}{area}/"))?;
        if listed.len() > crate::decisions::MAX_AREA_ENTRIES {
            return Err(format!("the bucket's {area}/ holds too many objects"));
        }
        for obj in listed {
            let Some(key) = obj.key.strip_prefix(&ctx) else {
                continue;
            };
            let bytes = if obj.size > MAX_BODY_BYTES as u64 {
                Err(format!("is larger than {MAX_BODY_BYTES} bytes"))
            } else {
                match bucket.fleet_get(&obj.key, MAX_BODY_BYTES) {
                    Ok(Some(b)) if b.len() <= MAX_BODY_BYTES => Ok(b),
                    Ok(Some(_)) => Err(format!("is larger than {MAX_BODY_BYTES} bytes")),
                    Ok(None) => Err("was listed and then couldn't be found".to_string()),
                    Err(e) => Err(e),
                }
            };
            out.push((key.to_string(), bytes));
        }
    }
    Ok(out)
}

/// The entries of a session read from the bucket alone, checked against
/// `session_id`, the id its header carries.
fn entries_from(
    backend: &Backend,
    name: &str,
    objects: Vec<RemoteObject>,
    session_id: &str,
) -> Vec<Entry> {
    let mut listing = store::Listing::default();
    store::merge_remote(&mut listing, objects);
    read::read_listed_as(backend, name, listing, || Some(session_id.to_string()))
}

// ---------------------------------------------------------------------
// The combined read
// ---------------------------------------------------------------------

/// What the combined read found: the open questions waiting on the person
/// that were raised at or below the position, and every part it couldn't
/// read.
pub struct Combined {
    pub items: Vec<Value>,
    pub unread: Vec<Unread>,
}

impl Combined {
    pub fn to_json(&self) -> Value {
        json!({
            "v": FORMAT_VERSION,
            "items": self.items,
            "unread": self.unread,
        })
    }
}

/// `koto decisions open --person <person> --at <position> --format v1`.
///
/// Under the cloud backend the position's tree is [`walk`]ed through the
/// bucket, and the sessions below the position in this host's store join
/// it as members on this machine. Under the local backend there is no bucket and so no tree
/// across machines: the position and the sessions below it in this host's
/// store ([`crate::session::origin::below`]) stand in for it, all on this
/// machine. `position` must be a session or anchor in the local store;
/// the caller has checked it.
pub fn open_fleet(backend: &Backend, person: &str, position: &str) -> Combined {
    let this_machine = shown(&crate::session::version::machine_name());
    let (tree, remote) = match backend {
        Backend::Cloud(cloud) => {
            let root = position_node(backend, position, &cloud.home(position), &this_machine);
            let tree = walk(cloud, root);
            let mut remote: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
            let mut unread = tree.unread.clone();
            let areas: Vec<String> = AREAS.iter().map(|a| a.to_string()).collect();
            let reads = in_parallel(&tree.nodes[1..], |node| {
                objects_at(cloud, &node.prefix, &node.name, &areas)
            });
            for (node, read) in tree.nodes[1..].iter().zip(reads) {
                match read {
                    Ok(objects) => {
                        let id = node.session_id.as_deref().unwrap_or_default();
                        remote.insert(
                            node.name.clone(),
                            entries_from(backend, &node.name, objects, id),
                        );
                    }
                    Err(e) => unread.push(Unread::new(
                        &node.machine,
                        format!("{}/{}", node.prefix, node.name),
                        format!("{}: {e}", reasons::DECISIONS_READ),
                    )),
                }
            }
            // The sessions below the position in this host's store (the
            // runs its anchors hold, the sessions initialized with a
            // dispatcher) are members on this machine, as they are under
            // the local backend.
            let mut nodes = tree.nodes;
            let walked: BTreeSet<String> = nodes.iter().map(|n| n.name.clone()).collect();
            nodes.extend(
                local_below(backend, position)
                    .into_iter()
                    .filter(|name| !walked.contains(name))
                    .map(|name| {
                        let prefix = cloud.home(&name);
                        position_node(backend, &name, &prefix, &this_machine)
                    }),
            );
            (Tree { nodes, unread }, remote)
        }
        Backend::Local(_) => {
            let mut nodes = vec![position_node(backend, position, "", &this_machine)];
            nodes.extend(
                local_below(backend, position)
                    .into_iter()
                    .map(|name| position_node(backend, &name, "", &this_machine)),
            );
            (
                Tree {
                    nodes,
                    unread: Vec::new(),
                },
                BTreeMap::new(),
            )
        }
    };

    // This host's store, local copies only, with the walk's reads over
    // it: an answer recorded here is found wherever it was given.
    let mut cutoffs = BTreeMap::new();
    let mut sessions: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for s in read::local_sessions(backend) {
        if let Ok(Some(m)) = marker::read(&backend.session_dir(&s).join("ctx")) {
            cutoffs.insert(s.clone(), m.decisions_through);
        }
        // The position is read with its bucket objects too.
        let remote_too = s == position && matches!(backend, Backend::Cloud(_));
        sessions.insert(s.clone(), read::read_session_with(backend, &s, remote_too));
    }
    sessions.extend(remote);
    let mut unread = tree.unread;

    let members: BTreeMap<&str, &Node> = tree.nodes.iter().map(|n| (n.name.as_str(), n)).collect();
    let want = Recipient::Person(person.to_string());
    let mut index = Index::from_sessions_cut(sessions.clone(), cutoffs.clone());

    // The records aimed at each candidate question, wherever the bucket's
    // index says they are held, so an answer given outside the tree and
    // off this host still closes its question.
    if let Backend::Cloud(cloud) = backend {
        let targets: BTreeSet<String> = candidates(&index, backend, &members, &want)
            .iter()
            .map(|b| b.session.id.clone())
            .collect();
        let mut added = false;
        for target in targets {
            match aimed_elsewhere(cloud, backend, &target, &sessions) {
                Ok(found) => {
                    for (name, entries) in found {
                        sessions.entry(name).or_default().extend(entries);
                        added = true;
                    }
                }
                Err(e) => unread.push(Unread::new(
                    MACHINE_NOT_KNOWN,
                    format!("records aimed at questions of {target}"),
                    format!("{}: {e}", reasons::ANSWERS_READ),
                )),
            }
        }
        if added {
            index = Index::from_sessions_cut(sessions, cutoffs);
        }
    }

    let mut open = candidates(&index, backend, &members, &want);
    open.sort_by(|a, b| questions::order_key(a).cmp(&questions::order_key(b)));
    let now = std::time::SystemTime::now();
    let items = open
        .iter()
        .map(|b| {
            let node = members.get(b.session.name.as_str()).copied();
            item(backend, b, node, &want, now)
        })
        .collect();
    Combined { items, unread }
}

/// The sessions below `position` in this host's store, as `decisions open
/// --at` reads them ([`crate::session::origin::below`]).
fn local_below(backend: &Backend, position: &str) -> BTreeSet<String> {
    let mut at = BTreeSet::new();
    at.insert(position.to_string());
    crate::session::origin::below(backend, &read::local_sessions(backend), &at)
}

/// The node for `name` on this host: its header's id and kind, read from
/// the local copy.
fn position_node(backend: &Backend, name: &str, prefix: &str, machine: &str) -> Node {
    let header = backend.read_header(name).ok();
    let cancelled = backend
        .read_events_local(name)
        .map(|(_, events)| {
            events
                .iter()
                .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
        })
        .unwrap_or(false);
    Node {
        prefix: prefix.to_string(),
        name: name.to_string(),
        machine: machine.to_string(),
        session_id: header.as_ref().map(|h| h.session_id.clone()),
        depth: 0,
        kind: header.map(|h| h.session_kind()).unwrap_or_default(),
        cancelled,
    }
}

/// The open questions of `index` raised in a member of the tree, matched
/// by name and session id, that wait on `want` now. Each once.
fn candidates<'i>(
    index: &'i Index,
    backend: &Backend,
    members: &BTreeMap<&str, &Node>,
    want: &Recipient,
) -> Vec<&'i DecisionBody> {
    let runs = Runs::new(backend);
    let mut seen = BTreeSet::new();
    questions::decisions(index)
        .filter(|b| {
            members
                .get(b.session.name.as_str())
                .is_some_and(|n| n.session_id.as_deref().is_none_or(|id| id == b.session.id))
        })
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .filter(|b| is_open(index, &runs, b))
        .filter(|b| addressees(index, &runs, b).last() == Some(want))
        .collect()
}

/// The aimed records at `target` (a raiser's session id) the bucket's
/// index names holders for, read from each holder that `held` doesn't
/// already hold, by holder name.
fn aimed_elsewhere(
    cloud: &crate::session::cloud::CloudBackend,
    backend: &Backend,
    target: &str,
    held: &BTreeMap<String, Vec<Entry>>,
) -> Result<Vec<(String, Vec<Entry>)>, String> {
    let holders = cloud.aimed_holders(target).map_err(|e| format!("{e:#}"))?;
    let mut out = Vec::new();
    for (prefix, holder) in holders {
        if held.contains_key(&holder) || !fleet::is_session_name(&holder) {
            continue;
        }
        let state = format!("{prefix}/{holder}/{}", state_file_name(&holder));
        let Some(head) = cloud.fleet_get(&state, 64 * 1024)? else {
            continue;
        };
        let header = crate::engine::persistence::parse_header_bytes(&head)
            .map_err(|e| format!("the header of {prefix}/{holder} can't be read: {e:#}"))?;
        let area = format!("{}/{target}", super::AIMED_AREA);
        let objects = objects_at(cloud, &prefix, &holder, &[area])?;
        out.push((
            holder.clone(),
            entries_from(backend, &holder, objects, &header.session_id),
        ));
    }
    Ok(out)
}

/// One item of the combined read.
fn item(
    backend: &Backend,
    b: &DecisionBody,
    node: Option<&Node>,
    want: &Recipient,
    now: std::time::SystemTime,
) -> Value {
    let age_seconds = crate::engine::wake::parse_rfc3339_millis(&b.time)
        .and_then(|t| now.duration_since(t).ok())
        .map_or(0, |d| d.as_secs());
    let question = subject_str(b, "text").or_else(|| subject_str(b, "question"));
    json!({
        "identity": identity(b),
        "question": question,
        "raised_by": b.session.name,
        "machine": node.map_or_else(|| MACHINE_NOT_KNOWN.to_string(), |n| n.machine.clone()),
        "age_seconds": age_seconds,
        "waiting_on": label(want),
        "kind": Value::Null,
        "raiser_ended": node.is_some_and(|n| raiser_ended(backend, n)),
        "key": Value::Null,
        "links": Value::Array(Vec::new()),
    })
}

/// Whether the session `node` names has ended: a workflow that was
/// cancelled, or an anchor whose close session is there, on this host for
/// the position and in the bucket beside it for every other node.
fn raiser_ended(backend: &Backend, node: &Node) -> bool {
    if node.cancelled {
        return true;
    }
    if node.kind != SessionKind::Anchor {
        return false;
    }
    let closed = crate::session::anchor::close_name(&node.name);
    if node.depth == 0 {
        return crate::session::anchor::close_check(backend, &node.name).is_closed();
    }
    match backend {
        Backend::Cloud(cloud) => {
            let key = format!("{}/{closed}/{}", node.prefix, state_file_name(&closed));
            matches!(cloud.fleet_get(&key, 1), Ok(Some(_)))
        }
        Backend::Local(_) => false,
    }
}

#[cfg(test)]
mod tests;
