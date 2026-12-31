//! The fleet tree's walk and the combined read behind
//! `koto decisions open --person <handle> --at <position> --format v1`.
//!
//! [`walk`] goes down from a position level by level through the children
//! pointers [`crate::session::fleet`] defines, across every workspace
//! prefix and machine sharing the bucket. Each pointer is validated before
//! any key is built from it, and trusted only when the child's own state
//! file, read from the bucket, carries the session id the pointer names
//! and a current dispatcher record naming the node the pointer sits under.
//! A child this host holds, and whose copy the bucket's listing confirms,
//! is read from disk; its own log says where it belongs, and its pointer is
//! fetched only when [`machine_of`] needs it. A pointer that fails the check
//! is ignored; one that can't be read or doesn't validate names its part in
//! `unread`, never an empty branch. A visited set stops a cycle, and caps on
//! depth and fan-out name what they leave out.
//!
//! The sessions only this host's links lead to come after that walk: each
//! one's place is looked up and its copy here checked against the bucket,
//! and when all are checked, a second walk goes on below those the bucket
//! holds. A session whose name the read already took from another place is
//! then named unread, unless it is the source an import left behind.
//!
//! [`open_fleet`] reads every node's decisions, resolves each question
//! with koto's one rule ([`super::questions::resolve`]) over an index
//! holding what the walk read, this host's local store and the records
//! the bucket's index says are aimed at each candidate question, and
//! lists the open ones that wait on the person.
//!
//! Nothing here writes, to the bucket or to this host.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use super::body::{DecisionBody, Recipient};
use super::chain;
use super::questions::{self, identity, label, subject_str, Runs};
use super::read::{self, Entry};
use super::standing::{Index, QuestionIndex};
use super::store::{self, RemoteObject};
use super::{marker, AREAS, FORMAT_VERSION};
use crate::engine::types::{producing_machine, Event, EventPayload, SessionKind};
use crate::session::cloud::LocalFirst;
use crate::session::fleet::{
    self, dispatched_root, holds_root, parse_holds_body, parse_pointer_body, parse_pointer_key,
    reasons, shown, FleetBucket, Listed, MACHINE_NOT_KNOWN, MAX_POINTER_BYTES,
};
use crate::session::{state_file_name, Backend, SessionBackend};
use koto_session_reader::decisions::entry::{read_listed_owned, OwnIds};

/// The deepest level the walk reads below the node it starts from: the
/// position, or a session only this host's links lead to, wherever that one
/// stands. The children of a node at this depth are named unread.
pub const MAX_DEPTH: usize = 32;

/// The most pointers the walk takes under one node, and the most holds
/// pointers under one anchor; the rest are named unread.
pub const MAX_FANOUT: usize = 256;

/// The largest state file the walk reads to check a child's record.
pub const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

/// How many of the walk's reads run at once.
const LEVEL_WORKERS: usize = 16;

/// The walk's deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadlines {
    /// The longest one request to the bucket is waited for.
    pub request: Duration,
    /// The longest the reads below one child of the position take, or those
    /// of one session only this host's links lead to (the lookup of its
    /// place, its check and the walk below it), counted from the first of
    /// them and only while one of them is under way: time they all wait
    /// their turn in the walk's queue isn't the subtree's.
    pub subtree: Duration,
    /// The longest the whole listing takes, counted from the walk's start.
    /// One longer than [`DEADLINES`]' also says the caller asked for more
    /// time: the read then names each raiser it couldn't look up, which
    /// fails the gate, where it otherwise passes over it.
    pub listing: Duration,
}

/// 3 s per request, 10 s per subtree, 20 s per listing.
pub const DEADLINES: Deadlines = Deadlines {
    request: Duration::from_secs(3),
    subtree: Duration::from_secs(10),
    listing: Duration::from_secs(20),
};

/// The share of a caller's deadline a walk leaves for the work after it: a
/// fifth, so 60 s of 300. It is a share and not a fixed time because that
/// work isn't only local: finding where an entry's raiser stands makes
/// bucket requests, one after another ([`Deadlines::lookups`]).
const ANSWER_SHARE: u32 = 5;

/// The longest one request is waited for however long the caller waits:
/// the longest timeout koto gives any bucket request.
const MAX_REQUEST: Duration = Duration::from_secs(60);

/// The longest a listing takes however long the caller waits: a day, which
/// no read needs, so any number of seconds a caller passes can be added to
/// the clock.
const MAX_LISTING: Duration = Duration::from_secs(24 * 3600);

impl Deadlines {
    /// The deadlines of a read whose caller said how long it will wait and
    /// has `left` of that (koto#1038), never shorter than [`DEADLINES`].
    ///
    /// The listing takes all but one part in [`ANSWER_SHARE`], in whole
    /// seconds, since a reason in `unread` shows it. A subtree that keeps
    /// answering may take as long as the listing. A request keeps today's
    /// share of the listing (3 s of 20), so a child that never answers
    /// gives its worker back long before the listing ends.
    pub fn within(left: Duration) -> Self {
        let listing = Duration::from_secs((left - left / ANSWER_SHARE).as_secs()).min(MAX_LISTING);
        if listing <= DEADLINES.listing {
            return DEADLINES;
        }
        Deadlines {
            request: (listing * 3 / 20).min(MAX_REQUEST),
            subtree: listing,
            listing,
        }
    }

    /// The longest until the read stops looking for where raisers stand,
    /// counted from the walk's start: half of what the listing left of the
    /// caller's deadline, which leaves the other half to answer in, naming
    /// the raisers it didn't look for, before the command's own deadline
    /// ends the read with nothing. A session read under way is waited for, five
    /// requests of 3 s at most, so when the bucket is that slow for each, only
    /// a deadline of about 150 s or more leaves enough for it. `None`
    /// under [`DEADLINES`], when no caller asked for more.
    fn lookups(&self) -> Option<Duration> {
        (self.listing > DEADLINES.listing).then(|| self.listing + self.listing / 8)
    }
}

/// What a walk reads besides the tree itself.
#[derive(Debug, Clone)]
pub struct Walk {
    pub deadlines: Deadlines,
    /// The decision areas read for every node below the position; none
    /// when empty.
    pub areas: Vec<String>,
}

impl Default for Walk {
    fn default() -> Self {
        Walk {
            deadlines: DEADLINES,
            areas: Vec::new(),
        }
    }
}

/// One session the walk reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub prefix: String,
    /// The prefix the pointer to it named, which its links are read under:
    /// `prefix`, unless a replace under the same name moved the live
    /// session to one of its own.
    pub linked_at: String,
    pub name: String,
    /// The machine its questions are listed under: the one its log or the
    /// pointer to it names ([`machine_of`] when it was read from this host's
    /// disk, else the pointer's), or [`MACHINE_NOT_KNOWN`]. This machine for
    /// the position, and for every session of a store that isn't shared.
    /// Under the cloud backend, a session no pointer led to takes the one
    /// its log names, never this machine by default. A workflow reached
    /// through an anchor's holds pointer takes the anchor's.
    pub machine: String,
    /// The session id its header carries, when known.
    pub session_id: Option<String>,
    /// How many pointers it sits below the node its walk started from: the
    /// position, or a session only this host's links lead to. A held
    /// workflow sits at its anchor's depth.
    pub depth: usize,
    /// What its header says it is.
    pub kind: SessionKind,
    /// Whether its log records a cancel.
    pub cancelled: bool,
    /// The anchor whose holds pointer reached it, for a held workflow.
    pub held_by: Option<String>,
    /// The earlier sessions its header says it took over in a replace, as
    /// `(name, session id)`: the records they left it carry those ids.
    pub absorbed: Vec<(String, String)>,
}

impl Node {
    fn part(&self) -> String {
        format!("{}/{}", self.prefix, self.name)
    }

    fn key(&self) -> (String, String) {
        (self.prefix.clone(), self.name.clone())
    }
}

/// A part of the tree the walk or the read couldn't take: the machine it
/// lives on, or [`MACHINE_NOT_KNOWN`] when nothing read names one, what part
/// it is, and why. A copy on this host that couldn't be checked is a part on
/// this machine. Never empty in any field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unread {
    pub machine: String,
    pub part: String,
    pub reason: String,
}

impl Unread {
    pub fn new(machine: &str, part: impl Into<String>, reason: impl Into<String>) -> Self {
        let machine = if machine.is_empty() {
            MACHINE_NOT_KNOWN
        } else {
            machine
        };
        let part = part.into();
        let reason = reason.into();
        Unread {
            machine: machine.to_string(),
            part: if part.is_empty() {
                "(unnamed part)".to_string()
            } else {
                part
            },
            reason: if reason.is_empty() {
                "not read".to_string()
            } else {
                reason
            },
        }
    }
}

/// What [`walk`] reached: the position first, then the rest in the order
/// they were reached, shallower first; every part it couldn't read; and,
/// when the walk was asked to read decision areas, each node's objects by
/// `(prefix, name)`, with the session id it was imported from for a node
/// whose records name one.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub unread: Vec<Unread>,
    pub objects: BTreeMap<(String, String), Vec<RemoteObject>>,
    pub imported: BTreeMap<(String, String), String>,
}

/// The part a node's children are named by when they can't be listed.
fn children_part(node: &Node) -> String {
    format!("children of {}", node.part())
}

/// The part an anchor's held workflows are named by when they can't be
/// listed.
fn holds_part(node: &Node) -> String {
    format!("workflows held by {}", node.part())
}

// ---------------------------------------------------------------------
// Deadlines
// ---------------------------------------------------------------------

/// Which deadline cut a read short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    Subtree,
    Listing,
}

/// How long one subtree's requests have been under way. The walk reads
/// every subtree through one queue, so between two of its requests a
/// subtree may wait for its siblings' turns; that wait isn't charged to it
/// (koto#1038). Requests of one subtree running at once are charged once.
#[derive(Debug, Default)]
struct Subtree(Mutex<Spent>);

#[derive(Debug, Default)]
struct Spent {
    /// How many of its requests are under way.
    running: usize,
    /// When the oldest unbroken run of them began.
    since: Option<Instant>,
    /// What the runs before it took.
    before: Duration,
}

impl Subtree {
    fn lock(&self) -> MutexGuard<'_, Spent> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spent(&self) -> Duration {
        let s = self.lock();
        s.before + s.since.map_or(Duration::ZERO, |at| at.elapsed())
    }

    /// Charge the subtree until the guard is dropped.
    fn begin(&self) -> UnderWay<'_> {
        let mut s = self.lock();
        s.running += 1;
        s.since.get_or_insert_with(Instant::now);
        UnderWay(self)
    }
}

/// One request of a subtree, under way until this is dropped.
struct UnderWay<'a>(&'a Subtree);

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.running -= 1;
        if s.running == 0 {
            if let Some(at) = s.since.take() {
                s.before += at.elapsed();
            }
        }
    }
}

/// The deadlines one read is under: the listing's end, and the subtree it
/// is in, whose deadline counts from its first request.
#[derive(Debug, Clone)]
struct Clock {
    deadlines: Deadlines,
    listing_end: Instant,
    /// When the lookups after the walk stop ([`Deadlines::lookups`]).
    lookups_end: Option<Instant>,
    subtree: Option<Arc<Subtree>>,
}

impl Clock {
    fn start(deadlines: Deadlines) -> Self {
        let now = Instant::now();
        Clock {
            deadlines,
            listing_end: now + deadlines.listing,
            lookups_end: deadlines.lookups().map(|d| now + d),
            subtree: None,
        }
    }

    /// This clock in a subtree of its own, unless it is in one already.
    fn in_subtree(mut self) -> Self {
        self.subtree.get_or_insert_with(Arc::default);
        self
    }

    /// What is left of the subtree's deadline; `None` outside a subtree.
    fn subtree_left(&self) -> Option<Duration> {
        let subtree = self.subtree.as_ref()?;
        Some(self.deadlines.subtree.saturating_sub(subtree.spent()))
    }

    fn cut(&self) -> Option<Cut> {
        if Instant::now() >= self.listing_end {
            Some(Cut::Listing)
        } else if self.subtree_left().is_some_and(|left| left.is_zero()) {
            Some(Cut::Subtree)
        } else {
            None
        }
    }

    /// How long the next request may wait: the request deadline, or less
    /// when the subtree or the listing ends sooner.
    fn wait(&self) -> Result<Duration, Cut> {
        if let Some(cut) = self.cut() {
            return Err(cut);
        }
        Ok(self.deadlines.request.min(self.left()))
    }

    /// What is left until the subtree or the listing ends, whichever is
    /// sooner.
    fn left(&self) -> Duration {
        let listing = self.listing_end.saturating_duration_since(Instant::now());
        self.subtree_left()
            .map_or(listing, |left| listing.min(left))
    }

    fn reason(&self, cut: Cut) -> String {
        match cut {
            Cut::Subtree => format!(
                "the subtree's read passed its {} deadline",
                fleet::shown_wait(self.deadlines.subtree)
            ),
            Cut::Listing => format!(
                "the listing passed its {} deadline before this was read",
                fleet::shown_wait(self.deadlines.listing)
            ),
        }
    }
}

/// Why a read under a [`Clock`] didn't answer.
enum Miss {
    /// A deadline ended it, or it would have started past one.
    Cut(String),
    /// The bucket's own failure, or the request deadline.
    Failed(String),
}

impl Miss {
    /// The reason an unread part gives: a deadline's own, or `what` with
    /// the failure.
    fn reason(self, what: &str) -> String {
        match self {
            Miss::Cut(r) => r,
            Miss::Failed(e) => format!("{what}: {e}"),
        }
    }
}

fn ask<T>(clock: &Clock, request: impl FnOnce(Duration) -> Result<T, String>) -> Result<T, Miss> {
    // Charged from before the wait is measured, so a request that waits out
    // what is left of its subtree finds the deadline passed.
    let _under_way = clock.subtree.as_deref().map(Subtree::begin);
    let wait = clock.wait().map_err(|c| Miss::Cut(clock.reason(c)))?;
    request(wait).map_err(|e| match clock.cut() {
        Some(c) => Miss::Cut(clock.reason(c)),
        None => Miss::Failed(e),
    })
}

fn list<B: FleetBucket>(bucket: &B, clock: &Clock, prefix: &str) -> Result<Vec<Listed>, Miss> {
    ask(clock, |wait| bucket.fleet_list_within(prefix, wait))
}

fn get<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    key: &str,
    max: usize,
) -> Result<Option<Vec<u8>>, Miss> {
    ask(clock, |wait| bucket.fleet_get_within(key, max, wait))
}

/// Every object of the session at `<prefix>/<name>`, listed a page at a
/// time.
fn objects_listed<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    prefix: &str,
    name: &str,
) -> Result<Vec<fleet::Tagged>, Miss> {
    let root = format!("{prefix}/{name}/");
    let mut objects = Vec::new();
    let mut from: Option<String> = None;
    loop {
        let page = ask(clock, |wait| {
            bucket.fleet_page_within(&root, from.as_deref(), wait)
        })?;
        objects.extend(page.objects);
        if page.next.is_none() {
            return Ok(objects);
        }
        from = page.next;
    }
}

/// The session at `<prefix>/<name>` from this host's disk, when one listing
/// of it confirms the copy here. `Ok(None)` when this host holds no such
/// session or its copy isn't confirmed: the bucket is read instead. `Err`
/// is the unread part, on this machine, when the listing failed, or when
/// the confirmed log is over the size cap or can't be parsed.
fn read_here<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    prefix: &str,
    name: &str,
) -> Result<Option<Read>, Unread> {
    let Some(machine) = bucket.held_here(prefix, name) else {
        return Ok(None);
    };
    let unread = |reason: String| Unread::new(machine, format!("{prefix}/{name}"), reason);
    let listed = objects_listed(bucket, clock, prefix, name)
        .map_err(|miss| unread(miss.reason(reasons::HERE_READ)))?;
    let Some(log) = bucket.confirm_here(prefix, name, listed) else {
        return Ok(None);
    };
    if log.len() > MAX_STATE_BYTES {
        return Err(unread(reasons::CHILD_SIZE.to_string()));
    }
    parsed(log).map(Some).map_err(unread)
}

// ---------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------

/// One read the walk has still to make.
enum Task {
    /// List the children pointers under a member.
    Children { node: Node, clock: Clock },
    /// List the holds pointers under a member.
    Holds { node: Node, clock: Clock },
    /// Read a member's decision areas.
    Decisions { node: Node, clock: Clock },
    /// Read and verify one children pointer under `parent`.
    Pointer {
        parent: Node,
        key: String,
        prefix: String,
        name: String,
        size: u64,
        clock: Clock,
    },
    /// Read and verify one holds pointer under `anchor`.
    Held {
        anchor: Node,
        key: String,
        prefix: String,
        name: String,
        size: u64,
        clock: Clock,
    },
}

