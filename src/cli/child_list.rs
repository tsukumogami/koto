//! The list of a batch parent's children, held in the parent's own log
//! (DESIGN-parent-child-list.md).
//!
//! A parent appends a `child_registered` event before it creates each
//! child, carrying the session id it minted for the child, the child's
//! name, its task and the epoch. The scheduler and the `children-complete`
//! gate read a parent's children from those registrations, by name, and
//! accept a session only when its header carries the registered id. A log
//! that holds neither a registration nor the backfill marker keeps the old
//! header scan, so a parent that never ran a batch under this koto loses no
//! child it already has. The scan takes a session only when [`ParentIds`]
//! accepts the parent id its header records, so a parent started under a
//! name an earlier one held doesn't take the earlier one's children.
//!
//! A parent that was running a batch when the list shipped gets its
//! registrations from [`backfill_if_needed`]: one store listing, then a
//! `child_list_begun` marker, after which the parent is never listed again.
//! It registers every child or, when one can't be read, none.

use std::collections::{HashMap, HashSet};

use crate::engine::types::{
    generate_session_id, now_iso8601, ChildListBegun, ChildRegistered, Event, EventPayload,
    StateFileHeader,
};
use crate::session::{CheckedListing, SessionBackend};

/// The `source` a backfill records on its `child_list_begun` marker.
pub const BACKFILL_SOURCE: &str = "backfill";

/// One child the parent registered, as its latest registration for the
/// task in the current epoch states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredChild {
    pub session_id: String,
    pub name: String,
    pub task_name: String,
    pub epoch: u64,
}

/// The seq of each `rewound` event that opened an epoch, in log order.
///
/// Only a rewind out of a state with `materialize_children` opens one
/// (DESIGN-parent-child-list.md, Decision 3). Any other rewind leaves the
/// epoch, its registrations and its collected results current, so a parent
/// that moved on from its batch and is rewound back toward it finds the same
/// children.
///
/// The event says which kind it was. One without `opens_epoch` (an older
/// koto wrote it, or the template couldn't be read) is judged by the log
/// before it, as [`ran_a_batch`] does.
fn epoch_rewinds(events: &[Event]) -> Vec<u64> {
    let mut batching: HashSet<&str> = HashSet::new();
    let mut opened = Vec::new();
    for e in events {
        match &e.payload {
            EventPayload::Rewound {
                from, opens_epoch, ..
            } => {
                if opens_epoch.unwrap_or_else(|| batching.contains(from.as_str())) {
                    opened.push(e.seq);
                }
            }
            payload => batching.extend(batching_state(payload)),
        }
    }
    opened
}

/// The state `payload` shows to be one that materializes children: the one a
/// `scheduler_ran` or a `batch_finalized` was recorded for.
fn batching_state(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::SchedulerRan { state, .. } | EventPayload::BatchFinalized { state, .. } => {
            Some(state)
        }
        _ => None,
    }
}

/// Whether the log shows `state` running a batch. This is how a rewind out
/// of `state` is judged when nothing recorded whether `state` declares
/// `materialize_children`. A batching state that never spawned a child shows
/// nothing here, and has no child to leave in an earlier epoch.
pub fn ran_a_batch(events: &[Event], state: &str) -> bool {
    events
        .iter()
        .any(|e| batching_state(&e.payload) == Some(state))
}

/// The parent's current epoch: the number of rewinds in its log that opened
/// one.
pub fn current_epoch(events: &[Event]) -> u64 {
    epoch_rewinds(events).len() as u64
}

/// The seq of the `rewound` event that opened the current epoch, or `None`
/// in the first one. What the parent's log says about its batch at or before
/// this seq (a `child_completed` with no id, a spawn) belongs
/// to an earlier epoch.
pub fn epoch_start_seq(events: &[Event]) -> Option<u64> {
    epoch_rewinds(events).last().copied()
}

/// True when the parent's children are read from its registrations: the
/// log holds a `child_registered` or a `child_list_begun`.
pub fn uses_child_list(events: &[Event]) -> bool {
    events.iter().any(|e| {
        matches!(
            e.payload,
            EventPayload::ChildRegistered(_) | EventPayload::ChildListBegun(_)
        )
    })
}

/// The children registered for the current epoch, one per task. The latest
/// registration for a task wins (a respawn registers again with its new id,
/// and a retry that rewinds a child in place registers the same id again);
/// the list keeps the order in which each task was first registered.
pub fn registered_children(events: &[Event]) -> Vec<RegisteredChild> {
    registered_children_in(events, current_epoch(events))
}

/// The children registered for `epoch`, one per task, by the same rule as
/// [`registered_children`]. An earlier epoch's registrations stay in the
/// log after a rewind, so `koto workflows --children <parent> --epoch <N>`
/// reads them here.
pub fn registered_children_in(events: &[Event], epoch: u64) -> Vec<RegisteredChild> {
    let mut order: Vec<String> = Vec::new();
    let mut latest: HashMap<String, RegisteredChild> = HashMap::new();
    for e in events {
        let EventPayload::ChildRegistered(r) = &e.payload else {
            continue;
        };
        if r.epoch != epoch {
            continue;
        }
        if !latest.contains_key(&r.task_name) {
            order.push(r.task_name.clone());
        }
        latest.insert(
            r.task_name.clone(),
            RegisteredChild {
                session_id: r.session_id.clone(),
                name: r.name.clone(),
                task_name: r.task_name.clone(),
                epoch: r.epoch,
            },
        );
    }
    order
        .into_iter()
        .filter_map(|task| latest.remove(&task))
        .collect()
}

/// The registered id of each task in the current epoch, or an empty map
/// when the log doesn't use the child list.
pub fn registered_ids(events: &[Event]) -> HashMap<String, String> {
    if !uses_child_list(events) {
        return HashMap::new();
    }
    registered_children(events)
        .into_iter()
        .map(|c| (c.task_name, c.session_id))
        .collect()
}

/// The registered name of each batch task in the current epoch, or an empty
/// map when the log doesn't use the child list.
///
/// A child registered outside a batch ([`unbatched_task`]) runs no task, so
/// it isn't here: callers that map names to tasks never see its pseudo-task,
/// and fall back to the child's name as they did before it was registered.
pub fn registered_names(events: &[Event]) -> HashMap<String, String> {
    if !uses_child_list(events) {
        return HashMap::new();
    }
    registered_children(events)
        .into_iter()
        .filter(|c| !is_unbatched(c))
        .map(|c| (c.task_name, c.name))
        .collect()
}

/// Whether `child` was registered outside a batch, under [`unbatched_task`].
pub fn is_unbatched(child: &RegisteredChild) -> bool {
    child.task_name == unbatched_task(&child.name)
}

/// The batch task each registered name of the current epoch belongs to: the
/// inverse of [`registered_names`].
pub fn task_of_name(events: &[Event]) -> HashMap<String, String> {
    registered_names(events)
        .into_iter()
        .map(|(task, name)| (name, task))
        .collect()
}

/// The name `task`'s child is held under: its registered name, or
/// `<parent>.<task>` for a task with no registration (a log off the child
/// list, or a task not spawned yet).
pub fn name_for(names: &HashMap<String, String>, parent_name: &str, task_name: &str) -> String {
    names
        .get(task_name)
        .cloned()
        .unwrap_or_else(|| format!("{}.{}", parent_name, task_name))
}

/// The task a child created outside a batch (`koto init --parent`,
/// `koto session start --parent`) is registered under: a `.` and the
/// child's name. A batch task name matches `^[A-Za-z0-9_-]+$`, so this can
/// never equal one, and such a child never takes a batch task's slot; the
/// parent still reads it as a child.
pub fn unbatched_task(child_name: &str) -> String {
    format!(".{}", child_name)
}

/// The first free name for `task_name`'s child: `<parent>.<task>`, then
/// `<parent>.<task>-2`, `-3`, and so on (DESIGN-parent-child-list.md,
/// Decision 3). A name is taken when a session holds it or when it is in
/// `taken`, the names other tasks of this epoch registered. The suffix
/// means nothing to the parent, which reads its children by registered
/// name and checks the id, so a task literally named `task-b-2` goes
/// through the same search.
pub fn free_name(
    backend: &dyn SessionBackend,
    parent_name: &str,
    task_name: &str,
    taken: &HashSet<String>,
) -> String {
    let composed = format!("{}.{}", parent_name, task_name);
    let mut n: u64 = 1;
    loop {
        let candidate = if n == 1 {
            composed.clone()
        } else {
            format!("{}-{}", composed, n)
        };
        if !taken.contains(&candidate) && !backend.exists(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// How long [`register_unbatched`] waits for the parent's lock while
/// another holder has it.
const UNBATCHED_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Register a child created outside a batch in its parent's log, before the
/// child exists, and return the id to create it with
/// (DESIGN-parent-child-list.md, Decision 1). The append runs under the
/// parent's state lock. A parent whose log isn't on the child list yet
/// first registers the children it already has, from one listing (see
/// [`backfill_if_needed`] for which ones), so none of them drops out of its
/// list when this registration puts it on it.
///
/// The caller refuses to create the child when this fails.
pub fn register_unbatched(
    backend: &dyn SessionBackend,
    parent_name: &str,
    child_name: &str,
) -> anyhow::Result<String> {
    let started = std::time::Instant::now();
    let _lock = loop {
        match backend.lock_state_file(parent_name) {
            Ok(guard) => break guard,
            Err(crate::session::SessionError::Locked { .. })
                if started.elapsed() < UNBATCHED_LOCK_WAIT =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "the parent's lock couldn't be taken: {}",
                    e
                ))
            }
        }
    };
    let (_, events) = backend.read_events(parent_name)?;
    if !uses_child_list(&events) {
        backfill(backend, parent_name)?;
    }
    let (_, events) = backend.read_events(parent_name)?;
    mint_and_register(
        backend,
        parent_name,
        current_epoch(&events),
        child_name,
        &unbatched_task(child_name),
    )
}

/// False when a `child_completed` record names a child id other than its
/// task's registered one: the record belongs to a child the parent has
/// since replaced. A record without an id, or a task with no registration,
/// is current.
pub fn completion_is_current(
    ids: &HashMap<String, String>,
    task_name: &str,
    session_id: Option<&str>,
) -> bool {
    match (session_id, ids.get(task_name)) {
        (Some(id), Some(registered)) => id == registered,
        _ => true,
    }
}

/// Which `child_completed` records belong to the parent's current epoch.
///
/// On the child list a record that names a child id counts only when that
/// id is its task's registration in the current epoch, so a record for an
/// earlier epoch's child never counts, whenever it was appended (a rewind
/// moves no child, and an old epoch's child can still finish after it). A
/// record with no id, or any record of a log off the child list, keeps the
/// older rule: it counts when it was appended after the rewind that opened
/// the current epoch.
pub struct CompletionFilter {
    on_list: bool,
    ids: HashMap<String, String>,
    boundary: Option<u64>,
}

impl CompletionFilter {
    /// The filter for `events`, with `boundary` the seq the current epoch
    /// began at ([`epoch_start_seq`]).
    pub fn new(events: &[Event], boundary: Option<u64>) -> Self {
        CompletionFilter {
            on_list: uses_child_list(events),
            ids: registered_ids(events),
            boundary,
        }
    }