impl Task {
    /// The task named unread for `reason`: a pointer's under this machine
    /// when this host holds the session it names.
    fn unread<B: FleetBucket>(&self, bucket: &B, reason: String) -> Unread {
        match self {
            Task::Children { node, .. } => Unread::new(&node.machine, children_part(node), reason),
            Task::Holds { node, .. } => Unread::new(&node.machine, holds_part(node), reason),
            Task::Decisions { node, .. } => Unread::new(&node.machine, node.part(), reason),
            Task::Pointer { prefix, name, .. } | Task::Held { prefix, name, .. } => {
                let machine = bucket.held_here(prefix, name).unwrap_or(MACHINE_NOT_KNOWN);
                Unread::new(machine, format!("{prefix}/{name}"), reason)
            }
        }
    }

    fn clock(&self) -> &Clock {
        match self {
            Task::Children { clock, .. }
            | Task::Holds { clock, .. }
            | Task::Decisions { clock, .. }
            | Task::Pointer { clock, .. }
            | Task::Held { clock, .. } => clock,
        }
    }
}

/// What one task found.
enum Found {
    /// A child reached through a children pointer, verified.
    Member(Node, Clock),
    /// A workflow reached through a holds pointer, verified.
    Held(Node, Clock),
    /// Reads still to make.
    Task(Task),
    Unread(Unread),
    Objects((String, String), Vec<RemoteObject>),
    /// The session id the node was imported from.
    Imported((String, String), String),
    /// Not a member: the session is gone, or its record, header or link
    /// doesn't back the pointer.
    Ignored,
}

/// The walk's shared state.
struct Shared {
    queue: VecDeque<Task>,
    running: usize,
    visited: BTreeSet<(String, String)>,
    tree: Tree,
    read_decisions: bool,
}

impl Shared {
    fn take(&mut self, found: Vec<Found>) {
        for f in found {
            match f {
                Found::Member(node, clock) => {
                    if self.visited.insert(node.key()) {
                        self.tree.nodes.push(node.clone());
                        self.queue.push_back(Task::Children {
                            node: node.clone(),
                            clock: clock.clone(),
                        });
                        self.queue.push_back(Task::Holds {
                            node: node.clone(),
                            clock: clock.clone(),
                        });
                        if self.read_decisions {
                            self.queue.push_back(Task::Decisions { node, clock });
                        }
                    }
                }
                Found::Held(node, clock) => {
                    if self.visited.insert(node.key()) {
                        self.tree.nodes.push(node.clone());
                        // A held run can dispatch an anchor too.
                        self.queue.push_back(Task::Children {
                            node: node.clone(),
                            clock: clock.clone(),
                        });
                        if self.read_decisions {
                            self.queue.push_back(Task::Decisions { node, clock });
                        }
                    }
                }
                Found::Task(task) => {
                    // A child already reached is never read again, so a
                    // cycle ends.
                    let seen = match &task {
                        Task::Pointer { prefix, name, .. } | Task::Held { prefix, name, .. } => {
                            self.visited.contains(&(prefix.clone(), name.clone()))
                        }
                        _ => false,
                    };
                    if !seen {
                        self.queue.push_back(task);
                    }
                }
                Found::Unread(u) => self.tree.unread.push(u),
                Found::Ignored => {}
                Found::Objects(at, objects) => {
                    self.tree.objects.insert(at, objects);
                }
                Found::Imported(at, id) => {
                    self.tree.imported.insert(at, id);
                }
            }
        }
    }
}

/// Walk down from `root` through the children pointers and each member's
/// holds pointers, under the default deadlines, reading the tree only.
pub fn walk<B: FleetBucket>(bucket: &B, root: Node) -> Tree {
    walk_with(bucket, root, &Walk::default())
}

/// Walk down from `root`.
///
/// Every member has its children pointers listed, and its holds pointers
/// unless it is a held workflow, which holds none. Every pointer is
/// checked on its own: [`LEVEL_WORKERS`] reads run at once from one queue,
/// so a node whose reads stall holds up none of its siblings. A children
/// pointer is trusted only when the child's current dispatcher record names
/// the node it sits under and its header carries the pointer's session id;
/// a holds pointer only when the workflow's header carries its session id
/// and the workflow holds a held-by link to the anchor. A child already
/// reached is never read again, so a cycle ends. With `opts.areas` set,
/// each member below the position has those decision areas read too.
///
/// A session a pointer names and `bucket` holds on this host
/// ([`FleetBucket::held_here`]) is listed first. When that listing confirms
/// the copy here, the session is read from disk: a child's own dispatcher
/// record, or a workflow's held-by link, says whether it is a member. A
/// child's pointer is then fetched only when [`machine_of`] needs it.
///
/// Each request waits at most `opts.deadlines.request`; the reads below
/// one child of the position stop once they have been under way for
/// `opts.deadlines.subtree`, and the whole walk, reads still queued
/// included, at `opts.deadlines.listing` from its start. Every read a
/// deadline cut, or that never started, is named unread with its
/// machine: this one for a pointer to a session held here, and
/// [`MACHINE_NOT_KNOWN`] when no pointer for it was read otherwise.
pub fn walk_with<B: FleetBucket>(bucket: &B, root: Node, opts: &Walk) -> Tree {
    let clock = Clock::start(opts.deadlines);
    walk_from(
        bucket,
        vec![(root, clock.clone())],
        BTreeSet::new(),
        opts,
        &clock,
    )
}

/// [`walk_with`] from several `roots` at once, each read under its own
/// clock, all of them ending with `clock`'s listing. One queue and one set
/// of [`LEVEL_WORKERS`] serve them all. A session at one of the places in
/// `reached` isn't read. The tree's nodes begin with the roots.
fn walk_from<B: FleetBucket>(
    bucket: &B,
    roots: Vec<(Node, Clock)>,
    reached: BTreeSet<(String, String)>,
    opts: &Walk,
    clock: &Clock,
) -> Tree {
    let starts = roots.len();
    let mut shared = Shared {
        queue: VecDeque::new(),
        running: 0,
        visited: reached,
        tree: Tree::default(),
        read_decisions: !opts.areas.is_empty(),
    };
    for (root, clock) in roots {
        shared.visited.insert(root.key());
        shared.tree.nodes.push(root.clone());
        shared.queue.push_back(Task::Children {
            node: root.clone(),
            clock: clock.clone(),
        });
        shared.queue.push_back(Task::Holds { node: root, clock });
    }
    let state = Mutex::new(shared);
    let wake = Condvar::new();
    let lock = || state.lock().unwrap_or_else(|p| p.into_inner());

    std::thread::scope(|scope| {
        for _ in 0..LEVEL_WORKERS {
            scope.spawn(|| loop {
                let task = {
                    let mut s = lock();
                    loop {
                        let now = Instant::now();
                        if now >= clock.listing_end {
                            wake.notify_all();
                            return;
                        }
                        if let Some(task) = s.queue.pop_front() {
                            s.running += 1;
                            break task;
                        }
                        if s.running == 0 {
                            wake.notify_all();
                            return;
                        }
                        s = wake
                            .wait_timeout(s, clock.listing_end - now)
                            .unwrap_or_else(|p| p.into_inner())
                            .0;
                    }
                };
                let found = run(bucket, opts, task);
                let mut s = lock();
                s.take(found);
                s.running -= 1;
                wake.notify_all();
            });
        }
    });

    let mut shared = state.into_inner().unwrap_or_else(|p| p.into_inner());
    // What the listing deadline left unread.
    let left: Vec<Task> = shared.queue.drain(..).collect();
    for task in left {
        let reason = task.clock().reason(Cut::Listing);
        shared.tree.unread.push(task.unread(bucket, reason));
    }
    let mut tree = shared.tree;
    // The roots first, then shallower before deeper, each level in the
    // order it was reached; the unread parts in a stable order.
    tree.nodes[starts..].sort_by_key(|n| n.depth);
    tree.unread
        .sort_by(|a, b| (&a.part, &a.reason).cmp(&(&b.part, &b.reason)));
    tree
}

/// Run one task.
fn run<B: FleetBucket>(bucket: &B, opts: &Walk, task: Task) -> Vec<Found> {
    if let Some(cut) = task.clock().cut() {
        let reason = task.clock().reason(cut);
        return vec![Found::Unread(task.unread(bucket, reason))];
    }
    match task {
        Task::Children { node, clock } => children(bucket, &node, clock),
        Task::Holds { node, clock } => holds(bucket, &node, clock),
        Task::Decisions { node, clock } => {
            match objects_within(bucket, &clock, &node.prefix, &node.name, &opts.areas) {
                Ok(mut objects) => {
                    let id = node.session_id.as_deref().unwrap_or_default();
                    let at = (node.prefix.as_str(), node.name.as_str());
                    let own = (id, node.absorbed.as_slice());
                    let mut found = match imported_id(bucket, &clock, at, &mut objects, own) {
                        Ok(None) => Vec::new(),
                        Ok(Some(id)) => vec![Found::Imported(node.key(), id)],
                        Err(miss) => vec![Found::Unread(Unread::new(
                            &node.machine,
                            node.part(),
                            miss.reason(reasons::IMPORT_READ),
                        ))],
                    };
                    found.push(Found::Objects(node.key(), objects));
                    found
                }
                Err(miss) => vec![Found::Unread(Unread::new(
                    &node.machine,
                    node.part(),
                    miss.reason(reasons::DECISIONS_READ),
                ))],
            }
        }
        Task::Pointer {
            parent,
            key,
            prefix,
            name,
            size,
            clock,
        } => {
            // A child of the position is a subtree of its own.
            let clock = clock.in_subtree();
            vec![child(bucket, &parent, &key, prefix, name, size, clock)]
        }
        Task::Held {
            anchor,
            key,
            prefix,
            name,
            size,
            clock,
        } => {
            let clock = clock.in_subtree();
            vec![held(bucket, &anchor, &key, prefix, name, size, clock)]
        }
    }
}

/// The children pointers under `node`, each a task of its own; a key that
/// fails validation is named unread here.
fn children<B: FleetBucket>(bucket: &B, node: &Node, clock: Clock) -> Vec<Found> {
    if node.depth >= MAX_DEPTH {
        return vec![Found::Unread(Unread::new(
            MACHINE_NOT_KNOWN,
            children_part(node),
            format!("past the walk's depth cap of {MAX_DEPTH}"),
        ))];
    }
    let root = dispatched_root(&node.prefix, &node.name);
    let listed = match list(bucket, &clock, &root) {
        Ok(listed) => listed,
        Err(miss) => {
            return vec![Found::Unread(Unread::new(
                MACHINE_NOT_KNOWN,
                children_part(node),
                miss.reason(reasons::CHILDREN_READ),
            ))]
        }
    };
    let mut out = Vec::new();
    for (i, obj) in listed.into_iter().enumerate() {
        let rest = obj.key.strip_prefix(&root).unwrap_or(&obj.key).to_string();
        if i >= MAX_FANOUT {
            out.push(Found::Unread(Unread::new(
                MACHINE_NOT_KNOWN,
                shown(&rest),
                format!(
                    "past the walk's fan-out cap of {MAX_FANOUT} under {}",
                    node.name
                ),
            )));
            continue;
        }
        match parse_pointer_key(&rest) {
            Ok((prefix, name)) => out.push(Found::Task(Task::Pointer {
                parent: node.clone(),
                key: obj.key,
                prefix,
                name,
                size: obj.size,
                clock: clock.clone(),
            })),
            Err(reason) => out.push(Found::Unread(Unread::new(
                MACHINE_NOT_KNOWN,
                shown(&rest),
                reason,
            ))),
        }
    }
    out
}

/// The holds pointers under `node`, each a task of its own. A held
/// workflow holds nothing itself, so it isn't listed.
fn holds<B: FleetBucket>(bucket: &B, node: &Node, clock: Clock) -> Vec<Found> {
    if node.held_by.is_some() {
        return Vec::new();
    }
    let root = holds_root(&node.prefix, &node.name);
    let listed = match list(bucket, &clock, &root) {
        Ok(listed) => listed,
        Err(miss) => {
            return vec![Found::Unread(Unread::new(
                &node.machine,
                holds_part(node),
                miss.reason(reasons::HOLDS_READ),
            ))]
        }
    };
    let mut out = Vec::new();
    for (i, obj) in listed.into_iter().enumerate() {
        let rest = obj.key.strip_prefix(&root).unwrap_or(&obj.key).to_string();
        if i >= MAX_FANOUT {
            out.push(Found::Unread(Unread::new(
                &node.machine,
                shown(&rest),
                format!(
                    "past the walk's fan-out cap of {MAX_FANOUT} workflows held by {}",
                    node.name
                ),
            )));
            continue;
        }
        match parse_pointer_key(&rest) {
            Ok((prefix, name)) => out.push(Found::Task(Task::Held {
                anchor: node.clone(),
                key: obj.key,
                prefix,
                name,
                size: obj.size,
                clock: clock.clone(),
            })),
            Err(reason) => out.push(Found::Unread(Unread::new(
                &node.machine,
                shown(&rest),
                reason,
            ))),
        }
    }
    out
}

/// A session's state file as the walk read it: its header, its events and
/// its bytes.
type Read = (crate::engine::types::StateFileHeader, Vec<Event>, Vec<u8>);

/// The state file of `<prefix>/<name>`, parsed, or why it isn't a member:
/// `Ok(None)` when it is gone.
fn state_of<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    prefix: &str,
    name: &str,
) -> Result<Option<Read>, String> {
    let state = format!("{prefix}/{name}/{}", state_file_name(name));
    let log = match get(bucket, clock, &state, MAX_STATE_BYTES) {
        Ok(None) => return Ok(None),
        Ok(Some(log)) if log.len() > MAX_STATE_BYTES => return Err(reasons::CHILD_SIZE.to_string()),
        Ok(Some(log)) => log,
        Err(miss) => return Err(miss.reason(reasons::CHILD_READ)),
    };
    parsed(log).map(Some)
}

fn parsed(log: Vec<u8>) -> Result<Read, String> {
    let (header, events) = crate::engine::persistence::parse_state_log(&log)
        .map_err(|_| reasons::CHILD_PARSE.to_string())?;
    Ok((header, events, log))
}

/// Where the session a pointer reached at `<prefix>/<name>` lives now: the
/// same place, unless a replace that kept the name sealed its log there,
/// when the walk follows the seals (and the name's forward) to the live
/// session, as a command naming it would
/// ([`crate::session::cloud::live_place`]). The pointer was checked against
/// the log it named; the node is the live session. `Err` names why the live
/// session couldn't be reached.
fn followed<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    prefix: String,
    name: &str,
    read: Read,
) -> Result<(String, Read), String> {
    let at = crate::engine::types::SessionPlace {
        prefix: prefix.clone(),
        name: name.to_string(),
    };
    let mut fetch = |key: &str| match get(bucket, clock, key, MAX_STATE_BYTES) {
        Ok(Some(log)) if log.len() > MAX_STATE_BYTES => Err(reasons::CHILD_SIZE.to_string()),
        Ok(found) => Ok(found),
        Err(miss) => Err(miss.reason(reasons::CHILD_READ)),
    };
    match crate::session::cloud::live_place(name, &prefix, &at, &read.2, &mut fetch) {
        Ok(None) => Ok((prefix, read)),
        Ok(Some((place, log))) => Ok((place.prefix, parsed(log)?)),
        Err(why) => Err(format!("{}: {why}", reasons::REPLACED_UNREACHED)),
    }
}

/// The `(name, session id)` pairs `header` says its session took over.
fn absorbed_pairs(header: &crate::engine::types::StateFileHeader) -> Vec<(String, String)> {
    header
        .absorbed
        .iter()
        .filter(|a| !a.session_id.is_empty())
        .map(|a| (a.name.clone(), a.session_id.clone()))
        .collect()
}

fn cancelled(events: &[Event]) -> bool {
    events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::WorkflowCancelled { .. }))
}

/// The machine to list the session at `<prefix>/<name>` under, `read` being
/// its log from this host's disk. The log's name is taken, with no request.
/// When the log names none, or the bucket's version record isn't the one on
/// this host, the pointer at `key` is asked. [`MACHINE_NOT_KNOWN`] when that
/// doesn't answer for this session, and never this machine by default. The
/// version check guards against a log read here that isn't from the version
/// of the session the bucket holds now.
fn machine_of<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    key: &str,
    (prefix, name): (&str, &str),
    read: &Read,
) -> String {
    let (header, events, _) = read;
    if bucket.same_version_here(prefix, name) {
        if let Some(machine) = producing_machine(events) {
            return shown(&machine);
        }
    }
    let pointer = get(bucket, clock, key, MAX_POINTER_BYTES).ok().flatten();
    pointer
        .and_then(|bytes| parse_pointer_body(&bytes).ok())
        .filter(|body| body.holder_session_id == header.session_id)
        .map_or_else(
            || MACHINE_NOT_KNOWN.to_string(),
            |body| shown(&body.machine),
        )
}

/// The machine the log holding `events` names, or [`MACHINE_NOT_KNOWN`].
fn logged_machine(events: &[Event]) -> String {
    producing_machine(events).map_or_else(|| MACHINE_NOT_KNOWN.to_string(), |m| shown(&m))
}