    /// True when the `child_completed` at `seq` for `task_name`, naming
    /// `session_id`, belongs to the current epoch's child.
    pub fn counts(&self, seq: u64, task_name: &str, session_id: Option<&str>) -> bool {
        match session_id {
            Some(id) if self.on_list => self.ids.get(task_name).is_some_and(|r| r == id),
            _ => {
                self.boundary.is_none_or(|b| seq > b)
                    && completion_is_current(&self.ids, task_name, session_id)
            }
        }
    }
}

/// The session ids whose children a parent reads as its own while its log
/// isn't on the child list: its header's id, and the id of each earlier
/// session whose run its log carries on.
///
/// A `koto session replace` and a `koto session import` each make a new
/// session, with a new id, that goes on from a copy of the earlier log, so
/// the earlier session's children are the new one's. `replace --restart`
/// starts the work again in a fresh log: nothing before it counts, though
/// the header still names every session it absorbed. That is why the ids
/// come from the log and not from the header's `absorbed`.
#[derive(Debug, Clone)]
pub struct ParentIds(HashSet<String>);

impl ParentIds {
    /// The ids of the parent whose header and log these are.
    pub fn of(header: &StateFileHeader, events: &[Event]) -> Self {
        let mut ids: HashSet<String> = HashSet::new();
        for e in events {
            match &e.payload {
                EventPayload::SessionAbsorbed(a) if a.restart => ids.clear(),
                EventPayload::SessionAbsorbed(a) => {
                    ids.insert(a.entry.session_id.clone());
                }
                EventPayload::SessionImported {
                    from_session_id, ..
                } => {
                    ids.insert(from_session_id.clone());
                }
                _ => {}
            }
        }
        ids.insert(header.session_id.clone());
        ParentIds(ids)
    }

    /// [`ParentIds::of`] the session named `parent_name`.
    pub fn read(backend: &dyn SessionBackend, parent_name: &str) -> anyhow::Result<Self> {
        let (header, events) = backend.read_events(parent_name)?;
        Ok(Self::of(&header, &events))
    }

    /// Whether a session that names this parent by name is its child. One
    /// made before headers recorded `parent_session_id` has none, and its
    /// name decides.
    pub fn accept(&self, child: &StateFileHeader) -> bool {
        child
            .parent_session_id
            .as_deref()
            .is_none_or(|id| self.0.contains(id))
    }

    /// [`ParentIds::accept`] for the session named `child_name`. One whose
    /// header can't be read is accepted, so the caller reports it as a child
    /// it couldn't read rather than passing over it.
    pub fn accept_named(&self, backend: &dyn SessionBackend, child_name: &str) -> bool {
        backend
            .read_header(child_name)
            .map_or(true, |h| self.accept(&h))
    }
}

/// What reading a registered child by its name found.
#[derive(Debug, Clone)]
pub enum ChildRead {
    /// The session at the name carries the registered id.
    Child(Box<StateFileHeader>, Vec<Event>),
    /// No session holds the name.
    Absent,
    /// A session holds the name, but its header carries another id: it is
    /// not the registered child.
    OtherSession,
    /// A session holds the name and couldn't be read.
    Unreadable(String),
}

/// Read a registered child by its name and check its header id.
pub fn read_registered(backend: &dyn SessionBackend, child: &RegisteredChild) -> ChildRead {
    match backend.read_events(&child.name) {
        Ok((header, events)) => {
            if header.session_id == child.session_id {
                ChildRead::Child(Box::new(header), events)
            } else {
                ChildRead::OtherSession
            }
        }
        Err(e) => {
            if backend.exists(&child.name) {
                ChildRead::Unreadable(e.to_string())
            } else {
                ChildRead::Absent
            }
        }
    }
}

/// True when the session at the child's name carries the registered id,
/// read from its header alone.
pub fn holds_registered(backend: &dyn SessionBackend, child: &RegisteredChild) -> bool {
    backend
        .read_header(&child.name)
        .map(|h| h.session_id == child.session_id)
        .unwrap_or(false)
}

/// The name `child`'s session is held under now, or `None` when no session
/// of `parent_name` carries its id.
///
/// That is the registered name, except on a parent a same-name replace
/// moved aside: the move renames the children with it and leaves its log
/// as it was, so the registered name is free there, or held by a child of
/// the run that took the name. The store is listed only when the session at
/// the registered name isn't the child.
pub fn present_name(
    backend: &dyn SessionBackend,
    parent_name: &str,
    child: &RegisteredChild,
) -> Option<String> {
    if holds_registered(backend, child) {
        return Some(child.name.clone());
    }
    backend
        .list()
        .ok()?
        .into_iter()
        .filter(|s| s.parent_workflow.as_deref() == Some(parent_name))
        .map(|s| s.id)
        .find(|id| {
            backend
                .read_header(id)
                .is_ok_and(|h| h.session_id == child.session_id)
        })
}

/// Append a `child_registered` event to the parent's log.
pub fn register_child(
    backend: &dyn SessionBackend,
    parent_name: &str,
    epoch: u64,
    child_name: &str,
    task_name: &str,
    session_id: &str,
) -> anyhow::Result<()> {
    let payload = EventPayload::ChildRegistered(ChildRegistered {
        session_id: session_id.to_string(),
        name: child_name.to_string(),
        task_name: task_name.to_string(),
        epoch,
    });
    backend.append_event(parent_name, &payload, &now_iso8601())
}

/// Mint a session id for a child and register it in the parent's log. The
/// caller creates the child with the returned id; a crash between the two
/// leaves a registration with no session behind it, which reads as
/// [`ChildRead::Absent`].
pub fn mint_and_register(
    backend: &dyn SessionBackend,
    parent_name: &str,
    epoch: u64,
    child_name: &str,
    task_name: &str,
) -> anyhow::Result<String> {
    let session_id = generate_session_id();
    register_child(
        backend,
        parent_name,
        epoch,
        child_name,
        task_name,
        &session_id,
    )?;
    Ok(session_id)
}