/// One children pointer under `node`, at `key`, naming `<prefix>/<name>`,
/// checked and verified.
#[allow(clippy::too_many_arguments)]
fn child<B: FleetBucket>(
    bucket: &B,
    node: &Node,
    key: &str,
    prefix: String,
    name: String,
    size: u64,
    clock: Clock,
) -> Found {
    let part = format!("{prefix}/{name}");
    let unread = |machine: &str, reason: String| Found::Unread(Unread::new(machine, &part, reason));
    if size > MAX_POINTER_BYTES as u64 {
        return unread(MACHINE_NOT_KNOWN, reasons::BODY_SIZE.to_string());
    }
    let (machine, read) = match read_here(bucket, &clock, &prefix, &name) {
        Ok(Some(read)) => (
            machine_of(bucket, &clock, key, (&prefix, &name), &read),
            read,
        ),
        Err(part) => return Found::Unread(part),
        Ok(None) => {
            let bytes = match get(bucket, &clock, key, MAX_POINTER_BYTES) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return unread(MACHINE_NOT_KNOWN, reasons::BODY_MISSING.to_string()),
                Err(miss) => return unread(MACHINE_NOT_KNOWN, miss.reason(reasons::POINTER_READ)),
            };
            let body = match parse_pointer_body(&bytes) {
                Ok(body) => body,
                Err(reason) => return unread(MACHINE_NOT_KNOWN, reason.to_string()),
            };
            let machine = shown(&body.machine);
            let read = match state_of(bucket, &clock, &prefix, &name) {
                // The child is gone: the pointer outlived it.
                Ok(None) => return Found::Ignored,
                Ok(Some(read)) => read,
                Err(reason) => return unread(&machine, reason),
            };
            if read.0.session_id != body.holder_session_id {
                return Found::Ignored;
            }
            (machine, read)
        }
    };
    let Some(record) = fleet::current(&read.1) else {
        return Found::Ignored;
    };
    if !record.names(&node.prefix, &node.name, &prefix) {
        return Found::Ignored;
    }
    let linked_at = prefix.clone();
    let (prefix, (header, events, _)) = match followed(bucket, &clock, prefix, &name, read) {
        Ok(found) => found,
        Err(reason) => return unread(&machine, reason),
    };
    Found::Member(
        Node {
            prefix,
            linked_at,
            name,
            machine,
            session_id: Some(header.session_id.clone()),
            depth: node.depth + 1,
            kind: header.session_kind(),
            cancelled: cancelled(&events),
            held_by: None,
            absorbed: absorbed_pairs(&header),
        },
        clock,
    )
}

/// One holds pointer under `anchor`, at `key`, naming workflow
/// `<prefix>/<name>`, checked and verified.
#[allow(clippy::too_many_arguments)]
fn held<B: FleetBucket>(
    bucket: &B,
    anchor: &Node,
    key: &str,
    prefix: String,
    name: String,
    size: u64,
    clock: Clock,
) -> Found {
    let part = format!("{prefix}/{name}");
    let unread = |reason: String| Found::Unread(Unread::new(&anchor.machine, &part, reason));
    if size > MAX_POINTER_BYTES as u64 {
        return unread(reasons::BODY_SIZE.to_string());
    }
    let read = match read_here(bucket, &clock, &prefix, &name) {
        Ok(Some(read)) => read,
        Err(part) => return Found::Unread(part),
        Ok(None) => {
            let bytes = match get(bucket, &clock, key, MAX_POINTER_BYTES) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return unread(reasons::BODY_MISSING.to_string()),
                Err(miss) => return unread(miss.reason(reasons::POINTER_READ)),
            };
            let body = match parse_holds_body(&bytes) {
                Ok(body) => body,
                Err(reason) => return unread(reason.to_string()),
            };
            let read = match state_of(bucket, &clock, &prefix, &name) {
                Ok(None) => return Found::Ignored,
                Ok(Some(read)) => read,
                Err(reason) => return unread(reason),
            };
            if read.0.session_id != body.holder_session_id {
                return Found::Ignored;
            }
            read
        }
    };
    // The workflow's own record of being held: its held-by link to this
    // anchor. A holds pointer the workflow doesn't back is ignored.
    let link = format!(
        "{prefix}/{name}/ctx/{}",
        crate::session::links::link_key(crate::session::links::LinkKind::HeldBy, &anchor.name)
    );
    match get(
        bucket,
        &clock,
        &link,
        crate::session::links::MAX_LINK_BODY_BYTES,
    ) {
        Ok(Some(_)) => {}
        Ok(None) => return Found::Ignored,
        Err(miss) => return unread(miss.reason(reasons::HELD_LINK_READ)),
    }
    let linked_at = prefix.clone();
    let (prefix, (header, events, _)) = match followed(bucket, &clock, prefix, &name, read) {
        Ok(found) => found,
        Err(reason) => return unread(reason),
    };
    Found::Held(
        Node {
            prefix,
            linked_at,
            name,
            machine: anchor.machine.clone(),
            session_id: Some(header.session_id.clone()),
            depth: anchor.depth,
            kind: header.session_kind(),
            cancelled: cancelled(&events),
            held_by: Some(anchor.name.clone()),
            absorbed: absorbed_pairs(&header),
        },
        clock,
    )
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
    let clock = Clock::start(Deadlines {
        listing: Duration::from_secs(24 * 3600),
        ..DEADLINES
    });
    objects_within(bucket, &clock, prefix, name, areas).map_err(|m| match m {
        Miss::Cut(r) | Miss::Failed(r) => r,
    })
}

/// [`objects_at`] under `clock`.
fn objects_within<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    prefix: &str,
    name: &str,
    areas: &[String],
) -> Result<Vec<RemoteObject>, Miss> {
    use super::body::MAX_BODY_BYTES;
    use crate::decisions::{fan_out, OBJECT_WORKERS};
    let ctx = format!("{prefix}/{name}/ctx/");
    // The areas are listed at once, and then their objects fetched at
    // once; the first area to fail, in the areas' order, fails the read.
    let listings = fan_out(areas, OBJECT_WORKERS, |area| {
        list(bucket, clock, &format!("{ctx}{area}/"))
    });
    let mut wanted = Vec::new();
    for (area, listed) in areas.iter().zip(listings) {
        let listed = listed?;
        if listed.len() > crate::decisions::MAX_AREA_ENTRIES {
            return Err(Miss::Failed(format!(
                "the bucket's {area}/ holds too many objects"
            )));
        }
        wanted.extend(listed.into_iter().filter_map(|obj| {
            let key = obj.key.strip_prefix(&ctx)?.to_string();
            Some((key, obj))
        }));
    }
    let fetched = fan_out(&wanted, OBJECT_WORKERS, |(_, obj)| {
        if obj.size > MAX_BODY_BYTES as u64 {
            return Ok(Err(format!("is larger than {MAX_BODY_BYTES} bytes")));
        }
        match get(bucket, clock, &obj.key, MAX_BODY_BYTES) {
            Ok(Some(b)) if b.len() <= MAX_BODY_BYTES => Ok(Ok(b)),
            Ok(Some(_)) => Ok(Err(format!("is larger than {MAX_BODY_BYTES} bytes"))),
            Ok(None) => Ok(Err("was listed and then couldn't be found".to_string())),
            // A deadline ends the session's read: what it held is named
            // unread, never read as partial.
            Err(Miss::Cut(r)) => Err(Miss::Cut(r)),
            Err(Miss::Failed(e)) => Ok(Err(e)),
        }
    });
    let mut out = Vec::with_capacity(wanted.len());
    for ((key, _), bytes) in wanted.into_iter().zip(fetched) {
        out.push((key, bytes?));
    }
    Ok(out)
}

/// The session id the session at `<prefix>/<name>` was imported from, when
/// one of its `objects` names a session that is neither it (`own`'s id) nor
/// one it took over (`own`'s pairs): the records an import carries keep the
/// source's id. Most sessions hold no such record, and cost no request. The
/// ones a read leaves out ([`read::Carried::leaves_out`]) are taken out of
/// `objects`.
fn imported_id<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    (prefix, name): (&str, &str),
    objects: &mut Vec<RemoteObject>,
    (id, absorbed): (&str, &[(String, String)]),
) -> Result<Option<String>, Miss> {
    const MAX: usize = 64 * 1024;
    let foreign = |(key, bytes): &RemoteObject| {
        let area = store::Area::of_key(key);
        area.zip(bytes.as_ref().ok())
            .is_some_and(|((area, _), bytes)| {
                read::foreign_id(&area, bytes, id, absorbed).is_some()
            })
    };
    if !objects.iter().any(foreign) {
        return Ok(None);
    }
    let key = format!(
        "{prefix}/{name}/ctx/{}",
        crate::session::hierarchy::IMPORTED_FROM_KEY
    );
    let Some(bytes) = get(bucket, clock, &key, MAX)? else {
        if absorbed.is_empty() {
            return Ok(None);
        }
        let log = state_of(bucket, clock, prefix, name).map_err(Miss::Failed)?;
        let carried = log.map_or(read::Carried::Nothing, |(_, events, _)| {
            read::Carried::of(&events)
        });
        objects.retain(|(key, bytes)| {
            let area = store::Area::of_key(key);
            !area
                .zip(bytes.as_ref().ok())
                .is_some_and(|((area, _), b)| carried.leaves_out(&area, b, id, absorbed))
        });
        return Ok(match carried {
            read::Carried::From(id) => Some(id),
            _ => None,
        });
    };
    let unreadable = || Miss::Failed("it isn't a record koto can read".to_string());
    if bytes.len() > MAX {
        return Err(unreadable());
    }
    let record: crate::session::hierarchy::ImportedFrom =
        serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
    Ok(Some(record.from_session_id).filter(|id| !id.is_empty()))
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

/// What the combined read found: the open questions raised at or below the
/// position that wait on the person, on a session or anchor of the tree,
/// or on one outside it, and every part it couldn't read.
pub struct Combined {
    pub items: Vec<Value>,
    /// The parts the read couldn't take. A record whose bytes it couldn't
    /// get is always here: it may be what brings a question back into the
    /// tree.
    pub unread: Vec<Unread>,
    /// The identities of listed questions, besides those waiting outside
    /// the tree, whose question or some entry about it carries no
    /// `written_by`: written by a koto older than [`LIFECYCLE_SINCE`].
    pub unstamped: Vec<String>,
    /// The identities of listed questions that wait on a session or anchor
    /// outside the tree, passed or carried up past it. The listing shows
    /// them; the owner gate counts as it did before they were listed, so
    /// it leaves them out.
    pub beyond: BTreeSet<String>,
    /// The parts the read couldn't take that the gate doesn't need: a
    /// record this koto read and doesn't understand, aimed at a question
    /// waiting or raised outside the tree, and whether a raiser closed. The
    /// listing names them; the gate doesn't.
    pub ungated_unread: Vec<Unread>,
    /// One `{session, open, limit}` entry for each run with an item in the
    /// read whose open needs waiting on a person pass
    /// [`questions::PERSON_LIMIT`], counted as the write path counts them
    /// ([`questions::open_to_person`]). The read still lists every item.
    pub limits: Vec<Value>,
    /// The sessions and anchors the read covered: the position, and for an
    /// anchor every member of its family ([`open_family`]).
    pub covered: Vec<String>,
}

/// The first koto version that stamps `written_by` and writes the
/// lifecycle kinds; the version a gate over owner questions needs.
pub const LIFECYCLE_SINCE: &str = "0.48.0";

impl Combined {
    pub fn to_json(&self) -> Value {
        let unread: Vec<&Unread> = self.unread.iter().chain(&self.ungated_unread).collect();
        json!({
            "v": FORMAT_VERSION,
            "items": self.items,
            "unread": unread,
            "limits": self.limits,
            "covered": self.covered,
        })
    }

    /// The owner gate's verdict over this read: it passes only when no
    /// question waits on the person, no part went unread, and every listed
    /// question was written by a koto at [`LIFECYCLE_SINCE`] or later. A
    /// question settled on the owner's intent is closed and reported by
    /// its kind; an unread part is unknown for its machine, never zero. A
    /// question waiting on a session or anchor outside the tree
    /// ([`Combined::beyond`]) is listed but not counted here, and neither
    /// is a part the verdict doesn't need ([`Combined::ungated_unread`]).
    ///
    /// Only asks enter `open` and `closed`: an item whose `need_kind` is
    /// `action`, `check` or `review` never fails the gate, settled or not.
    /// Each such item still open is named in `other_needs` (its identity
    /// and need kind), so a passing gate doesn't read as nothing waiting on
    /// the person. A stored kind this version can't read reads as `ask`,
    /// and so counts here, as does an item that carries no `need_kind`.
    pub fn gate_json(&self) -> Value {
        let in_tree: Vec<&Value> = self
            .items
            .iter()
            .filter(|i| {
                !i["identity"]
                    .as_str()
                    .is_some_and(|id| self.beyond.contains(id))
            })
            .collect();
        // Only the three other kinds leave the counts: an item with any
        // other `need_kind`, or none, counts as an ask, so the split fails
        // closed.
        let (others, counted): (Vec<&Value>, Vec<&Value>) = in_tree
            .into_iter()
            .partition(|i| matches!(i["need_kind"].as_str(), Some("action" | "check" | "review")));
        let open: Vec<&Value> = counted
            .iter()
            .copied()
            .filter(|i| i["kind"] != "settled-on-intent")
            .collect();
        let closed: Vec<Value> = counted
            .iter()
            .copied()
            .filter(|i| i["kind"] == "settled-on-intent")
            .map(|i| json!({"identity": i["identity"], "kind": i["kind"]}))
            .collect();
        let other_needs: Vec<Value> = others
            .into_iter()
            .filter(|i| i["kind"] != "settled-on-intent")
            .map(|i| json!({"identity": i["identity"], "need_kind": i["need_kind"]}))
            .collect();
        let refused = !self.unstamped.is_empty();
        let mut out = json!({
            "v": FORMAT_VERSION,
            "pass": open.is_empty() && self.unread.is_empty() && !refused,
            "open": open,
            "closed": closed,
            "unknown": self.unread,
            "other_needs": other_needs,
            "needs": LIFECYCLE_SINCE,
        });
        if refused {
            out["refused"] = json!({
                "reason": "older_records",
                "message": format!(
                    "the gate needs records written by koto {LIFECYCLE_SINCE} or later; \
                     {} predates it",
                    self.unstamped.join(", ")
                ),
                "identities": self.unstamped,
            });
        }
        out
    }
}

/// `koto decisions open --person <person> --at <position> --format v1`.
///
/// Under the cloud backend the position's tree is [`walk`]ed through the
/// bucket, and the sessions below the position in this host's store join
/// it; one the walk didn't reach is listed under the machine its log names,
/// if any. Under the local backend there is no bucket and so no tree across
/// machines: the position and the sessions below it in this host's store
/// ([`crate::session::origin::below`]) stand in for it, all on this
/// machine. `position` must be a session or anchor in the local store;
/// the caller has checked it.
///
/// The listing deadline of `deadlines` covers the walk and the reads of the
/// records aimed at each question that follow it.
pub fn open_fleet(
    backend: &Backend,
    person: &str,
    position: &str,
    deadlines: Deadlines,
) -> Combined {
    open_positions_with(backend, person, &[position.to_string()], deadlines)
}

/// One position's own records and the tree below it.
struct PositionRead {
    /// The part the position is named by and what its own areas gave;
    /// `None` when its place isn't known, so that they're read from this
    /// host's store alone, or when that store doesn't list the position.
    own: Option<(String, SessionRead)>,
    tree: Tree,
}

/// The records of `name` in this host's store with the bucket's `objects`
/// merged in, under `part` on `machine`.
fn read_merged(
    backend: &Backend,
    name: &str,
    mut objects: store::Chunk,
    machine: &str,
    part: &str,
) -> SessionRead {
    let strays = objects.as_mut().map(take_strays).unwrap_or_default();
    let mut listing = store::list_merged(backend, name, &[&objects]);
    read::leave_out(backend, name, &mut listing);
    read_session(
        listing,
        &strays,
        machine,
        || part.to_string(),
        |l| read::read_listed(backend, name, l, true),
    )
}

/// What the bucket holds of a member beside this host's copy: its decision
/// objects, and its state file when that was read.
type Beside = (Vec<RemoteObject>, Option<Read>);

/// A member this host's own links name and the walk didn't reach.
struct Linked<'a> {
    prefix: &'a str,
    name: &'a str,
    /// Whether `prefix` is the prefix of the directory the command runs in.
    own_workspace: bool,
}

/// One linked member's check.
struct Checked {
    /// Its prefix and whether that is the prefix of the directory the
    /// command runs in, or why its place isn't known.
    place: Result<(String, bool), String>,
    /// What [`beside_local`] says, `Ok(None)` for a member the walk already
    /// named.
    beside: Result<Option<Beside>, String>,
    /// The clock of its subtree: the reads below it go on under it.
    clock: Clock,
}

/// The prefix of this host's session `name` and whether it is the prefix of
/// the directory the command runs in, looked up under `clock` with at most
/// `ask` for each listing
/// ([`crate::session::cloud::CloudBackend::home_within`]), or why it isn't
/// known. A recorded prefix costs no request and is known past the deadline
/// too. The lookup is made with no time left as well, so that it counts as
/// failed for the rest of the read and nothing asks again.
fn place_within(
    cloud: &crate::session::cloud::CloudBackend,
    clock: &Clock,
    name: &str,
    ask: Duration,
) -> Result<(String, bool), String> {
    let _under_way = clock.subtree.as_deref().map(Subtree::begin);
    match cloud.home_within(name, ask, clock.left()) {
        Ok(Some(place)) => Ok(place),
        Ok(None) => Err(reasons::TWO_PLACES.to_string()),
        Err(e) => Err(match clock.cut() {
            Some(cut) => clock.reason(cut),
            None => format!("{}: {e}", reasons::PLACE_READ),
        }),
    }
}