/// Each task's latest registration in the current epoch, with the seq it
/// was appended at.
fn latest_registrations(events: &[Event]) -> HashMap<String, (u64, String)> {
    let epoch = current_epoch(events);
    let mut latest: HashMap<String, (u64, String)> = HashMap::new();
    for e in events {
        if let EventPayload::ChildRegistered(r) = &e.payload {
            if r.epoch == epoch {
                latest.insert(r.task_name.clone(), (e.seq, r.session_id.clone()));
            }
        }
    }
    latest
}

/// The tasks whose registered child the parent has collected: its log
/// holds a `child_completed` naming the registered id after the task's
/// latest registration in the current epoch. A retry that rewinds a child
/// in place registers the same id again, which puts it back among the
/// uncollected until the parent collects its new arrival.
///
/// A `child_completed` with no id (one an older koto's child wrote) doesn't
/// count: the parent reads that child once more and collects it itself.
pub fn collected_tasks(events: &[Event]) -> HashSet<String> {
    let latest = latest_registrations(events);
    let mut collected = HashSet::new();
    for e in events {
        if let EventPayload::ChildCompleted {
            task_name,
            session_id: Some(id),
            ..
        } = &e.payload
        {
            if let Some((seq, registered)) = latest.get(task_name) {
                if e.seq > *seq && id == registered {
                    collected.insert(task_name.clone());
                }
            }
        }
    }
    collected
}

/// The registered children of the current epoch the parent hasn't
/// collected yet, in registration order. These are the only children an
/// advance reads.
pub fn uncollected_children(events: &[Event]) -> Vec<RegisteredChild> {
    let collected = collected_tasks(events);
    registered_children(events)
        .into_iter()
        .filter(|c| !collected.contains(&c.task_name))
        .collect()
}

/// The tasks whose registered child is known to have been created, so that
/// finding no session at its name means the child went missing rather than
/// that its spawn never landed.
///
/// The parent writes nothing when a spawn lands, so this reads what follows
/// the registration: a `scheduler_ran` that recorded no spawn error (the
/// tick that registered the child created it), the backfill marker (a
/// backfill registers only sessions it found), or a `child_completed` for
/// the registered id. A registration with none of these after it is one
/// whose spawn failed or was cut off, and the scheduler retries it with the
/// same id, as it always has. A child that landed in a tick where another
/// task's spawn failed counts once a later tick records no error.
pub fn landed_tasks(events: &[Event]) -> HashSet<String> {
    let latest = latest_registrations(events);
    let mut landed = HashSet::new();
    for e in events {
        let proves_all = match &e.payload {
            EventPayload::SchedulerRan { tick_summary, .. } => tick_summary.errored_count == 0,
            EventPayload::ChildListBegun(_) => true,
            _ => false,
        };
        if proves_all {
            for (task, (seq, _)) in &latest {
                if e.seq > *seq {
                    landed.insert(task.clone());
                }
            }
            continue;
        }
        if let EventPayload::ChildCompleted {
            task_name,
            session_id: Some(id),
            ..
        } = &e.payload
        {
            if let Some((seq, registered)) = latest.get(task_name) {
                if e.seq > *seq && id == registered {
                    landed.insert(task_name.clone());
                }
            }
        }
    }
    landed
}

/// What one advance's collection found among the uncollected children.
#[derive(Debug, Default)]
pub struct Collection {
    /// The `child_completed` payloads for the children that finished. The
    /// parent appended them when [`Collection::appended`] is true; otherwise
    /// they were only read, and the next advance collects them.
    pub completions: Vec<EventPayload>,
    /// True when `completions` are in the parent's log.
    pub appended: bool,
    /// Every uncollected child read this advance and not collected, with
    /// what its read found, so the gate doesn't read it a second time.
    pub reads: Vec<(RegisteredChild, ChildRead)>,
}

/// The `child_completed` the parent records for a child it read, or `None`
/// when the child isn't finished: not terminal, or terminal without a
/// result recorded for its current arrival. A skip marker the scheduler
/// created already terminal is collected without one; the gate gives it its
/// skipped result. A cancelled child has none either and isn't collected: it
/// is read again on each advance, and the gate gives it its failed result.
/// Recording one here would also settle what a cancelled child counts as once
/// its session is removed, which is koto#1381's question.
pub fn completion_for(child: &RegisteredChild, child_events: &[Event]) -> Option<EventPayload> {
    use crate::engine::terminal_result::{
        recorded_failure_reason_for_current_arrival, recorded_result_for_current_arrival,
    };
    use crate::engine::types::TerminalOutcome;
    let state = crate::engine::persistence::derive_state_from_log(child_events)?;
    let (terminal, failure, skipped_marker) =
        crate::cli::batch::child_state_flags(child_events, &state)?;
    if !terminal {
        return None;
    }
    let result = recorded_result_for_current_arrival(child_events);
    if result.is_none() && !skipped_marker {
        return None;
    }
    let outcome = if failure {
        TerminalOutcome::Failure
    } else if skipped_marker {
        TerminalOutcome::Skipped
    } else {
        TerminalOutcome::Success
    };
    Some(EventPayload::ChildCompleted {
        child_name: child.name.clone(),
        task_name: child.task_name.clone(),
        outcome,
        final_state: state,
        result,
        failure_reason: recorded_failure_reason_for_current_arrival(child_events),
        session_id: Some(child.session_id.clone()),
    })
}

/// The parent's collection (DESIGN-parent-child-list.md, Decision 2): read
/// each registered, uncollected child of the current epoch by name, and for
/// each finished one build the `child_completed` the parent records. When
/// any is built, `append_guard` is asked for the right to write: it returns
/// `None` when the parent's lock is held elsewhere, and then nothing is
/// appended and the gate reads those children from their own logs this
/// advance. A failed append is reported the same way, with a warning.
///
/// A child that is missing or unreadable is handed back in `reads`; nothing
/// is recorded for it.
pub fn collect<G>(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    append_guard: impl FnOnce() -> Option<G>,
) -> Collection {
    let mut out = Collection::default();
    let mut finished: Vec<(RegisteredChild, ChildRead)> = Vec::new();
    for child in uncollected_children(events) {
        let read = read_registered(backend, &child);
        let completion = match &read {
            ChildRead::Child(_, child_events) => completion_for(&child, child_events),
            _ => None,
        };
        match completion {
            Some(c) => {
                out.completions.push(c);
                finished.push((child, read));
            }
            None => out.reads.push((child, read)),
        }
    }
    if out.completions.is_empty() {
        return out;
    }
    let Some(_guard) = append_guard() else {
        out.reads.extend(finished);
        return out;
    };
    for payload in &out.completions {
        if let Err(e) = backend.append_event(parent_name, payload, &now_iso8601()) {
            eprintln!(
                "warning: the parent couldn't record a finished child; it reads the \
                 child again on its next advance: {}",
                e
            );
            out.reads.extend(finished);
            return out;
        }
    }
    out.appended = true;
    out
}

/// What [`collect_before_removal`] did for a child about to be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalCollection {
    /// Nothing to record: no parent registered the session in its current
    /// epoch, the parent already collected it, or it isn't finished.
    NotNeeded,
    /// The parent's log now holds the child's `child_completed`.
    Collected { parent: String },
    /// The child is finished and uncollected, and the parent's log couldn't
    /// be written; `reason` says why.
    Lost {
        parent: String,
        child: RegisteredChild,
        reason: String,
    },
}

/// The parent's collection of one child, run by `koto session cleanup` just
/// before it removes the child (DESIGN-parent-child-list.md, Decision 4).
///
/// The child is the one its parent registered in the current epoch under
/// this id, as a batch task or outside a batch. Its name may have changed
/// since: a same-name replace moves a finished parent and its children
/// aside and leaves the parent's log as it was. When it is
/// finished and not yet collected, the `child_completed` that [`collect`]
/// would have written is appended to the parent's log under the parent's
/// lock, so the parent's next advance reports the child's result without
/// reading a log that no longer exists. Anything that can't be read ends
/// in [`RemovalCollection::NotNeeded`], since there is then nothing this
/// cleanup can record either; a lock or append that fails ends in
/// [`RemovalCollection::Lost`].
///
/// A recorded parent that isn't a session's name is one of the things that
/// can't be read. It is said in a warning, and the removal goes on: the
/// session itself can still be cleaned up.
pub fn collect_before_removal(backend: &dyn SessionBackend, child_name: &str) -> RemovalCollection {
    let Ok((child_header, child_events)) = backend.read_events(child_name) else {
        return RemovalCollection::NotNeeded;
    };
    let Some(parent) = child_header.parent_workflow.clone() else {
        return RemovalCollection::NotNeeded;
    };
    if let Err(e) =
        crate::session::local::recorded_session_name(child_name, "parent_workflow", &parent)
    {
        if !parent.is_empty() {
            eprintln!("warning: no parent was told of its result: {e}");
        }
        return RemovalCollection::NotNeeded;
    }
    let find = |events: &[Event]| {
        uncollected_children(events)
            .into_iter()
            .find(|c| c.session_id == child_header.session_id)
    };
    let Ok((_, parent_events)) = backend.read_events(&parent) else {
        return RemovalCollection::NotNeeded;
    };
    let Some(child) = find(&parent_events) else {
        return RemovalCollection::NotNeeded;
    };
    let Some(completion) = completion_for(&child, &child_events) else {
        return RemovalCollection::NotNeeded;
    };
    let lost = |child: RegisteredChild, reason: String| RemovalCollection::Lost {
        parent: parent.clone(),
        child,
        reason,
    };
    let started = std::time::Instant::now();
    let _lock = loop {
        match backend.lock_state_file(&parent) {
            Ok(guard) => break guard,
            Err(crate::session::SessionError::Locked { .. })
                if started.elapsed() < UNBATCHED_LOCK_WAIT =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return lost(child, format!("the parent's lock couldn't be taken: {}", e)),
        }
    };
    // Under the lock: the parent may have collected the child meanwhile.
    match backend.read_events(&parent) {
        Ok((_, events)) if find(&events).is_none() => return RemovalCollection::NotNeeded,
        Ok(_) => {}
        Err(e) => return lost(child, format!("the parent's log couldn't be read: {:#}", e)),
    }
    match backend.append_event(&parent, &completion, &now_iso8601()) {
        Ok(()) => RemovalCollection::Collected { parent },
        Err(e) => lost(child, format!("{:#}", e)),
    }
}

/// Register a parent's children before a rewind opens a new epoch, when its
/// log isn't on the child list yet. The caller asks only for a rewind that
/// opens one: after any other, the children are still the current epoch's
/// and the parent's next advance registers them ([`backfill_if_needed`]).
///
/// A rewind renames no child, so a parent still read by the header scan
/// would find its old epoch's children at their names in the new epoch.
/// Registering them first, in the epoch they belong to, puts the parent on
/// the list, whose reads are by epoch. Returns whether it registered.
///
/// The backfill runs under the parent's lock, waiting up to 2s for it, and
/// re-reads the log under it. The caller refuses the rewind when this
/// fails, so no rewind lands on a log whose children it would mix up.
pub fn backfill_before_rewind(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
) -> anyhow::Result<bool> {
    if uses_child_list(events) {
        return Ok(false);
    }
    let started = std::time::Instant::now();
    let _lock = loop {
        match backend.lock_state_file(parent_name) {
            Ok(guard) => break guard,
            Err(crate::session::SessionError::Locked { .. })
                if started.elapsed() < UNBATCHED_LOCK_WAIT =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "the parent's lock couldn't be taken: {}",
                    e
                ))
            }
        }
    };
    let (_, events) = backend.read_events(parent_name)?;
    if uses_child_list(&events) {
        return Ok(false);
    }
    backfill(backend, parent_name)?;
    Ok(true)
}