/// What the bucket adds to a linked member, read under `clock`, the one of
/// its subtree: `Ok(None)` when the bucket holds
/// nothing of a session of this workspace, so disk is enough. When this
/// host's copy is confirmed, the bucket's state file isn't read, and each
/// record that equals the listed one comes from disk. `Err` says why the
/// session couldn't be checked, so that it is named unread:
///
/// - a read that failed or passed the deadline;
/// - a marker in the bucket that the session's state moved elsewhere;
/// - no state file, for a session of another workspace: this host's copy
///   may be older than what became of it;
/// - a state file the listing shows and the bucket then doesn't have: the
///   copy here may be older than that file was;
/// - a state file that is another session's, was replaced, or names other
///   taken-over sessions than this host's copy does, or a copy here with no
///   readable header: the copy can't say which records are the session's;
/// - a log that holds an event this host's `log` lacks, and the reverse.
fn beside_local<B: FleetBucket>(
    bucket: &B,
    clock: &Clock,
    member: Linked<'_>,
    own: Option<&crate::engine::types::StateFileHeader>,
    log: &std::path::Path,
) -> Result<Option<Beside>, String> {
    use crate::session::cloud::MIGRATED_MARKER;
    use crate::session::state_log::{compare, LogOrder};
    let Linked {
        prefix,
        name,
        own_workspace,
    } = member;
    let missed = |miss: Miss| miss.reason(reasons::HERE_READ);
    let unchecked = || Err(reasons::HERE_READ.to_string());
    let listed = objects_listed(bucket, clock, prefix, name).map_err(missed)?;
    if listed.is_empty() {
        return if own_workspace { Ok(None) } else { unchecked() };
    }
    let marker = format!("{prefix}/{name}/{MIGRATED_MARKER}");
    if listed.iter().any(|o| o.key == marker) {
        return unchecked();
    }
    let state = format!("{prefix}/{name}/{}", state_file_name(name));
    let state_listed = listed.iter().any(|o| o.key == state);
    let read = if bucket.confirm_here(prefix, name, listed).is_some() {
        None
    } else {
        match state_of(bucket, clock, prefix, name)? {
            Some(read) => {
                let diverged = std::fs::read(log)
                    .is_ok_and(|here| compare(&here, &read.2) == LogOrder::Diverged);
                let (at, read) = followed(bucket, clock, prefix.to_string(), name, read)?;
                // Outside this workspace, two copies that record no id
                // can't be told to be one session's.
                let same = own.is_some_and(|own| {
                    own.session_id == read.0.session_id
                        && (own_workspace || !own.session_id.is_empty())
                        && absorbed_pairs(own) == absorbed_pairs(&read.0)
                });
                if diverged || at != prefix || !same {
                    return unchecked();
                }
                Some(read)
            }
            None if own_workspace && !state_listed => None,
            None => return unchecked(),
        }
    };
    let areas = AREAS.map(str::to_string);
    let objects = objects_within(bucket, clock, prefix, name, &areas).map_err(missed)?;
    Ok(Some((objects, read)))
}

/// The members of the trees walked so far.
#[derive(Default)]
struct Members {
    nodes: Vec<Node>,
    names: BTreeSet<String>,
    /// What the bucket holds of each member, by its name.
    remote: BTreeMap<String, Vec<Entry>>,
    unread: Vec<Unread>,
    odd: Vec<OddAimed>,
}

impl Members {
    /// Take in `tree`, whose first `roots` nodes are where its walk began:
    /// their records are read elsewhere.
    fn take(&mut self, mut tree: Tree, roots: usize) {
        for u in std::mem::take(&mut tree.unread) {
            if !self.unread.contains(&u) {
                self.unread.push(u);
            }
        }
        for node in &tree.nodes[roots..] {
            if self.remote.contains_key(&node.name) {
                continue;
            }
            if let Some(objects) = tree.objects.remove(&node.key()) {
                let part = node.part();
                let own = OwnIds {
                    header: Some(node.session_id.clone().unwrap_or_default()),
                    absorbed: node.absorbed.clone(),
                    imported: tree.imported.remove(&node.key()),
                };
                let read = read_remote(&node.name, objects, own, &node.machine, &part);
                self.unread.extend(read.unread);
                self.odd.extend(
                    read.odd
                        .into_iter()
                        .map(|o| o.at(&node.machine, &node.name, Some(&part))),
                );
                self.remote.insert(node.name.clone(), read.entries);
            }
        }
        for node in tree.nodes {
            if self.names.insert(node.name.clone()) {
                self.nodes.push(node);
            }
        }
    }

    /// Take in `tree`, walked below `roots` linked members. The walk read
    /// nothing at a place a member was read from, so a session it reached
    /// under a member's name is another session, or another copy of that
    /// member. Records are kept by name, so it is named unread instead of
    /// read, unless it's a source an import left behind: `moved_to` says
    /// where a session's import went, and one that leads to the copy koto
    /// reads holds nothing that copy lacks. That needs the marker of the copy
    /// koto reads too: when it leads to one of the others, or can't be read,
    /// they're all named. Only sessions that share a name are asked about.
    fn take_below(
        &mut self,
        mut tree: Tree,
        roots: usize,
        moved_to: impl Fn(&Node) -> Moved + Sync,
    ) {
        let mut shared: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
        for node in &tree.nodes[roots..] {
            shared.entry(&node.name).or_default().push(node);
        }
        shared.retain(|name, copies| copies.len() > 1 || self.names.contains(*name));
        let members = self.nodes.iter();
        let members = members.filter(|n| shared.contains_key(n.name.as_str()));
        let copies = shared.values().flatten().copied();
        let asked: Vec<&Node> = members.chain(copies).collect();
        let moved = super::fan_out(&asked, LEVEL_WORKERS, |node| moved_to(node));
        let moved: BTreeMap<_, _> = asked.iter().map(|n| n.key()).zip(moved).collect();

        let mut left_out: BTreeSet<(String, String)> = BTreeSet::new();
        for (name, copies) in &shared {
            let target = |copy: &Node| match moved.get(&copy.key()) {
                Some(Moved::To(to)) => Some(to),
                _ => None,
            };
            let onward = |copy: &Node| {
                let to = target(copy)?;
                copies.iter().copied().find(|c| to.is(c))
            };
            // The member, or else the first copy that wasn't imported to
            // another one of these.
            let member = self.nodes.iter().find(|n| n.name == *name);
            let live = || copies.iter().copied().find(|c| onward(c).is_none());
            let kept = member.or_else(live).unwrap_or(copies[0]);
            let unclear = matches!(moved.get(&kept.key()), Some(Moved::Unclear));
            let settled = !unclear && onward(kept).is_none();
            for copy in copies {
                if copy.key() == kept.key() {
                    continue;
                }
                left_out.insert(copy.key());
                // An import's copy can have been imported on, so the
                // markers are followed.
                let mut at = Some(*copy);
                let mut imported = false;
                for _ in copies {
                    imported |= at.and_then(target).is_some_and(|to| to.is(kept));
                    at = at.and_then(onward);
                }
                if imported && settled {
                    continue;
                }
                let id = |n: &Node| n.session_id.clone().filter(|id| !id.is_empty());
                let reason = match (id(kept), id(copy)) {
                    (Some(kept), Some(copy)) if kept != copy => reasons::OTHER_SESSION,
                    _ => reasons::ANOTHER_COPY,
                };
                let unread = Unread::new(&copy.machine, copy.part(), reason);
                self.unread.push(unread);
            }
        }
        tree.nodes.retain(|n| !left_out.contains(&n.key()));
        self.take(tree, roots);
    }
}

/// What a session's migration marker says.
enum Moved {
    /// There is none.
    No,
    To(MovedTo),
    /// It can't be read, or it doesn't name a whole target.
    Unclear,
}

/// Where a session's migration marker says an import took it.
struct MovedTo {
    prefix: String,
    name: String,
    session_id: String,
}

impl MovedTo {
    /// Whether `node` is the copy the import made, or a session that
    /// replaced it at its place.
    fn is(&self, node: &Node) -> bool {
        let id = self.session_id.as_str();
        node.prefix == self.prefix
            && node.name == self.name
            && (node.session_id.as_deref() == Some(id)
                || node.absorbed.iter().any(|(_, taken)| taken == id))
    }
}

/// What the marker `koto session import` leaves beside its source says of
/// `node`.
fn moved_to<B: FleetBucket>(bucket: &B, clock: &Clock, node: &Node) -> Moved {
    use crate::session::cloud::{marker_target_str, MIGRATED_MARKER};
    use crate::session::remote_feed::MAX_MARKER_BYTES;
    let key = format!("{}/{}/{MIGRATED_MARKER}", node.prefix, node.name);
    let marker = match get(bucket, clock, &key, MAX_MARKER_BYTES) {
        Ok(Some(marker)) => marker,
        Ok(None) => return Moved::No,
        Err(_) => return Moved::Unclear,
    };
    let target = |field| marker_target_str(&marker, field).filter(|v| !v.is_empty());
    match (target("prefix"), target("session"), target("session_id")) {
        (Some(prefix), Some(name), Some(session_id)) => Moved::To(MovedTo {
            prefix,
            name,
            session_id,
        }),
        _ => Moved::Unclear,
    }
}

/// [`open_fleet`] over several positions at once: one tree holding
/// each position and everything below it, and one read of the store, so a
/// question reached from two positions is listed once and the store is
/// read once whatever the count. `covered` lists `positions`.
fn open_positions_with(
    backend: &Backend,
    person: &str,
    positions: &[String],
    deadlines: Deadlines,
) -> Combined {
    let this_machine = shown(&crate::session::version::machine_name());
    let clock = Clock::start(deadlines);
    // The aimed records koto read and doesn't understand, wherever they
    // were found; each one at a listed question names its branch unread.
    let mut odd: Vec<OddAimed> = Vec::new();
    let local_list = read::local_sessions(backend);
    let local_names: BTreeSet<String> = local_list.iter().cloned().collect();
    // The anchors a superseding run took over: they widen the position's
    // lane and say where each listed question stands now (koto#1006).
    // The same listing gives the names standing for each such anchor, for
    // the writer rules (koto#1007), so judging them lists the store no more.
    let (taken, takeovers) = {
        let local = match backend {
            Backend::Local(l) => l,
            Backend::Cloud(c) => c.local(),
        };
        chain::takeovers(local, &local_list)
    };
    // The store's parent links, read once for every position.
    let children = crate::session::origin::Children::read(local_store(backend), &local_list);
    let mut position_entries: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let (tree, remote) = match backend {
        Backend::Cloud(cloud) => {
            let opts = Walk {
                deadlines,
                areas: AREAS.iter().map(|a| a.to_string()).collect(),
            };
            // Each position's tree is walked, and its own bucket objects
            // read, while the others are: none needs another, and against a
            // distant bucket each costs round trips the others would wait
            // on (koto#954). Its place comes first, since both need it.
            let names = &local_names;
            let this = &this_machine;
            let bucket = &LocalFirst::new(cloud, this);
            let opts = &opts;
            let clock = &clock;
            let read_position = |p: &String| {
                // Nothing of the position is read from the bucket without
                // its place, so the lookup may take as long as koto waits
                // for any place.
                let prefix = match place_within(cloud, clock, p, Duration::MAX) {
                    Ok((prefix, _)) => prefix,
                    // Named without a prefix and read from this host's store
                    // alone, as a linked session whose place isn't known.
                    // It isn't walked: each request would go under a prefix
                    // that may not be its own. The failed lookup is kept, so
                    // reading its header asks the bucket for nothing either.
                    Err(reason) => {
                        let tree = Tree {
                            nodes: vec![position_node(backend, p, &cloud.home(p), this)],
                            unread: vec![Unread::new(this, p.as_str(), reason)],
                            ..Tree::default()
                        };
                        return PositionRead { own: None, tree };
                    }
                };
                std::thread::scope(|scope| {
                    let own = names.contains(p).then(|| {
                        let part = format!("{prefix}/{p}");
                        scope.spawn(move || {
                            let objects = cloud
                                .decision_objects_whole(p)
                                .map_err(|e| format!("{e:#}"));
                            let read = read_merged(backend, p, objects, this, &part);
                            (part, read)
                        })
                    });
                    let root = position_node(backend, p, &prefix, this);
                    let roots = vec![(root, clock.clone())];
                    let tree = walk_from(bucket, roots, BTreeSet::new(), opts, clock);
                    let own =
                        own.map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)));
                    PositionRead { own, tree }
                })
            };
            let reads: Vec<PositionRead> = std::thread::scope(|scope| {
                let read_position = &read_position;
                let handles: Vec<_> = positions
                    .iter()
                    .map(|p| scope.spawn(move || read_position(p)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                    .collect()
            });
            let mut members = Members::default();
            let mut trees = Vec::new();
            for (name, position) in positions.iter().zip(reads) {
                if let Some((part, read)) = position.own {
                    members.unread.extend(read.unread);
                    odd.extend(read.odd.into_iter().map(|o| o.at(this, name, Some(&part))));
                    position_entries.insert(name.clone(), read.entries);
                }
                trees.push(position.tree);
            }
            for tree in trees {
                members.take(tree, 1);
            }
            // The sessions below each position in this host's store (the
            // runs its anchors hold, the sessions initialized with a
            // dispatcher) are members, as they are under the local backend.
            let mut linked: Vec<String> = Vec::new();
            for p in positions {
                for name in local_below_in(backend, &children, &taken, p) {
                    if members.names.insert(name.clone()) {
                        linked.push(name);
                    }
                }
            }
            // Each is looked up and checked against the bucket, inside the
            // listing's deadline, its header included: none is pulled. One
            // that isn't is named unread, and what this host holds of it is
            // still read. One the walk already named unread on this machine
            // isn't asked for again.
            let named: BTreeSet<String> = members
                .unread
                .iter()
                .filter(|u| u.machine == this_machine)
                .map(|u| u.part.clone())
                .collect();
            let check = |name: &str, place: &Result<(String, bool), String>, clock: &Clock| {
                let (prefix, own_workspace) = match place {
                    Ok((prefix, own)) => (prefix.as_str(), *own),
                    Err(reason) => return Err(reason.clone()),
                };
                if named.contains(&format!("{prefix}/{name}")) {
                    return Ok(None);
                }
                // The listing can't show this one: a command naming the
                // session would refuse the copy here, so it can't stand in
                // for the session either.
                if cloud.local_guard(name).is_err() {
                    return Err(reasons::HERE_READ.to_string());
                }
                let own = local_store(backend).read_header(name).ok();
                let log = backend.session_dir(name).join(state_file_name(name));
                let member = Linked {
                    prefix,
                    name,
                    own_workspace,
                };
                beside_local(bucket, clock, member, own.as_ref(), &log)
            };
            let checks = super::fan_out(&linked, LEVEL_WORKERS, |name| {
                let clock = clock.clone().in_subtree();
                let place = place_within(cloud, &clock, name, clock.deadlines.request);
                let beside = check(name, &place, &clock);
                Checked {
                    place,
                    beside,
                    clock,
                }
            });
            // The linked members the bucket holds: the walk goes on below
            // them. A part named unread stands for what is below it too.
            let mut below: Vec<(Node, Clock)> = Vec::new();
            for (name, checked) in linked.into_iter().zip(checks) {
                // One whose place isn't known is named without a prefix, and
                // read as this folder's own.
                let (prefix, part) = match checked.place {
                    Ok((prefix, _)) => {
                        let part = format!("{prefix}/{name}");
                        (prefix, part)
                    }
                    Err(_) => (cloud.home(&name), name.clone()),
                };
                let mut node = local_node(backend, &name, &prefix);
                match checked.beside {
                    Ok(None) => {}
                    Ok(Some((objects, there))) => {
                        if let Some((header, events, _)) = there {
                            node.kind = header.session_kind();
                            node.cancelled |= cancelled(&events);
                            node.machine = logged_machine(&events);
                        }
                        let read = read_merged(backend, &name, Ok(objects), this, &part);
                        members.unread.extend(read.unread);
                        odd.extend(read.odd.into_iter().map(|o| o.at(this, &name, Some(&part))));
                        position_entries.insert(name, read.entries);
                        below.push((node.clone(), checked.clock));
                    }
                    Err(reason) => members.unread.push(Unread::new(this, part, reason)),
                }
                members.nodes.push(node);
            }
            if !below.is_empty() {
                let places = |n: &Node| [n.key(), (n.linked_at.clone(), n.name.clone())];
                let reached = members.nodes.iter().flat_map(places).collect();
                let roots = below.len();
                let tree = walk_from(bucket, below, reached, opts, clock);
                members.take_below(tree, roots, |node| moved_to(bucket, clock, node));
            }
            odd.append(&mut members.odd);
            (
                Tree {
                    nodes: members.nodes,
                    unread: members.unread,
                    ..Tree::default()
                },
                members.remote,
            )
        }
        Backend::Local(_) => {
            let mut nodes = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for p in positions {
                let below = local_below_in(backend, &children, &taken, p);
                if seen.insert(p.clone()) {
                    nodes.push(position_node(backend, p, "", &this_machine));
                }
                for name in below {
                    if seen.insert(name.clone()) {
                        nodes.push(position_node(backend, &name, "", &this_machine));
                    }
                }
            }
            (
                Tree {
                    nodes,
                    ..Tree::default()
                },
                BTreeMap::new(),
            )
        }
    };

    // This host's store, local copies only, with the walk's reads over
    // it: an answer recorded here is found wherever it was given.
    // Each session's files are read on their own, so the reads are spread
    // over the host's cores: a store of a thousand sessions is otherwise
    // read one file after another.
    let mut cutoffs = BTreeMap::new();
    let mut sessions: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let pending: Vec<String> = local_names.into_iter().collect();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, LOCAL_READERS);
    let chunk = pending.len().div_ceil(workers).max(1);
    let part_here = |name: &str| part_here(backend, name);
    // The members of the tree whose records are read from this host's store
    // alone. A session here that only shares a member's name isn't one.
    let in_store: BTreeSet<&str> = tree
        .nodes
        .iter()
        .filter(|n| local_list.binary_search(&n.name).is_ok())
        .filter(|n| !remote.contains_key(&n.name) && !position_entries.contains_key(&n.name))
        .filter(|n| {
            n.session_id.is_none() || n.session_id == read::local_session_id(backend, &n.name)
        })
        .map(|n| n.name.as_str())
        .collect();
    let read_one = |s: &String| {
        let cutoff = match marker::read(&backend.session_dir(s).join("ctx")) {
            Ok(Some(m)) => Some(m.decisions_through),
            _ => None,
        };
        let read = if in_store.contains(s.as_str()) {
            let mut listing = store::list_with(backend, s, false);
            read::leave_out(backend, s, &mut listing);
            let part = part_here(s);
            read_session(
                listing,
                &[],
                &this_machine,
                || part.clone(),
                |l| read::read_listed(backend, s, l, false),
            )
        } else {
            SessionRead {
                entries: read::read_session_with(backend, s, false),
                ..SessionRead::default()
            }
        };
        (cutoff, read)
    };
    let read_all: Vec<Vec<(Option<_>, SessionRead)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = pending
            .chunks(chunk)
            .map(|part| {
                let read_one = &read_one;
                let position_entries = &position_entries;
                scope.spawn(move || {
                    part.iter()
                        .map(|s| {
                            if position_entries.contains_key(s) {
                                // Each position is read with its bucket
                                // objects too, alongside the walk above.
                                let cutoff = marker::read(&backend.session_dir(s).join("ctx"))
                                    .ok()
                                    .flatten()
                                    .map(|m| m.decisions_through);
                                (cutoff, SessionRead::default())
                            } else {
                                read_one(s)
                            }
                        })
                        .collect()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .collect()
    });
    let mut unread = tree.unread;
    // A member here whose header can't be read doesn't say which records
    // are its own, or what it took over.
    for n in &tree.nodes {
        if n.session_id.is_none() && local_list.binary_search(&n.name).is_ok() {
            unread.push(Unread::new(
                &this_machine,
                part_here(&n.name),
                reasons::HEADER_READ,
            ));
        }
    }
    // The sessions whose every record in this host's store is judged here.
    let mut judged: BTreeSet<String> = position_entries.keys().cloned().collect();
    judged.extend(in_store.iter().map(|s| s.to_string()));
    for (s, (cutoff, read)) in pending.into_iter().zip(read_all.into_iter().flatten()) {
        if let Some(c) = cutoff {
            cutoffs.insert(read::fence_key(backend, &s), c);
        }
        // Finding a session's part can take a request to the bucket, so only
        // one with something to name is asked for.
        let part = (!read.odd.is_empty()).then(|| part_here(&s));
        unread.extend(read.unread);
        odd.extend(
            read.odd
                .into_iter()
                .map(|o| o.at(&this_machine, &s, part.as_deref())),
        );
        let entries = position_entries.remove(&s).unwrap_or(read.entries);
        sessions.insert(s, entries);
    }
    sessions.extend(remote);

    let members: BTreeMap<&str, &Node> = tree.nodes.iter().map(|n| (n.name.as_str(), n)).collect();
    let want = Recipient::Person(person.to_string());
    let mut index = Index::from_sessions_cut(sessions.clone(), cutoffs.clone());
    // The writer rules find each raiser where the walk's pointer to it
    // led, on whichever machine that is.
    let placed = questions::Placed {
        backend,
        near: tree
            .nodes
            .iter()
            .map(|n| super::route::Place::new(n.prefix.clone(), n.name.clone()))
            .collect(),
    };
    let starts = tree
        .nodes
        .iter()
        .map(|n| (n.name.as_str(), n.linked_at.as_str()))
        .collect();
    let placed = Timed::new(placed, starts, clock.lookups_end);
    let runs = Runs::with_takeovers(&placed, takeovers);

    // The records aimed at each candidate question, wherever the bucket's
    // index says they are held, so an answer given outside the tree and
    // off this host still closes its question.
    let mut ungated_unread = Vec::new();
    if let Backend::Cloud(cloud) = backend {
        let found = candidates(&index, &runs, &members, &want);
        let targets: BTreeSet<String> = found.iter().map(|c| c.body.session.id.clone()).collect();
        let whole = LocalFirst::new(cloud, &this_machine);
        let mut added = false;
        // Each target's records are read at once (koto#954); what they
        // find is taken in the targets' order.
        let targets: Vec<String> = targets.into_iter().collect();
        let reads = super::fan_out(&targets, LEVEL_WORKERS, |target| {
            let holders = || cloud.aimed_holders_whole(target);
            aimed_elsewhere(&whole, holders, target, &sessions, &clock)
        });
        for (target, read) in targets.into_iter().zip(reads) {
            match read {
                Ok((found, unreadable, missed)) => {
                    odd.extend(unreadable);
                    unread.extend(missed);
                    for (name, entries) in found {
                        sessions.entry(name).or_default().extend(entries);
                        added = true;
                    }
                }
                Err(miss) => unread.push(Unread::new(
                    MACHINE_NOT_KNOWN,
                    format!("records aimed at questions of {}", shown(&target)),
                    miss.reason(reasons::ANSWERS_READ),
                )),
            }
        }
        if added {
            index = Index::from_sessions_cut(sessions, cutoffs);
        }
    }

    let mut open = candidates(&index, &runs, &members, &want);
    open.sort_by(|a, b| questions::order_key(a.body).cmp(&questions::order_key(b.body)));

    // This host's records aimed at a listed question that koto couldn't
    // get, which go straight to `unread`, and those it doesn't understand,
    // which go to `odd`: found through the holders' directories, as the
    // bucket's index finds them elsewhere.
    let local = match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    };
    let base = local.base_dir().to_path_buf();
    let listed: BTreeSet<&str> = open.iter().map(|c| c.body.session.id.as_str()).collect();
    for target in &listed {
        for holder in read::local_aimed_holders(&base, target) {
            if judged.contains(&holder) {
                continue;
            }
            let session = local_list.binary_search(&holder).is_ok();
            let (read, _) = local_aimed(backend, &holder, target, session, &this_machine);
            for u in read.unread {
                if !unread.contains(&u) {
                    unread.push(u);
                }
            }
            odd.extend(
                read.odd
                    .into_iter()
                    .map(|o| o.at(&this_machine, &holder, None)),
            );
        }
    }
    // A record is matched to its question by the question's id. One that
    // names no listed question may be what would list a question of the tree,
    // so the gate reads it when its raiser is in the tree, or has another
    // question the gate counts.
    let mut named = BTreeSet::new();
    let raised_here = |id: &str| {
        tree.nodes
            .iter()
            .any(|n| n.session_id.as_deref() == Some(id) || n.absorbed.iter().any(|(_, i)| i == id))
    };
    for o in &odd {
        let of_raiser = || open.iter().filter(|c| c.body.session.id == o.target);
        // One held outside the tree is looked for only for a listed question.
        if o.part.is_none() && of_raiser().next().is_none() {
            continue;
        }
        if !named.insert((o.machine.clone(), o.holder.clone(), o.id.clone())) {
            continue;
        }
        let about = of_raiser().find(|c| o.decision.as_deref() == Some(c.body.id.as_str()));
        let gated = match about {
            Some(c) => !c.beyond,
            None => of_raiser().any(|c| !c.beyond) || raised_here(&o.target),
        };
        let part = match about {
            Some(c) => format!(
                "record {} in {} aimed at question {}",
                o.id,
                o.holder,
                identity(c.body)
            ),
            None => record_part(
                Some(&store::Area::Aimed(o.target.clone())),
                &o.id,
                o.part.as_ref().unwrap_or(&o.holder),
            ),
        };
        let into = if gated {
            &mut unread
        } else {
            &mut ungated_unread
        };
        into.push(Unread::new(
            &o.machine,
            part,
            format!("{}: {}", reasons::AIMED_KIND, o.why),
        ));
    }

    // A listed question raised, or with an entry about it written, by a
    // koto that didn't stamp `written_by`: its writer rules can't be read.
    let unstamped = open
        .iter()
        .filter(|c| !c.beyond)
        .filter(|c| {
            let (sid, id) = (&c.body.session.id, &c.body.id);
            c.body.written_by.is_none()
                || index
                    .answers_of(sid, id)
                    .into_iter()
                    .chain(index.readdresses_of(sid, id))
                    .chain(index.lifecycle_of(sid, id))
                    .any(|e| e.written_by.is_none())
        })
        .map(|c| identity(c.body))
        .collect();

    let beyond = open
        .iter()
        .filter(|c| c.beyond)
        .map(|c| identity(c.body))
        .collect();
    let links = links_both_ways(&index, &open);
    let now = std::time::SystemTime::now();
    // Each raiser once, whatever it raised, and all of them together: a
    // check is a round trip or more to the bucket (koto#1166).
    let raisers: BTreeMap<&str, &Node> = open
        .iter()
        .filter_map(|c| members.get_key_value(c.body.session.name.as_str()))
        .map(|(name, node)| (*name, *node))
        .collect();
    let raisers: Vec<&Node> = raisers.into_values().collect();
    let checks = super::fan_out(&raisers, LEVEL_WORKERS, |n| {
        raiser_ended(backend, n, &clock)
    });
    let mut ended = BTreeSet::new();
    for (node, check) in raisers.into_iter().zip(checks) {
        match check {
            Ok(true) => {
                ended.insert(node.name.as_str());
            }
            Ok(false) => {}
            // The gate doesn't read whether a raiser ended, so this never
            // fails it.
            Err(miss) => ungated_unread.push(Unread::new(
                &node.machine,
                format!("close of {}", node.part()),
                miss.reason(reasons::CLOSED_READ),
            )),
        }
    }
    let items = open
        .iter()
        .map(|c| {
            let name = c.body.session.name.as_str();
            let node = members.get(name).copied();
            let mut v = item(c, node, now, ended.contains(name));
            let (raised_by_now, waiting_on_now) = standing_now(backend, &taken, c);
            v["raised_by_now"] = json!(raised_by_now);
            v["waiting_on_now"] = json!(waiting_on_now);
            v["links"] = json!(links.get(&identity(c.body)).cloned().unwrap_or_default());
            v["unverified_answers"] = unverified_answers(&index, backend, c.body);
            v
        })
        .collect();
    let limits = limits(backend, &index, &runs, &open);
    // Without its raiser's place an entry isn't counted, and a carry that
    // isn't can hide a question from the person it now waits on, so the
    // gate reads these.
    for (raiser, why) in placed.missed.into_inner() {
        let node = members.get(raiser.as_str());
        unread.push(Unread::new(
            node.map_or(MACHINE_NOT_KNOWN, |n| &n.machine),
            format!(
                "place of {}",
                node.map_or_else(|| shown(&raiser), |n| n.part())
            ),
            shown_message(&why),
        ));
    }
    Combined {
        items,
        unread,
        unstamped,
        beyond,
        ungated_unread,
        limits,
        covered: positions.to_vec(),
    }
}

/// [`questions::Placed`] whose lookups stop at `end`, keeping each raiser
/// whose lookup didn't finish, with the reason. A read under way at `end`,
/// a request or a few, is waited for. Each request gets the 3 s every tree
/// read gives one, however long the caller waits: only requests made under
/// the walk's [`Clock`] lengthen. With no `end` a lookup that fails is passed
/// over, as `Placed` does.
struct Timed<'a> {
    placed: questions::Placed<'a>,
    /// Each walked session's name and [`Node::linked_at`].
    starts: BTreeMap<&'a str, &'a str>,
    end: Option<Instant>,
    missed: RefCell<BTreeMap<String, String>>,
}

impl<'a> Timed<'a> {
    fn new(
        placed: questions::Placed<'a>,
        starts: BTreeMap<&'a str, &'a str>,
        end: Option<Instant>,
    ) -> Self {
        Timed {
            placed,
            starts,
            end,
            missed: RefCell::default(),
        }
    }

    /// What `find` makes of `raiser`'s place, or `T::default()` when the
    /// raiser isn't found.
    fn look<T: Default>(
        &self,
        raiser: &str,
        find: impl FnOnce(&Until, &super::route::Place) -> T,
    ) -> T {
        let reads = Until {
            reads: super::route::StoreReads::new(self.placed.backend),
            end: self.end,
            failed: RefCell::default(),
        };
        let found = match self.start(&reads, raiser) {
            Ok(Some(start)) => find(&reads, &start),
            _ => T::default(),
        };
        if let Some(why) = reads.failed.into_inner() {
            self.missed
                .borrow_mut()
                .entry(raiser.to_string())
                .or_insert(why);
        }
        found
    }

    /// Where `raiser` stands: in this host's store when it is there, else
    /// where the walk's pointer to it led, which holds the links up the
    /// tree even after a replace moved the live session. Only a raiser the
    /// walk didn't reach is searched for, since that tries every prefix of
    /// the tree in turn.
    fn start(&self, reads: &Until, raiser: &str) -> Result<Option<super::route::Place>, String> {
        use super::route::TreeReads;
        if let Backend::Cloud(cloud) = self.placed.backend {
            if !cloud.local().exists(raiser) {
                if let Some(prefix) = self.starts.get(raiser) {
                    return Ok(Some(super::route::Place::new(*prefix, raiser)));
                }
            }
        }
        reads.locate(raiser, &self.placed.near)
    }
}

impl questions::QuestionHost for Timed<'_> {
    fn run_predecessors(&self, session: &str) -> Vec<String> {
        self.placed.run_predecessors(session)
    }

    fn takeovers(&self) -> questions::Takeovers {
        self.placed.takeovers()
    }

    fn verified_in(&self, holder: &str, body: &DecisionBody) -> bool {
        self.placed.verified_in(holder, body)
    }

    fn attestation_verified(&self, body: &DecisionBody, question: Option<&DecisionBody>) -> bool {
        self.placed.attestation_verified(body, question)
    }

    fn raiser_tree(&self, raiser: &str) -> Option<questions::RaiserTree> {
        self.look(raiser, |reads, start| questions::tree_at(reads, start))
    }

    fn in_raiser_tree(&self, raiser: &str, name: &str) -> bool {
        self.look(raiser, |reads, start| {
            questions::in_tree_at(reads, start, name)
        })
    }
}

/// Tree reads that fail once `end` has passed. Under an `end`, the first
/// failure of any of them is kept in `failed`, whatever its caller makes
/// of it.
struct Until<'a> {
    reads: super::route::StoreReads<'a>,
    end: Option<Instant>,
    failed: RefCell<Option<String>>,
}

impl<'a> Until<'a> {
    fn ask<T>(
        &self,
        read: impl FnOnce(&super::route::StoreReads<'a>) -> Result<T, String>,
    ) -> Result<T, String> {
        self.in_time()?;
        read(&self.reads).map_err(|e| {
            if self.end.is_none() {
                return e;
            }
            self.keep(format!("looking for it failed: {e}"))
        })
    }

    /// An error once `end` has passed.
    fn in_time(&self) -> Result<(), String> {
        match self.end {
            Some(end) if Instant::now() >= end => {
                Err(self.keep("the read's deadline left no time to look for it".to_string()))
            }
            _ => Ok(()),
        }
    }

    /// `why`, kept in `failed` unless an earlier failure is there.
    fn keep(&self, why: String) -> String {
        self.failed.borrow_mut().get_or_insert_with(|| why.clone());
        why
    }
}

impl super::route::TreeReads for Until<'_> {
    fn read(&self, place: &super::route::Place) -> Result<Option<super::route::Seen>, String> {
        self.ask(|r| r.read(place))
    }

    fn successors(&self, place: &super::route::Place) -> Result<Vec<super::route::Place>, String> {
        self.ask(|r| r.successors(place))
    }

    fn locate(
        &self,
        name: &str,
        near: &[super::route::Place],
    ) -> Result<Option<super::route::Place>, String> {
        // A search makes a request or more for each place of `near`, so the
        // time is looked at before each of them.
        self.ask(|r| r.locate_while(name, near, || self.in_time()))
    }