/// True when [`backfill_if_needed`] has children to register: the log
/// holds no registration and no marker, and its current epoch shows
/// spawned children. Reads only `events`.
pub fn backfill_needed(events: &[Event]) -> bool {
    !uses_child_list(events) && epoch_spawned_children(events)
}

/// True when the current epoch shows children were spawned: a
/// `scheduler_ran` that spawned any, or a `child_completed`.
fn epoch_spawned_children(events: &[Event]) -> bool {
    let start = epoch_start_seq(events);
    events
        .iter()
        .filter(|e| start.is_none_or(|s| e.seq > s))
        .any(|e| match &e.payload {
            EventPayload::SchedulerRan { tick_summary, .. } => tick_summary.spawned_count > 0,
            EventPayload::ChildCompleted { .. } => true,
            _ => false,
        })
}

/// What [`backfill_if_needed`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backfill {
    /// The log already uses the child list, or shows no spawned children:
    /// nothing was listed or written.
    NotNeeded,
    /// The store was listed once, these children were registered, and the
    /// marker was appended.
    Registered(Vec<RegisteredChild>),
}

/// Register the children of a batch the parent was already running when the
/// child list shipped (DESIGN-parent-child-list.md, Decision 5).
///
/// Runs only when the parent's log holds no registration and no marker and
/// its current epoch shows spawned children. It then lists the store once
/// and registers each session whose header names this parent and whose
/// `parent_session_id`, when present, is one of the parent's [`ParentIds`]. The
/// registrations carry each child's own header id. One `child_list_begun`
/// marker follows, so the listing never runs again.
///
/// Fails with nothing written when a child can't be read or the store can't
/// be listed, so the parent's next advance tries again: a log that says the
/// children are registered when one is missing would have the scheduler
/// start that one a second time.
///
/// The caller holds the parent's batch lock.
pub fn backfill_if_needed(
    backend: &dyn SessionBackend,
    parent_name: &str,
) -> anyhow::Result<Backfill> {
    let (_, events) = backend.read_events(parent_name)?;
    if !backfill_needed(&events) {
        return Ok(Backfill::NotNeeded);
    }
    backfill(backend, parent_name).map(Backfill::Registered)
}

/// The listing and registration [`backfill_if_needed`] runs, whatever the
/// log shows: list the store once, register each session that is this
/// parent's child, and append one `child_list_begun`. A child named
/// `<parent>.<task>` is registered under `<task>`, as the header scan read
/// it. A session an older koto's rewind moved to `<parent>~<N>.<task>` is
/// left out (the design's condition 2): it still names this parent in its
/// header, but it is an earlier epoch's child and joins none of the current
/// epoch's. Any other session whose header names this parent was made with
/// `koto init --parent` or `session start --parent` by an older koto; it is
/// registered under [`unbatched_task`], as a newer koto registers such a
/// child, so it keeps its parent and never takes a batch task's slot.
///
/// Every child is read before the first is registered, so a failed read
/// leaves the log as it was.
///
/// The caller holds the parent's lock.
fn backfill(
    backend: &dyn SessionBackend,
    parent_name: &str,
) -> anyhow::Result<Vec<RegisteredChild>> {
    let (parent_header, events) = backend.read_events(parent_name)?;
    let parent_ids = ParentIds::of(&parent_header, &events);
    let epoch = current_epoch(&events);
    let mut children = Vec::new();
    for name in child_candidates(backend, parent_name, &events)? {
        let Some(header) = header_of(backend, &name)? else {
            continue;
        };
        if header.parent_workflow.as_deref() != Some(parent_name) {
            continue;
        }
        if !parent_ids.accept(&header) {
            continue;
        }
        let task_name = match task_under(parent_name, &name) {
            Some(task) => task.to_string(),
            None => unbatched_task(&name),
        };
        children.push(RegisteredChild {
            session_id: header.session_id,
            name,
            task_name,
            epoch,
        });
    }
    for child in &children {
        register_child(
            backend,
            parent_name,
            epoch,
            &child.name,
            &child.task_name,
            &child.session_id,
        )?;
    }
    let marker = EventPayload::ChildListBegun(ChildListBegun {
        epoch,
        source: BACKFILL_SOURCE.to_string(),
    });
    backend.append_event(parent_name, &marker, &now_iso8601())?;
    Ok(children)
}

/// The `<task>` of a name of the form `<parent>.<task>`.
fn task_under<'a>(parent_name: &str, name: &'a str) -> Option<&'a str> {
    name.strip_prefix(parent_name)?
        .strip_prefix('.')
        .filter(|task| !task.is_empty())
}

/// The names in the store that may be `parent_name`'s children, in order,
/// from one listing: each session whose header names it as parent, and each
/// name of the form `<parent>.<task>` whose header the listing doesn't show
/// (a session only the bucket holds, mostly).
///
/// A child the bucket alone holds under an unrelated name, one made with
/// `--parent` by an older koto, isn't found: the listing shows only its
/// name, and telling it from the others would take reading every session in
/// the bucket. The header scan this replaces didn't find it either.
fn child_candidates(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
) -> anyhow::Result<Vec<String>> {
    let listing = match backend.list_checked() {
        // Under `--offline` a parent that started no batch still gets its
        // first child, from the sessions on this host: there is no task the
        // scheduler could start twice.
        Err(_) if crate::session::store_context::offline() && !epoch_spawned_children(events) => {
            CheckedListing {
                sessions: backend.list()?,
                unread: Vec::new(),
            }
        }
        listing => listing
            .map_err(|e| anyhow::anyhow!("its existing children couldn't be listed: {:#}", e))?,
    };
    let linked = listing
        .sessions
        .into_iter()
        .filter(|s| s.parent_workflow.as_deref() == Some(parent_name))
        .map(|s| s.id);
    let unread = listing
        .unread
        .into_iter()
        .filter(|id| task_under(parent_name, id).is_some());
    let mut names: Vec<String> = linked
        .chain(unread)
        .filter(|id| !is_rewind_branch(parent_name, id))
        .filter(|id| id.strip_prefix(parent_name) != Some("."))
        .collect();
    names.sort();
    Ok(names)
}

/// `name`'s header, or `None` when the store holds no session by that name
/// (the bucket can keep objects of one that was removed). A header that
/// can't be read is an error, since the session may be a child.
fn header_of(backend: &dyn SessionBackend, name: &str) -> anyhow::Result<Option<StateFileHeader>> {
    let failed = match backend.read_header(name) {
        Ok(header) => return Ok(Some(header)),
        Err(e) => e,
    };
    if matches!(backend.exists_checked(name), Ok(false)) {
        return Ok(None);
    }
    Err(anyhow::anyhow!(
        "session '{}' may be one of its children and couldn't be read, so nothing was \
         registered or started; run the command again once it can be: {:#}",
        name,
        failed
    ))
}

/// Whether `id` is `<parent>~<N>.<rest>`, the name an older koto's rewind
/// moved a child to: `N` one or more ASCII digits and `rest` non-empty.
/// `koto init` refuses a `~` in a name, so no session made by hand takes
/// this shape.
fn is_rewind_branch(parent_name: &str, id: &str) -> bool {
    let Some(after) = id
        .strip_prefix(parent_name)
        .and_then(|rest| rest.strip_prefix('~'))
    else {
        return false;
    };
    let Some((n, rest)) = after.split_once('.') else {
        return false;
    };
    !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only `<parent>~<N>.<rest>` is an older rewind's branch.
    #[test]
    fn a_rewind_branch_is_a_tilde_number_and_a_name() {
        assert!(is_rewind_branch("p", "p~1.a"));
        assert!(is_rewind_branch("p", "p~12.a"));
        assert!(!is_rewind_branch("p", "p~x.a"));
        assert!(!is_rewind_branch("p", "p~1."));
        assert!(!is_rewind_branch("p", "p~1a.b"));
        assert!(!is_rewind_branch("p", "p~.a"));
        assert!(!is_rewind_branch("p", "p.a"));
        assert!(!is_rewind_branch("p", "side-job"));
        assert!(!is_rewind_branch("p", "q~1.a"));
    }

    fn ev(seq: u64, payload: EventPayload) -> Event {
        Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: payload.type_name().to_string(),
            payload,
            idempotency_hash: None,
        }
    }

    fn reg(seq: u64, task: &str, id: &str, epoch: u64) -> Event {
        ev(
            seq,
            EventPayload::ChildRegistered(ChildRegistered {
                session_id: id.to_string(),
                name: format!("p.{}", task),
                task_name: task.to_string(),
                epoch,
            }),
        )
    }

    fn rewound_from(seq: u64, from: &str, opens_epoch: Option<bool>) -> Event {
        ev(
            seq,
            EventPayload::Rewound {
                from: from.to_string(),
                to: "a".to_string(),
                rationale: None,
                opens_epoch,
            },
        )
    }

    fn rewound(seq: u64) -> Event {
        rewound_from(seq, "b", Some(true))
    }

    fn scheduler_ran(seq: u64, state: &str) -> Event {
        ev(
            seq,
            EventPayload::SchedulerRan {
                state: state.to_string(),
                tick_summary: crate::engine::types::SchedulerTickSummary {
                    spawned_count: 1,
                    errored_count: 0,
                    skipped_count: 0,
                    reclassified: false,
                },
                timestamp: "2026-01-01T00:00:00Z".to_string(),
            },
        )
    }

    /// A child registered outside a batch is a registered child but runs no
    /// task: the task maps leave its pseudo-task out, so a name-to-task
    /// lookup falls back to the child's name.
    #[test]
    fn a_child_registered_outside_a_batch_is_in_no_task_map() {
        let unbatched = ev(
            2,
            EventPayload::ChildRegistered(ChildRegistered {
                session_id: "id-x".to_string(),
                name: "p.extra".to_string(),
                task_name: unbatched_task("p.extra"),
                epoch: 0,
            }),
        );
        let events = vec![reg(1, "a", "id-a", 0), unbatched];
        assert_eq!(registered_children(&events).len(), 2);
        let names = registered_names(&events);
        assert_eq!(names.len(), 1);
        assert_eq!(names["a"], "p.a");
        let tasks = task_of_name(&events);
        assert_eq!(tasks.get("p.a").map(String::as_str), Some("a"));
        assert!(!tasks.contains_key("p.extra"));
    }

    fn absorbed(seq: u64, id: &str, restart: bool) -> Event {
        let payload = serde_json::json!({
            "seq": seq,
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "session_absorbed",
            "payload": {"name": "p", "session_id": id, "kind": "replaced", "restart": restart},
        });
        serde_json::from_value(payload).unwrap()
    }

    fn imported(seq: u64, id: &str) -> Event {
        ev(
            seq,
            EventPayload::SessionImported {
                from_workspace: "/ws".to_string(),
                from_session: "p".to_string(),
                from_session_id: id.to_string(),
                machine_id: "m".to_string(),
                machine_name: None,
            },
        )
    }

    /// A replace and an import carry the earlier log on, so the earlier
    /// ids count; a restart drops every id before it, and a replace after
    /// the restart adds the restarted session's.
    #[test]
    fn a_parent_accepts_the_ids_its_log_carries_on() {
        let header = |id: &str, parent: Option<&str>| -> StateFileHeader {
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "workflow": "p",
                "template_hash": "h",
                "created_at": "2026-01-01T00:00:00Z",
                "session_id": id,
                "parent_session_id": parent,
            }))
            .unwrap()
        };
        let accepted = |events: &[Event]| -> Vec<&'static str> {
            let ids = ParentIds::of(&header("own", None), events);
            assert!(ids.accept(&header("c", None)), "no id: the name decides");
            ["own", "a", "b", "c"]
                .into_iter()
                .filter(|id| ids.accept(&header("child", Some(id))))
                .collect()
        };
        assert_eq!(accepted(&[]), ["own"]);
        assert_eq!(
            accepted(&[absorbed(1, "a", false), absorbed(2, "b", false)]),
            ["own", "a", "b"]
        );
        assert_eq!(accepted(&[imported(1, "a")]), ["own", "a"]);
        assert_eq!(accepted(&[absorbed(3, "a", true)]), ["own"]);
        assert_eq!(
            accepted(&[
                absorbed(1, "a", false),
                absorbed(3, "b", true),
                absorbed(4, "c", false)
            ]),
            ["own", "c"]
        );
    }

    #[test]
    fn a_log_without_registrations_keeps_the_scan() {
        assert!(!uses_child_list(&[]));
        assert!(registered_children(&[]).is_empty());
    }

    #[test]
    fn the_latest_registration_for_a_task_wins_in_first_order() {
        let events = vec![
            reg(1, "a", "id-a", 0),
            reg(2, "b", "id-b", 0),
            reg(3, "a", "id-a2", 0),
        ];
        assert!(uses_child_list(&events));
        let list = registered_children(&events);
        let pairs: Vec<(&str, &str)> = list
            .iter()
            .map(|c| (c.task_name.as_str(), c.session_id.as_str()))
            .collect();
        assert_eq!(pairs, vec![("a", "id-a2"), ("b", "id-b")]);
    }

    #[test]
    fn a_rewind_leaves_the_earlier_epochs_registrations_out() {
        let events = vec![reg(1, "a", "id-a", 0), rewound(2), reg(3, "b", "id-b", 1)];
        assert_eq!(current_epoch(&events), 1);
        let list = registered_children(&events);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task_name, "b");
        assert_eq!(list[0].epoch, 1);
    }

    /// A rewind out of a state that materializes no children opens no epoch:
    /// the registrations and the epoch's start stay as they were.
    #[test]
    fn a_rewind_from_a_later_state_keeps_the_epoch() {
        let events = vec![
            reg(1, "a", "id-a", 0),
            rewound_from(2, "done_waiting", Some(false)),
        ];
        assert_eq!(current_epoch(&events), 0);
        assert_eq!(epoch_start_seq(&events), None);
        assert_eq!(registered_children(&events).len(), 1);

        let events = vec![
            reg(1, "a", "id-a", 0),
            rewound(2),
            reg(3, "a", "id-a2", 1),
            rewound_from(4, "done_waiting", Some(false)),
        ];
        assert_eq!(current_epoch(&events), 1);
        assert_eq!(epoch_start_seq(&events), Some(2));
        assert_eq!(registered_children(&events)[0].session_id, "id-a2");
    }

    /// A `rewound` event that doesn't say whether it opened an epoch is
    /// judged by the batches recorded before it: it opened one when the
    /// state it left had run one.
    #[test]
    fn an_older_rewind_is_judged_by_the_batch_records_before_it() {
        let events = vec![
            scheduler_ran(1, "plan"),
            rewound_from(2, "done_waiting", None),
        ];
        assert_eq!(current_epoch(&events), 0);
        assert_eq!(epoch_start_seq(&events), None);
        assert!(backfill_needed(&events));

        let events = vec![scheduler_ran(1, "plan"), rewound_from(2, "plan", None)];
        assert_eq!(current_epoch(&events), 1);
        assert_eq!(epoch_start_seq(&events), Some(2));
        assert!(!backfill_needed(&events));

        // What the state did after the rewind doesn't count.
        let events = vec![rewound_from(1, "plan", None), scheduler_ran(2, "plan")];
        assert_eq!(current_epoch(&events), 0);

        // What the event says outranks the records.
        let events = vec![
            scheduler_ran(1, "plan"),
            rewound_from(2, "plan", Some(false)),
        ];
        assert_eq!(current_epoch(&events), 0);
    }

    #[test]
    fn ran_a_batch_names_the_state_of_the_record() {
        let events = vec![scheduler_ran(1, "plan")];
        assert!(ran_a_batch(&events, "plan"));
        assert!(!ran_a_batch(&events, "done_waiting"));
        assert!(!ran_a_batch(&[], "plan"));
    }

    /// A collected record with no child id (an older koto's child wrote it)
    /// still counts after a rewind that opened no epoch, and stops counting
    /// after one that did.
    #[test]
    fn a_record_without_an_id_counts_until_an_epoch_opens() {
        let kept = vec![rewound_from(5, "done_waiting", Some(false))];
        assert!(CompletionFilter::new(&kept, epoch_start_seq(&kept)).counts(3, "a", None));
        let opened = vec![rewound(5)];
        let filter = CompletionFilter::new(&opened, epoch_start_seq(&opened));
        assert!(!filter.counts(3, "a", None));
        assert!(filter.counts(6, "a", None));
    }

    #[test]
    fn the_marker_alone_puts_the_log_on_the_list() {
        let events = vec![ev(
            1,
            EventPayload::ChildListBegun(ChildListBegun {
                epoch: 0,
                source: BACKFILL_SOURCE.to_string(),
            }),
        )];
        assert!(uses_child_list(&events));
        assert!(registered_children(&events).is_empty());
    }
}