    fn superseded(&self, place: &super::route::Place) -> Result<Vec<super::route::Place>, String> {
        self.ask(|r| r.superseded(place))
    }

    fn owner_chain(
        &self,
        child: &super::route::Place,
    ) -> Result<Vec<super::owner_chain::Holder>, String> {
        self.ask(|r| r.owner_chain(child))
    }

    fn chain_place(&self, entry: &super::owner_chain::Holder) -> super::route::Place {
        self.reads.chain_place(entry)
    }
}

/// The most successors of one anchor family the family read takes.
pub const MAX_FAMILY: u32 = 64;

/// The most threads the read of this host's store uses at once.
const LOCAL_READERS: usize = 8;

/// The members of `position`'s family in the local store, first anchor
/// first: for an anchor, its family's first anchor and each successor
/// (`<base>-s2`, `<base>-s3`, ...) that is an anchor here, up to the first
/// number with none and at most [`MAX_FAMILY`] of them; for any other
/// session, `position` alone. `position` itself is always a member.
pub fn family_members(backend: &Backend, position: &str) -> Vec<String> {
    use crate::session::anchor;
    if !anchor::is_anchor(backend, position) {
        return vec![position.to_string()];
    }
    let base = anchor::family_base(position).to_string();
    let mut members = Vec::new();
    if base == position || anchor::is_anchor(backend, &base) {
        members.push(base.clone());
    }
    for n in 2..2 + MAX_FAMILY {
        let next = anchor::successor_name(&base, n);
        if !anchor::is_anchor(backend, &next) {
            break;
        }
        members.push(next);
    }
    if !members.iter().any(|m| m == position) {
        members.push(position.to_string());
    }
    members
}

/// [`open_fleet`] over `position`'s whole family ([`family_members`]), in
/// one read: a question reached from two members is listed once, and
/// `covered` lists every member read.
pub fn open_family(
    backend: &Backend,
    person: &str,
    position: &str,
    deadlines: Deadlines,
) -> Combined {
    open_positions_with(
        backend,
        person,
        &family_members(backend, position),
        deadlines,
    )
}

/// The `limits` entries of the combined read: for each run that raised a
/// listed item, the count of its open needs waiting on any person, the
/// count the write path takes before a raise or a pass-up
/// ([`questions::open_to_person`] over the run's session ids), and an entry
/// naming the run's newest session when that count passes
/// [`questions::PERSON_LIMIT`]. Each run once, in the order its first item
/// is listed.
fn limits(backend: &Backend, index: &Index, runs: &Runs, open: &[Candidate]) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for c in open {
        let raiser = &c.body.session;
        let run = questions::run_ids(backend, &raiser.name, &raiser.id);
        if !seen.insert(run.root.clone()) {
            continue;
        }
        let ids: BTreeSet<String> = run.ids.into_iter().collect();
        let count = questions::open_to_person(index, runs, &ids, None);
        if count > questions::PERSON_LIMIT {
            let newest = super::chain::run_successors(backend, &raiser.name)
                .pop()
                .unwrap_or_else(|| raiser.name.clone());
            out.push(json!({
                "session": newest,
                "open": count,
                "limit": questions::PERSON_LIMIT,
            }));
        }
    }
    out
}

/// The person answers to `question` that don't read as the person's on
/// this machine, each with its attestation reading: why the question is
/// still listed although someone answered it.
fn unverified_answers(index: &Index, backend: &Backend, question: &DecisionBody) -> Value {
    let mut out = Vec::new();
    for a in index.answers_of(&question.session.id, &question.id) {
        let program = questions::is_program_answer(a);
        if (a.prompt.is_none() && !program) || a.outcome != "answered" {
            continue;
        }
        let held = if program {
            questions::counts_as_person(index, backend, a)
        } else {
            index
                .holders(a)
                .iter()
                .any(|h| super::attest::person_verified(index, backend, h, a))
        };
        if held {
            continue;
        }
        let mut v = json!({
            "session": a.session.name,
            "id": a.id,
        });
        if program {
            super::attest::add_settled(&mut v, index, backend, a);
        } else {
            v["attestation"] =
                super::attest::reading_json(a, &super::attest::verdict(backend, a, Some(question)));
        }
        out.push(v);
    }
    Value::Array(out)
}

/// An aimed record this koto read and doesn't understand: where it is held
/// and why.
struct OddAimed {
    machine: String,
    holder: String,
    /// The holder as an unread part names it, when it is a session of the
    /// tree: every record of one that can't be read is named.
    part: Option<String>,
    target: String,
    decision: Option<String>,
    id: String,
    why: String,
}

/// An aimed record this koto read and doesn't understand, in the session
/// [`read_session`] read.
struct Odd {
    target: String,
    /// The question of `target` it says it is about, when that can be read.
    decision: Option<String>,
    id: String,
    why: String,
}

impl Odd {
    fn at(self, machine: &str, holder: &str, part: Option<&str>) -> OddAimed {
        OddAimed {
            machine: machine.to_string(),
            holder: holder.to_string(),
            part: part.map(str::to_string),
            target: self.target,
            decision: self.decision,
            id: self.id,
            why: self.why,
        }
    }
}

/// What a session's areas gave: its entries, every part of them that
/// couldn't be read, and the aimed records this koto doesn't understand.
#[derive(Default)]
struct SessionRead {
    entries: Vec<Entry>,
    unread: Vec<Unread>,
    odd: Vec<Odd>,
}

/// Read `listing`, of a session on `machine`, with `read`, and name what
/// couldn't be read by the place `part` gives, asked for only then: the
/// session whole when its areas couldn't be
/// listed, each of `strays` ([`take_strays`]), and each record that is
/// missing its bytes or fails a check a read makes. What could be read still
/// counts. A replaced session's areas aren't damaged: its decisions are its
/// successor's now, so nothing of it is unread.
fn read_session(
    mut listing: store::Listing,
    strays: &[String],
    machine: &str,
    part: impl Fn() -> String,
    read: impl FnOnce(store::Listing) -> Vec<Entry>,
) -> SessionRead {
    let mut out = SessionRead::default();
    if let Some(problem) = listing.problem.take() {
        if problem.starts_with(koto_session_reader::decisions::REPLACED_DETAIL_PREFIX) {
            listing.problem = Some(problem);
            out.entries = read(listing);
            return out;
        }
        out.unread
            .push(Unread::new(machine, part(), shown_message(&problem)));
    }
    for key in strays {
        out.unread.push(Unread::new(
            machine,
            format!("entry {} of {}", shown(key), part()),
            reasons::ENTRY_READ,
        ));
    }
    // Where each record sits, since an entry a read gives back names only
    // its id, and the aimed ones koto doesn't understand.
    let mut areas: BTreeMap<String, Vec<store::Area>> = BTreeMap::new();
    let mut odd_ids = BTreeSet::new();
    for f in &listing.found {
        let Some(bytes) = &f.bytes else { continue };
        if !super::is_decision_id(&f.name) {
            let why = bytes.as_ref().err().map(String::as_str);
            out.unread.push(Unread::new(
                machine,
                record_part(Some(&f.area), &f.name, &part()),
                shown_message(why.unwrap_or(reasons::RECORD_NAME)),
            ));
            continue;
        }
        areas
            .entry(f.name.clone())
            .or_default()
            .push(f.area.clone());
        if let (store::Area::Aimed(target), Ok(bytes)) = (&f.area, bytes) {
            if let Some(why) = misunderstood(bytes) {
                odd_ids.insert(f.name.clone());
                out.odd.push(Odd {
                    target: target.clone(),
                    decision: question_named(bytes, target),
                    id: f.name.clone(),
                    why,
                });
            }
        }
    }
    out.entries = read(listing);
    for e in &out.entries {
        let Entry::Unreadable {
            id: Some(id),
            reason,
            ..
        } = e
        else {
            continue;
        };
        // Two sessions' copied records can share an id, and the entry
        // doesn't say which it is.
        let area = match areas.get(id).map(Vec::as_slice) {
            Some([_]) if odd_ids.contains(id) => continue,
            Some([area]) => Some(area),
            _ => None,
        };
        let u = Unread::new(
            machine,
            record_part(area, id, &part()),
            check_message(reason),
        );
        if !out.unread.contains(&u) {
            out.unread.push(u);
        }
    }
    out
}

/// [`read_session`] of session `name`, read from the bucket alone: `objects`,
/// checked against the ids it holds as its `own`.
fn read_remote(
    name: &str,
    mut objects: Vec<RemoteObject>,
    own: OwnIds,
    machine: &str,
    part: &str,
) -> SessionRead {
    let strays = take_strays(&mut objects);
    let mut listing = store::Listing::default();
    store::merge_remote(&mut listing, objects);
    read_session(
        listing,
        &strays,
        machine,
        || part.to_string(),
        |l| read_listed_owned(name, l, || own),
    )
}

/// Take the entries koto can't read by their key out of `objects`, so the
/// rest of the session still reads; their keys. None for a replaced session.
fn take_strays(objects: &mut Vec<RemoteObject>) -> Vec<String> {
    let mut strays = Vec::new();
    let mut replaced = false;
    objects.retain(|(key, _)| {
        let marker = key == super::REPLACED_MARKER;
        replaced |= marker;
        let kept = marker || store::Area::of_key(key).is_some();
        if !kept {
            strays.push(key.clone());
        }
        kept
    });
    if replaced {
        strays.clear();
    }
    strays
}

/// Why this koto doesn't understand the whole record `bytes`, a kind added
/// by a later koto among them; `None` for one it does, and for bytes that
/// aren't a whole record at all, which are damaged.
fn misunderstood(bytes: &[u8]) -> Option<String> {
    let why = DecisionBody::parse(bytes).err()?;
    let whole = serde_json::from_slice::<serde_json::Map<String, Value>>(bytes).is_ok();
    whole.then(|| check_message(&why))
}

/// The question of session `target` that a record koto doesn't understand
/// says it is about; `None` when it names no question of that session.
fn question_named(bytes: &[u8], target: &str) -> Option<String> {
    let body: Value = serde_json::from_slice(bytes).ok()?;
    let to = &body["target"];
    let id = to["decision"].as_str()?;
    (to["id"] == target && super::is_decision_id(id)).then(|| id.to_string())
}

/// Record `id` of the session `part`, in `area` when it is known, as an
/// unread part names it: it may be a question, or, aimed at one, what brought
/// it to the position. Which question an aimed record is about is in the
/// bytes that couldn't be read, so the raiser's session id stands for it.
fn record_part(area: Option<&store::Area>, id: &str, part: &str) -> String {
    let id = shown(id);
    match area {
        Some(store::Area::Aimed(target)) => {
            let target = shown(target);
            format!("record {id} of {part} aimed at a question of {target}")
        }
        _ => format!("decision {id} of {part}"),
    }
}

/// Why a record failed a check, as an unread part's reason: without what the
/// parser or the check quotes of it, since a record's contents are never
/// printed. One a later koto would also give says so, since upgrading this
/// one then clears it.
fn check_message(why: &str) -> String {
    let end = ["body doesn't parse", "carries an unknown field"]
        .iter()
        .find_map(|check| why.find(check).map(|at| at + check.len()));
    let mut message = shown_message(&why[..end.unwrap_or(why.len())]);
    let newer = [
        "isn't one koto knows",
        "carries an unknown field",
        "body is format version",
    ];
    if newer.iter().any(|check| why.contains(check)) {
        message.push_str("; ");
        message.push_str(reasons::NEWER_KOTO);
    }
    message
}

/// A message that may quote a name from the bucket, as a reason prints it:
/// escaped as [`shown`] escapes a name, but whole and with its quotation
/// marks as they are.
fn shown_message(message: &str) -> String {
    message
        .chars()
        .map(|c| match c {
            '\'' | '"' => c.to_string(),
            c => shown(c.encode_utf8(&mut [0; 4])),
        })
        .collect()
}

/// The identities each listed question links to, and that link to it: a
/// raise's `links_to` read both ways, among the questions `index` holds.
fn links_both_ways(index: &Index, open: &[Candidate]) -> BTreeMap<String, Vec<String>> {
    let listed: BTreeSet<String> = open.iter().map(|c| identity(c.body)).collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for q in questions::decisions(index).filter(|b| questions::is_question(b)) {
        let Some(to) = subject_str(q, "links_to") else {
            continue;
        };
        let from = identity(q);
        if from == to {
            continue;
        }
        if listed.contains(&from) {
            out.entry(from.clone()).or_default().insert(to.to_string());
        }
        if listed.contains(to) {
            out.entry(to.to_string()).or_default().insert(from);
        }
    }
    out.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

/// Where a raise's `links_to` was looked for in the raiser's tree: whether
/// the question was found, and each part of the tree that couldn't be read.
pub struct TreeLookup {
    pub found: bool,
    pub unread: Vec<Unread>,
}

/// Look for the question `<session_id>/<decision_id>` raised in a member of
/// the tree `raiser` (a session in this host's store) is in, on whichever
/// machine sharing the bucket raised it: up the raiser's chain to each root
/// it reaches ([`super::route::chain_up`]), down each root's tree through
/// its pointers ([`walk_with`], reading no decisions), then the decisions of
/// the member whose session id is `session_id` only. Never a listing of the
/// bucket or of this host's store. `Err` when the raiser's chain can't be
/// read.
pub fn question_in_tree(
    cloud: &crate::session::cloud::CloudBackend,
    backend: &Backend,
    raiser: &str,
    session_id: &str,
    decision_id: &str,
) -> Result<TreeLookup, String> {
    use super::route::{self, TreeReads};
    let reads = route::StoreReads::new(backend);
    let start = reads.local_place(raiser);
    let chain = route::chain_up(&reads, &start)?;
    let mut roots = Vec::new();
    for place in &chain {
        if reads
            .read(place)?
            .is_some_and(|seen| seen.parents().is_empty())
        {
            roots.push(place.clone());
        }
    }
    if roots.is_empty() {
        roots.extend(chain.last().cloned());
    }
    let this_machine = shown(&crate::session::version::machine_name());
    let areas: Vec<String> = AREAS.iter().map(|a| a.to_string()).collect();
    let opts = Walk {
        deadlines: DEADLINES,
        areas: Vec::new(),
    };
    let mut unread = Vec::new();
    for root in roots {
        let clock = Clock::start(DEADLINES);
        let local = cloud.home(&root.name) == root.prefix && backend.exists(&root.name);
        let node = if local {
            position_node(backend, &root.name, &root.prefix, &this_machine)
        } else {
            match state_of(cloud, &clock, &root.prefix, &root.name) {
                Ok(Some((header, events, _))) => Node {
                    prefix: root.prefix.clone(),
                    linked_at: root.prefix.clone(),
                    name: root.name.clone(),
                    machine: MACHINE_NOT_KNOWN.to_string(),
                    session_id: Some(header.session_id.clone()),
                    depth: 0,
                    kind: header.session_kind(),
                    cancelled: cancelled(&events),
                    held_by: None,
                    absorbed: absorbed_pairs(&header),
                },
                Ok(None) => continue,
                Err(reason) => {
                    unread.push(Unread::new(
                        MACHINE_NOT_KNOWN,
                        format!("{}/{}", root.prefix, root.name),
                        reason,
                    ));
                    continue;
                }
            }
        };
        let tree = walk_with(cloud, node, &opts);
        unread.extend(tree.unread);
        for n in tree
            .nodes
            .iter()
            .filter(|n| n.session_id.as_deref() == Some(session_id))
        {
            let objects = match objects_at(cloud, &n.prefix, &n.name, &areas) {
                Ok(objects) => objects,
                Err(reason) => {
                    unread.push(Unread::new(&n.machine, n.part(), reason));
                    continue;
                }
            };
            let found = entries_from(backend, &n.name, objects, session_id)
                .iter()
                .any(|e| {
                    matches!(e, Entry::Decision(b)
                        if b.session.id == session_id && b.id == decision_id
                            && questions::is_question(b))
                });
            if found {
                return Ok(TreeLookup {
                    found: true,
                    unread: Vec::new(),
                });
            }
        }
    }
    Ok(TreeLookup {
        found: false,
        unread,
    })
}

/// The sessions below `position` in this host's store, as `decisions open
/// --at` reads them ([`crate::session::origin::below`]).
///
/// The links are read from the local copies only. Don't pass `backend` to
/// `origin::below` here, though it type-checks: the cloud backend merges
/// each session's bucket listing into every key listing, so a walk over
/// every local session makes one or more bucket requests per session, one
/// after another, so the time grows with the number of local sessions and
/// can use up the listing deadline the reads after it share (koto#889).
///
/// A link this host's copy lacks (written to a local session from another
/// machine and not pulled yet) isn't seen here, and this function drops
/// that session silently. It joins the tree only through the bucket walk
/// (`walk_from`), when a children pointer the walk verifies names it;
/// what the walk's deadlines cut, the walk names in `unread`.
///
/// The runs and anchors the position took over ([`chain::lane`]: a
/// predecessor its run continues, and the anchor that predecessor sat
/// under) are members too, with everything below them, so a lane's
/// successor reads what its predecessor held (koto#1006).
#[cfg(test)]
fn local_below(
    backend: &Backend,
    sessions: &[String],
    taken: &BTreeMap<String, String>,
    position: &str,
) -> BTreeSet<String> {
    let children = crate::session::origin::Children::read(local_store(backend), sessions);
    local_below_in(backend, &children, taken, position)
}

/// The local store under `backend`.
fn local_store(backend: &Backend) -> &crate::session::local::LocalBackend {
    match backend {
        Backend::Local(l) => l,
        Backend::Cloud(c) => c.local(),
    }
}

/// The sessions below `position` in this host's store, from `children`,
/// the store's parent links read once for every position of a read.
fn local_below_in(
    backend: &Backend,
    children: &crate::session::origin::Children,
    taken: &BTreeMap<String, String>,
    position: &str,
) -> BTreeSet<String> {
    let local = local_store(backend);
    let chain::Lane { mut at, below } = chain::lane_in(local, children, taken, position);
    at.remove(position);
    at.extend(below);
    at
}

/// The node for `name` on this host, listed under `machine`: a position, or
/// any session of a store that isn't shared. Its header's id and kind are
/// read from the local copy once the backend has brought it up to date.
fn position_node(backend: &Backend, name: &str, prefix: &str, machine: &str) -> Node {
    let header = backend.read_header(name).ok();
    node_here(backend, header, name, prefix, Some(machine))
}

/// The node for `name`, a session of a shared store that only this host's
/// links lead to, from the local copy as it is, with no request. Its
/// machine is the one its log names.
fn local_node(backend: &Backend, name: &str, prefix: &str) -> Node {
    let header = local_store(backend).read_header(name).ok();
    node_here(backend, header, name, prefix, None)
}

fn node_here(
    backend: &Backend,
    header: Option<crate::engine::types::StateFileHeader>,
    name: &str,
    prefix: &str,
    machine: Option<&str>,
) -> Node {
    let events = backend.read_events_local(name).map(|(_, events)| events);
    let events = events.unwrap_or_default();
    Node {
        prefix: prefix.to_string(),
        linked_at: prefix.to_string(),
        name: name.to_string(),
        machine: machine.map_or_else(|| logged_machine(&events), str::to_string),
        session_id: header.as_ref().map(|h| h.session_id.clone()),
        depth: 0,
        absorbed: header.as_ref().map(absorbed_pairs).unwrap_or_default(),
        kind: header.map(|h| h.session_kind()).unwrap_or_default(),
        cancelled: cancelled(&events),
        held_by: None,
    }
}

/// A question the combined read lists: the question, the recipient it
/// waits on, how it stands ([`questions::standing_kind`]: `open`,
/// `carried` or `settled-on-intent`) and the lifecycle entries its writer
/// rules refused.
struct Candidate<'i> {
    body: &'i DecisionBody,
    waiting_on: Recipient,
    kind: &'static str,
    anomalies: Vec<Value>,
    /// The question waits on a session or anchor outside the tree: it was
    /// passed or carried up past the position's tree. It is listed, since
    /// it was raised in the tree, and left out of the owner gate.
    beyond: bool,
}

/// The questions of `index` raised in a member of the tree, matched by
/// name and session id, that are open or settled on intent and wait on
/// `want` or on any session or anchor: one of the tree (a question routed
/// to the raiser's owner, or passed or carried up to a manager), or one
/// outside it, where a pass-up took it past the position's tree
/// ([`Candidate::beyond`]). A question waiting on another person is left
/// out. Each once.
fn candidates<'i>(
    index: &'i Index,
    runs: &Runs,
    members: &BTreeMap<&str, &Node>,
    want: &Recipient,
) -> Vec<Candidate<'i>> {
    let mut seen = BTreeSet::new();
    questions::decisions(index)
        .filter(|b| {
            members
                .get(b.session.name.as_str())
                .is_some_and(|n| n.session_id.as_deref().is_none_or(|id| id == b.session.id))
        })
        .filter(|b| seen.insert((b.session.id.clone(), b.id.clone())))
        .filter(|b| questions::is_question(b) && index.status(b) == "in-effect")
        .filter_map(|b| {
            let r = questions::resolve(index, runs, b);
            let kind = questions::standing_kind(&r);
            if !matches!(kind, "open" | "carried" | "settled-on-intent") {
                return None;
            }
            let now = r.current()?.clone();
            let beyond = match &now {
                Recipient::Session(n) | Recipient::Anchor(n) => !members.contains_key(n.as_str()),
                _ if &now == want => false,
                _ => return None,
            };
            Some(Candidate {
                body: b,
                waiting_on: now,
                kind,
                anomalies: r.anomalies.iter().map(|a| a.to_json()).collect(),
                beyond,
            })
        })
        .collect()
}

/// What reading one holder's records aimed at a raiser gave.
struct HolderRead {
    /// The ids the session holds as its own.
    own: OwnIds,
    read: SessionRead,
    /// The holder, when what it was imported from couldn't be read.
    missed: Option<Unread>,
}

/// Which part of a holder's read failed.
enum HolderMiss {
    /// Its log couldn't be fetched.
    Log(Miss),
    /// The header in its log doesn't parse.
    Header(Miss),
    /// Its records couldn't be fetched.
    Records(Miss),
}

impl HolderMiss {
    fn miss(self) -> Miss {
        match self {
            HolderMiss::Log(m) | HolderMiss::Header(m) | HolderMiss::Records(m) => m,
        }
    }

    /// The reason an unread part gives, with nothing the log holds in it.
    fn reason(self) -> String {
        match self {
            HolderMiss::Log(m) => m.reason(reasons::HEADER_READ),
            HolderMiss::Header(_) => reasons::HEADER_READ.to_string(),
            HolderMiss::Records(m) => m.reason(reasons::ANSWERS_READ),
        }
    }
}

/// The records aimed at `target` (a raiser's session id) that the session
/// at `<prefix>/<holder>` holds in the bucket; `None` when the bucket holds
/// no log of it.
fn read_holder<B: FleetBucket>(
    cloud: &B,
    clock: &Clock,
    target: &str,
    (prefix, holder): (&str, &str),
) -> Result<Option<HolderRead>, HolderMiss> {
    let state = format!("{prefix}/{holder}/{}", state_file_name(holder));
    let Some(head) = get(cloud, clock, &state, 64 * 1024).map_err(HolderMiss::Log)? else {
        return Ok(None);
    };
    let header = crate::engine::persistence::parse_header_bytes(&head).map_err(|e| {
        HolderMiss::Header(Miss::Failed(format!(
            "the header of {prefix}/{holder} can't be read: {e:#}"
        )))
    })?;
    let area = format!("{}/{target}", super::AIMED_AREA);
    let mut objects =
        objects_within(cloud, clock, prefix, holder, &[area]).map_err(HolderMiss::Records)?;
    let part = format!("{prefix}/{holder}");
    let absorbed = absorbed_pairs(&header);
    let own = (header.session_id.as_str(), absorbed.as_slice());
    // The other holders' records are read whatever this one's import says.
    let mut missed = None;
    let imported =
        imported_id(cloud, clock, (prefix, holder), &mut objects, own).unwrap_or_else(|miss| {
            missed = Some(Unread::new(
                MACHINE_NOT_KNOWN,
                part.as_str(),
                miss.reason(reasons::IMPORT_READ),
            ));
            None
        });
    let own = OwnIds {
        header: Some(header.session_id),
        absorbed,
        imported,
    };
    let read = read_remote(holder, objects, own.clone(), MACHINE_NOT_KNOWN, &part);
    Ok(Some(HolderRead { own, read, missed }))
}

/// The aimed records at `target` (a raiser's session id) the bucket's
/// index names `holders` for, read from each holder that `held` doesn't
/// already hold, by holder name, with the records among them this koto
/// doesn't understand and those that couldn't be read.
#[allow(clippy::type_complexity)]
fn aimed_elsewhere<B: FleetBucket>(
    cloud: &B,
    holders: impl FnOnce() -> anyhow::Result<BTreeSet<(String, String)>>,
    target: &str,
    held: &BTreeMap<String, Vec<Entry>>,
    clock: &Clock,
) -> Result<(Vec<(String, Vec<Entry>)>, Vec<OddAimed>, Vec<Unread>), Miss> {
    if let Some(cut) = clock.cut() {
        return Err(Miss::Cut(clock.reason(cut)));
    }
    let holders = holders().map_err(|e| Miss::Failed(format!("{e:#}")))?;
    let mut out = Vec::new();
    let mut odd = Vec::new();
    let mut missed = Vec::new();
    for (prefix, holder) in holders {
        if held.contains_key(&holder) || !fleet::is_session_name(&holder) {
            continue;
        }
        let Some(found) =
            read_holder(cloud, clock, target, (&prefix, &holder)).map_err(HolderMiss::miss)?
        else {
            continue;
        };
        let part = format!("{prefix}/{holder}");
        missed.extend(found.missed);
        missed.extend(found.read.unread);
        odd.extend(
            found
                .read
                .odd
                .into_iter()
                .map(|o| o.at(MACHINE_NOT_KNOWN, &part, None)),
        );
        out.push((holder, found.read.entries));
    }
    Ok((out, odd, missed))
}

// ---------------------------------------------------------------------
// One question's history
// ---------------------------------------------------------------------

/// Add `u` to `unread` unless it is there already.
pub(super) fn note(unread: &mut Vec<Unread>, u: Unread) {
    if !unread.contains(&u) {
        unread.push(u);
    }
}

/// The part that says the index of aimed records isn't marked complete. No
/// other entry has it, so a reader can tell this one from a failed read
/// without its reason; it names no session, so a read has it once.
pub const MARK_PART: &str = "completion mark of the index of aimed records";

/// The part that stands for every record aimed at the questions of the
/// raiser whose session id is `target`.
fn aimed_part(target: &str) -> String {
    format!("records aimed at questions of {}", shown(target))
}

/// The records aimed at raiser `target`'s questions, named because the
/// store is local here and the bucket wasn't asked for them.
pub(super) fn not_asked(target: &str) -> Unread {
    Unread::new(MACHINE_NOT_KNOWN, aimed_part(target), reasons::NOT_ASKED)
}

/// `odd`, held by the session `holder` names, as a history of `questions`
/// names it: by its question when that is one of them, else by its raiser.
fn odd_unread(odd: Odd, machine: &str, holder: &str, questions: &[(String, String)]) -> Unread {
    let about = questions
        .iter()
        .find(|(sid, id)| *sid == odd.target && odd.decision.as_ref() == Some(id));
    let part = match about {
        Some((sid, id)) => format!("record {} in {holder} aimed at question {sid}/{id}", odd.id),
        None => record_part(Some(&store::Area::Aimed(odd.target)), &odd.id, holder),
    };
    Unread::new(
        machine,
        part,
        format!("{}: {}", reasons::AIMED_KIND, odd.why),
    )
}

/// What the bucket holds aimed at a question, for its history.
#[derive(Debug, Default)]
pub struct Beyond {
    /// The records this host's store lacks, by holder name.
    pub found: Vec<(String, Vec<Entry>)>,
    /// What the read looked for and couldn't get.
    pub unread: Vec<Unread>,
}

/// The holders of records aimed at `target` and the ids of those records,
/// as one listing of the bucket's index names them, and whether it names
/// anything in a form koto can't read.
#[allow(clippy::type_complexity)]
fn aimed_pointers<B: FleetBucket>(
    cloud: &B,
    clock: &Clock,
    target: &str,
) -> Result<(BTreeMap<(String, String), BTreeSet<String>>, bool), Miss> {
    let root = format!("{}{target}/", crate::session::cloud::AIMED_INDEX_ROOT);
    let listed = list(cloud, clock, &root)?;
    if listed.len() > crate::decisions::MAX_AREA_ENTRIES {
        return Err(Miss::Failed(
            "the index holds too many pointers".to_string(),
        ));
    }
    let mut holders: BTreeMap<_, BTreeSet<String>> = BTreeMap::new();
    let mut malformed = false;
    for obj in &listed {
        let rest = obj.key.strip_prefix(&root).unwrap_or_default();
        match rest.rsplit_once('/') {
            Some((at, id)) if super::is_decision_id(id) => match fleet::parse_pointer_key(at) {
                Ok(holder) => {
                    holders.entry(holder).or_default().insert(id.to_string());
                }
                Err(_) => malformed = true,
            },
            _ => malformed = true,
        }
    }
    Ok((holders, malformed))
}

/// Whether two sessions' ids say they are one session: the same id, or one
/// that took over or was imported from the other. `None` when either has no
/// id to tell by.
fn one_session(a: &OwnIds, b: &OwnIds) -> Option<bool> {
    let id = |own: &OwnIds| own.header.clone().filter(|id| !id.is_empty());
    let (x, y) = (id(a)?, id(b)?);
    let has = |own: &OwnIds, id: &str| {
        own.imported.as_deref() == Some(id) || own.absorbed.iter().any(|(_, i)| i == id)
    };
    Some(x == y || has(a, &y) || has(b, &x))
}

/// What the bucket gave for one holder the index names.
enum Asked {
    /// Nothing this host lacks: every record the index names there is held
    /// here unchanged, or was never finished.
    Same,
    /// It was read whole.
    Read(HolderRead),
    /// It couldn't be, or it is no session.
    Unread(Unread),
}

/// Read the records aimed at `target` that `<prefix>/<holder>` holds. One
/// this host has a copy of (`here`) is first compared record by record with
/// `known`, every intact aimed record of this host's by its session id and
/// own id, and read whole only when that finds a difference.
fn ask_holder<B: FleetBucket>(
    cloud: &B,
    clock: &Clock,
    target: &str,
    ((prefix, holder), ids): (&(String, String), &BTreeSet<String>),
    here: bool,
    known: &BTreeMap<(&str, &str), &DecisionBody>,
) -> Asked {
    use super::body::MAX_BODY_BYTES;
    let area = format!("{prefix}/{holder}/ctx/{}/{target}/", super::AIMED_AREA);
    let part = format!("{prefix}/{holder}");
    if here {
        let ids: Vec<&String> = ids.iter().collect();
        let same = super::fan_out(&ids, super::OBJECT_WORKERS, |id| {
            match get(cloud, clock, &format!("{area}{id}"), MAX_BODY_BYTES) {
                Ok(Some(bytes)) => DecisionBody::parse(&bytes).is_ok_and(|b| {
                    known
                        .get(&(b.session.id.as_str(), b.id.as_str()))
                        .is_some_and(|k| **k == b)
                }),
                // A record is written after its pointer, so one that isn't
                // there was removed or never finished: koto can't tell which.
                Ok(None) => true,
                Err(_) => false,
            }
        });
        if same.into_iter().all(|s| s) {
            return Asked::Same;
        }
    }
    let unread =
        |reason: String| Asked::Unread(Unread::new(MACHINE_NOT_KNOWN, part.as_str(), reason));
    match read_holder(cloud, clock, target, (prefix, holder)) {
        Ok(Some(read)) => Asked::Read(read),
        // With no log it is no session, and nothing says whose its records
        // are: named only when it does hold some.
        Ok(None) => match list(cloud, clock, &area) {
            Ok(listed) if listed.is_empty() => Asked::Same,
            Ok(_) => unread(reasons::NO_LOG.to_string()),
            Err(miss) => unread(miss.reason(reasons::ANSWERS_READ)),
        },
        Err(miss) => unread(miss.reason()),
    }
}

/// The records aimed at each of `questions` (a raiser's session id and a
/// question's id), wherever the bucket's index of aimed records says they
/// are, that `held`, this host's store, lacks; and every part of that the
/// read couldn't get. Unlike [`aimed_elsewhere`], a holder that can't be
/// read is named and the others still read, and a holder this host has a
/// copy of is read too, since that copy may be older than the bucket's.
///
/// Sessions are told apart by their id: a record is added to the copy held
/// here only when the ids say it is that session. A record the two sides
/// hold differently is named, never chosen between.
pub fn aimed_beyond(
    cloud: &crate::session::cloud::CloudBackend,
    backend: &Backend,
    questions: &[(String, String)],
    held: &BTreeMap<String, Vec<Entry>>,
) -> Beyond {
    let mut out = Beyond::default();
    if questions.is_empty() {
        return out;
    }
    let clock = Clock::start(DEADLINES);
    // The store whose listings count only when they are complete. No session
    // is confirmed in it, so every object is read from the bucket.
    let cloud = &crate::session::cloud::LocalFirst::new(cloud, MACHINE_NOT_KNOWN);
    let marker = crate::session::cloud::AIMED_INDEX_COMPLETE;
    let mark_unread = match list(cloud, &clock, marker) {
        Ok(listed) => {
            if !listed.iter().any(|o| o.key == marker) {
                let u = Unread::new(MACHINE_NOT_KNOWN, MARK_PART, reasons::INDEX_PARTIAL);
                note(&mut out.unread, u);
            }
            None
        }
        Err(miss) => Some(miss.reason(reasons::INDEX_STATE)),
    };
    let targets: BTreeSet<&str> = questions.iter().map(|(sid, _)| sid.as_str()).collect();
    let mut known: BTreeMap<(&str, &str), &DecisionBody> = BTreeMap::new();
    for e in held.values().flatten() {
        if let Entry::Decision(b) = e {
            if (b.target.as_ref()).is_some_and(|t| targets.contains(t.id.as_str())) {
                known.insert((&b.session.id, &b.id), b);
            }
        }
    }
    // The ids of the session read under each name: this host's copy, or the
    // first one the bucket gave.
    let mut named: BTreeMap<String, OwnIds> = BTreeMap::new();
    let mut added: BTreeMap<(String, String), DecisionBody> = BTreeMap::new();
    for target in targets {
        let whole = |reason: String| Unread::new(MACHINE_NOT_KNOWN, aimed_part(target), reason);
        if let Some(reason) = &mark_unread {
            note(&mut out.unread, whole(reason.clone()));
        }
        let (holders, malformed) = match aimed_pointers(cloud, &clock, target) {
            Ok(found) => found,
            Err(miss) => {
                note(&mut out.unread, whole(miss.reason(reasons::ANSWERS_READ)));
                continue;
            }
        };
        if malformed {
            note(&mut out.unread, whole(reasons::INDEX_NAME.to_string()));
        }
        let holders: Vec<_> = holders.into_iter().collect();
        let reads = super::fan_out(&holders, LEVEL_WORKERS, |(at, ids)| {
            let here = held.contains_key(&at.1);
            ask_holder(cloud, &clock, target, (at, ids), here, &known)
        });
        for (((prefix, holder), _), read) in holders.into_iter().zip(reads) {
            let found = match read {
                Asked::Same => continue,
                Asked::Unread(u) => {
                    note(&mut out.unread, u);
                    continue;
                }
                Asked::Read(found) => found,
            };
            let part = format!("{prefix}/{holder}");
            for u in found.missed.into_iter().chain(found.read.unread) {
                note(&mut out.unread, u);
            }
            for o in found.read.odd {
                let u = odd_unread(o, MACHINE_NOT_KNOWN, &part, questions);
                note(&mut out.unread, u);
            }
            let mut lacking = Vec::new();
            for e in found.read.entries {
                let Entry::Decision(b) = &e else { continue };
                let key = (b.session.id.clone(), b.id.clone());
                let here = known.get(&(key.0.as_str(), key.1.as_str())).copied();
                match here.or_else(|| added.get(&key)) {
                    Some(k) if *k == **b => {}
                    Some(_) => {
                        let area = store::Area::Aimed(target.to_string());
                        let record = record_part(Some(&area), &b.id, &part);
                        let u = Unread::new(MACHINE_NOT_KNOWN, record, reasons::COPIES_DIFFER);
                        note(&mut out.unread, u);
                    }
                    None => lacking.push(e),
                }
            }
            if lacking.is_empty() {
                continue;
            }
            if held.contains_key(&holder) && !named.contains_key(&holder) {
                let own = OwnIds {
                    header: read::local_session_id(backend, &holder),
                    absorbed: read::absorbed_pairs(backend, &holder),
                    imported: read::imported_from_id(backend, &holder),
                };
                named.insert(holder.clone(), own);
            }
            match named.get(&holder).map(|own| one_session(own, &found.own)) {
                None | Some(Some(true)) => {}
                Some(Some(false)) => {
                    let u = Unread::new(MACHINE_NOT_KNOWN, part, reasons::OTHER_SESSION);
                    note(&mut out.unread, u);
                    continue;
                }
                // Nothing says whose they are, so each record is named.
                Some(None) => {
                    for e in &lacking {
                        let Entry::Decision(b) = e else { continue };
                        let area = store::Area::Aimed(target.to_string());
                        let record = record_part(Some(&area), &b.id, &part);
                        let u = Unread::new(MACHINE_NOT_KNOWN, record, reasons::SESSION_ID);
                        note(&mut out.unread, u);
                    }
                    continue;
                }
            }
            named.entry(holder.clone()).or_insert(found.own);
            for e in &lacking {
                if let Entry::Decision(b) = e {
                    added.insert((b.session.id.clone(), b.id.clone()), (**b).clone());
                }
            }
            out.found.push((holder, lacking));
        }
    }
    out
}

/// The records on this machine aimed at the raisers of `questions` that
/// can't be read, and the sessions here whose such records can't be listed,
/// named as [`open_fleet`] names them. A directory with no log is no session
/// and its records don't count, so one holding any is named whole.
pub fn aimed_here(backend: &Backend, questions: &[(String, String)]) -> Vec<Unread> {
    let machine = shown(&crate::session::version::machine_name());
    let local = local_store(backend);
    let mut out = Vec::new();
    let targets: BTreeSet<&str> = questions.iter().map(|(sid, _)| sid.as_str()).collect();
    for target in targets {
        for (holder, listed) in read::local_aimed_dirs(local.base_dir(), target) {
            let session = chain::session_present(backend, &holder);
            let (read, intact) = local_aimed(backend, &holder, target, session, &machine);
            let whole = if !listed && read.unread.is_empty() {
                Some(reasons::AIMED_LIST)
            } else if !session && intact {
                Some(reasons::NO_LOG_HERE)
            } else {
                None
            };
            if let Some(reason) = whole {
                let u = Unread::new(&machine, part_here(backend, &holder), reason);
                note(&mut out, u);
            }
            // Named for that alone, whatever else is wrong with one.
            let mut twice = BTreeSet::new();
            if session {
                twice = filed_twice(backend, &holder, target);
            }
            let area = store::Area::Aimed(target.to_string());
            let here = part_here(backend, &holder);
            let parts: Vec<String> = twice
                .iter()
                .map(|id| record_part(Some(&area), id, &here))
                .collect();
            for part in &parts {
                let u = Unread::new(&machine, part.as_str(), reasons::TWO_AREAS);
                note(&mut out, u);
            }
            for u in read.unread {
                if !parts.contains(&u.part) {
                    note(&mut out, u);
                }
            }
            for o in read.odd {
                if !twice.contains(&o.id) {
                    note(&mut out, odd_unread(o, &machine, &holder, questions));
                }
            }
        }
        for holder in read::local_copy_holders(backend, local.base_dir(), target) {
            for u in local_copies(backend, &holder, &machine) {
                note(&mut out, u);
            }
        }
    }
    out
}

/// The ids of this host's records of `holder` aimed at `target` that sit in
/// another of its areas too. A read of the whole session refuses them, so
/// the history lists them as unreadable; [`local_aimed`] looks at one area
/// and can't tell. Copied records keep their recorder's ids and don't count.
fn filed_twice(backend: &Backend, holder: &str, target: &str) -> BTreeSet<String> {
    let listing = store::list_local(&local_store(backend).ctx_path(holder));
    if listing.problem.is_some() {
        return BTreeSet::new();
    }
    let mut aimed = BTreeSet::new();
    let mut elsewhere = BTreeSet::new();
    for f in listing.found {
        match &f.area {
            store::Area::Copies(_) => continue,
            store::Area::Aimed(t) if t == target => aimed.insert(f.name),
            _ => elsewhere.insert(f.name),
        };
    }
    aimed.retain(|id| super::is_decision_id(id) && elsewhere.contains(id));
    aimed
}

/// What koto can't read of the copied records this host's session `holder`
/// holds, named as [`read_session`] names them. The history takes answers
/// from these copies, so a damaged one can hide an answer. Which question it
/// is about can't be told.
fn local_copies(backend: &Backend, holder: &str, machine: &str) -> Vec<Unread> {
    let mut listing = store::list_local(&local_store(backend).ctx_path(holder));
    listing
        .found
        .retain(|f| matches!(f.area, store::Area::Copies(_)));
    read_session(
        listing,
        &[],
        machine,
        || part_here(backend, holder),
        |l| read::read_listed(backend, holder, l, false),
    )
    .unread
}

/// This host's records of `holder` aimed at `target`, read as
/// [`read_session`] reads a session, and whether any is intact. A directory
/// with no log is no `session`: its records count for nothing, and only what
/// koto can't read or doesn't understand is named.
fn local_aimed(
    backend: &Backend,
    holder: &str,
    target: &str,
    session: bool,
    machine: &str,
) -> (SessionRead, bool) {
    let mut listing = store::list_local(&local_store(backend).ctx_path(holder));
    if !session {
        listing.problem = None;
    }
    listing
        .found
        .retain(|f| matches!(&f.area, store::Area::Aimed(t) if t == target));
    let intact =
        |f: &store::Found| matches!(&f.bytes, Some(Ok(b)) if DecisionBody::parse(b).is_ok());
    let any = listing.found.iter().any(intact);
    listing.found.retain(|f| session || !intact(f));
    read::leave_out(backend, holder, &mut listing);
    // Under the part the walk names it by, so a record both reads miss is
    // named once.
    let read = read_session(
        listing,
        &[],
        machine,
        || part_here(backend, holder),
        |l| read::read_listed(backend, holder, l, false),
    );
    (read, any)
}

/// This host's session `name`, as an unread part names it.
fn part_here(backend: &Backend, name: &str) -> String {
    match backend {
        Backend::Local(_) => name.to_string(),
        Backend::Cloud(c) => format!("{}/{name}", c.home(name)),
    }
}

/// The sessions a write aimed at a question raised on another machine
/// reads: the raiser, from the bucket at `raiser`'s place; each holder the
/// bucket's index names for records aimed at it, from this host's store
/// when it holds the session and from the bucket otherwise (its aimed
/// area for the raiser only); and the `local` sessions, from this host's
/// store. Never a listing of every session. The raiser's session id comes
/// back with them.
pub fn remote_question_sessions(
    cloud: &crate::session::cloud::CloudBackend,
    backend: &Backend,
    raiser: &super::route::Place,
    local: &[String],
) -> Result<(BTreeMap<String, Vec<Entry>>, String), String> {
    let clock = Clock::start(DEADLINES);
    let miss = |m: Miss| match m {
        Miss::Cut(r) | Miss::Failed(r) => r,
    };
    let header_of = |prefix: &str, name: &str| -> Result<Option<String>, String> {
        let state = format!("{prefix}/{name}/{}", state_file_name(name));
        let Some(head) = get(cloud, &clock, &state, 64 * 1024).map_err(miss)? else {
            return Ok(None);
        };
        crate::engine::persistence::parse_header_bytes(&head)
            .map(|h| Some(h.session_id))
            .map_err(|e| format!("the header of {prefix}/{name} can't be read: {e:#}"))
    };
    let sid = header_of(&raiser.prefix, &raiser.name)?
        .ok_or_else(|| format!("'{}' isn't in the bucket", raiser.name))?;
    let areas: Vec<String> = AREAS.iter().map(|a| a.to_string()).collect();
    let objects =
        objects_within(cloud, &clock, &raiser.prefix, &raiser.name, &areas).map_err(miss)?;
    let mut sessions = BTreeMap::new();
    sessions.insert(
        raiser.name.clone(),
        entries_from(backend, &raiser.name, objects, &sid),
    );
    for s in local {
        if crate::session::SessionBackend::exists(backend, s) {
            sessions.insert(s.clone(), read::read_session_with(backend, s, false));
        }
    }
    let holders = cloud.aimed_holders(&sid).map_err(|e| format!("{e:#}"))?;
    for (prefix, holder) in holders {
        if sessions.contains_key(&holder) || !fleet::is_session_name(&holder) {
            continue;
        }
        if cloud.local().exists(&holder) && cloud.holds_at(&prefix, &holder) {
            sessions.insert(
                holder.clone(),
                read::read_session_with(backend, &holder, false),
            );
            continue;
        }
        let Some(id) = header_of(&prefix, &holder)? else {
            continue;
        };
        let area = format!("{}/{sid}", super::AIMED_AREA);
        let objects = objects_within(cloud, &clock, &prefix, &holder, &[area]).map_err(miss)?;
        sessions.insert(holder.clone(), entries_from(backend, &holder, objects, &id));
    }
    Ok((sessions, sid))
}

/// One item of the combined read.
fn item(
    c: &Candidate,
    node: Option<&Node>,
    now: std::time::SystemTime,
    raiser_ended: bool,
) -> Value {
    let b = c.body;
    let age_seconds = crate::engine::wake::parse_rfc3339_millis(&b.time)
        .and_then(|t| now.duration_since(t).ok())
        .map_or(0, |d| d.as_secs());
    let question = subject_str(b, "text").or_else(|| subject_str(b, "question"));
    let mut item = json!({
        "identity": identity(b),
        "question": question,
        "raised_by": b.session.name,
        "machine": node.map_or_else(|| MACHINE_NOT_KNOWN.to_string(), |n| n.machine.clone()),
        "age_seconds": age_seconds,
        "waiting_on": label(&c.waiting_on),
        "kind": c.kind,
        "raiser_ended": raiser_ended,
        "key": subject_str(b, "key"),
        "links": Value::Array(Vec::new()),
        "anomalies": c.anomalies,
        "need": crate::decisions::questions::need_of(b),
        "recipient": crate::decisions::questions::recipient_of(b).map(|r| r.to_json()),
    });
    // The need's kind and options, added beside the item's own `kind`,
    // which keeps meaning the question's lifecycle state. `need` and
    // `recipient` are the `--at` form's: what the question asks for and
    // the recipient it was raised with.
    crate::decisions::questions::add_need_fields(&mut item, b);
    crate::decisions::questions::add_raised_in(&mut item, b);
    item
}

/// Where `c` stands now that a run may have been superseded (koto#1006):
/// the session now standing for its raiser, and the label of the recipient
/// now standing for the one it waits on.
///
/// The raiser's stand-in is the newest member of its run through confirmed
/// supersede hops ([`chain::run_successors`]), or the raiser itself. A
/// session recipient is read the same way; an anchor recipient that a
/// superseding run took over ([`chain::taken_over`]) reads as that run, as
/// `session:<run>`. Anything else reads as it is. The question still waits
/// on what `waiting_on` names, and its raiser is still `raised_by`: these
/// say only where a reader of the tree finds them now.
fn standing_now(
    backend: &Backend,
    taken: &BTreeMap<String, String>,
    c: &Candidate,
) -> (String, String) {
    let newest = |name: &str| {
        chain::run_successors(backend, name)
            .pop()
            .unwrap_or_else(|| name.to_string())
    };
    let raiser = newest(&c.body.session.name);
    let waiting = match &c.waiting_on {
        Recipient::Session(n) => format!("session:{}", newest(n)),
        Recipient::Anchor(a) => match taken.get(a) {
            Some(run) => format!("session:{run}"),
            None => label(&c.waiting_on),
        },
        other => label(other),
    };
    (raiser, waiting)
}

/// Whether the session `node` names has ended: a workflow that was
/// cancelled, or an anchor whose close session is there on this host for a
/// node a walk starts from (the position, or a session only this host's
/// links lead to), and for every other node whose close marker naming its
/// session id (or close session) is in the bucket beside it. A miss when a
/// read that would settle it didn't answer.
fn raiser_ended(backend: &Backend, node: &Node, clock: &Clock) -> Result<bool, Miss> {
    if node.cancelled {
        return Ok(true);
    }
    if node.kind != SessionKind::Anchor {
        return Ok(false);
    }
    if node.depth == 0 {
        return Ok(crate::session::anchor::close_check(backend, &node.name).is_closed());
    }
    match backend {
        Backend::Cloud(cloud) => closed_in_bucket(cloud, node, clock),
        Backend::Local(_) => Ok(false),
    }
}

/// Whether the bucket holds the close of the anchor `node`: its close
/// marker naming its session id, or its close session's state file. Either
/// settles it, so one that couldn't be read is a miss only when the other
/// doesn't.
///
/// Both are nearly always absent, so each is listed for first: the S3
/// client takes a 404 as a failure and asks again a second later, while a
/// listing that finds nothing is an answer (koto#1166). Not
/// [`super::route::get_if_listed`], whose fixed wait would run past this
/// read's deadlines.
fn closed_in_bucket<B: FleetBucket>(bucket: &B, node: &Node, clock: &Clock) -> Result<bool, Miss> {
    let marker = match &node.session_id {
        Some(id) => close_marked(bucket, node, id, clock),
        None => Ok(false),
    };
    if matches!(marker, Ok(true)) {
        return Ok(true);
    }
    let closed = crate::session::anchor::close_name(&node.name);
    let key = format!("{}/{closed}/{}", node.prefix, state_file_name(&closed));
    Ok(is_listed(bucket, clock, &key)? || marker?)
}

/// Whether the close marker of `node` is in the bucket and names the
/// session `id`.
fn close_marked<B: FleetBucket>(
    bucket: &B,
    node: &Node,
    id: &str,
    clock: &Clock,
) -> Result<bool, Miss> {
    let key = fleet::closed_key(&node.prefix, &node.name);
    if !is_listed(bucket, clock, &key)? {
        return Ok(false);
    }
    let bytes = get(bucket, clock, &key, fleet::MAX_CLOSED_BYTES)?;
    Ok(bytes.is_some_and(|b| fleet::closes_session(&b, id)))
}

/// Whether the object `key` is in the bucket, by a listing.
fn is_listed<B: FleetBucket>(bucket: &B, clock: &Clock, key: &str) -> Result<bool, Miss> {
    Ok(list(bucket, clock, key)?.iter().any(|o| o.key == key))
}

#[cfg(test)]
mod tests;
