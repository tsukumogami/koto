//! Batch scheduler core.
//!
//! This module implements the runtime half of the batch-child-spawning
//! feature (Issue #12 in the batch-child-spawning plan). It is invoked
//! from [`crate::cli::handle_next`] immediately after
//! `advance_until_stop` returns. When the parent's final state carries
//! a `materialize_children` hook, the scheduler:
//!
//! 1. Extracts the submitted task list from the latest epoch's
//!    `EvidenceSubmitted` event.
//! 2. Builds an in-memory DAG (`build_dag`) with a topological order.
//! 3. Classifies each task by reading child state files directly from
//!    the session backend (`classify_task`) — no persistent cursor.
//! 4. Spawns ready tasks via
//!    [`crate::cli::init_child_from_parent`], collecting
//!    per-task failures into [`SchedulerOutcome::Scheduled::errored`].
//!
//! The classification is pure disk-state — running `run_batch_scheduler`
//! on a fully-spawned batch is a no-op (`spawned_this_tick` is empty).
//! A crash mid-spawn leaves the disk in a consistent state because
//! each `init_state_file` call is atomic.
//!
//! # Scope
//!
//! Issue #12 implements the happy-path loop only. Specifically out of
//! scope (landing in later issues):
//!
//! - Runtime reclassification of already-spawned children whose
//!   upstream outcomes flipped (Issue #13).
//! - `ready_to_drive` dispatch gating (Issue #13).
//! - `retry_failed` handling (Issue #14).
//! - `SchedulerRan` / `BatchFinalized` event emission (Issues #16/#17).
//! - `feedback`, orphan detection, and skip-marker synthesis (Issue
//!   #13/#20).
//!
//! The types here carry only the fields Issue #12 produces today. Later
//! issues extend the struct shapes (see design DESIGN-batch-child-
//! spawning.md Decision 12) without breaking callers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::cli::batch_error::BatchError;
use crate::cli::init_child::TemplateCompileCache;
use crate::cli::task_spawn_error::TaskSpawnError;
use crate::engine::batch_validation::TaskEntry;
use crate::engine::persistence::derive_state_from_log;
use crate::engine::scheduler_warning::SchedulerWarning;
use crate::engine::template_source_status::{check_template_source_path, TemplateSourceStatus};
use crate::engine::types::{
    ChildSnapshot, Event, EventPayload, SpawnEntrySnapshot, TerminalOutcome, WorkflowResult,
};
use crate::session::SessionBackend;
use crate::template::types::{CompiledTemplate, FailurePolicy, MaterializeChildrenSpec};

// --------- Public types (wire-level) ---------------------------------

/// Top-level result of a scheduler tick.
///
/// `Scheduled` is the normal outcome and covers the "hook present,
/// tasks parseable" path. `NoBatch` signals that the parent's current
/// state has no `materialize_children` hook — the caller treats this
/// as a no-op. `Error` is reserved for tick-wide failures that prevent
/// any meaningful per-task reporting (e.g., backend list failure
/// during classification).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchedulerOutcome {
    /// Parent state carries no `materialize_children` hook. Caller
    /// treats this as a no-op and does not attach a `scheduler` key
    /// to the response.
    NoBatch,

    /// Hook present; tasks parsed and classified. Every submitted
    /// task appears in `materialized_children` (either because a
    /// state file exists on disk, or because the task is still
    /// pending/blocked).
    Scheduled {
        /// Children whose state file was created during *this* tick.
        /// On resume after a crash, tasks whose state file was already
        /// present do NOT appear here — they surface under
        /// `materialized_children` with their current outcome.
        spawned_this_tick: Vec<String>,
        /// Ledger of every child known to this batch right now. Each
        /// entry is derived fresh from disk every tick; callers use
        /// this for idempotent dispatch rather than reading
        /// `spawned_this_tick` across ticks.
        materialized_children: Vec<MaterializedChild>,
        /// Per-task spawn errors accumulated during the tick. Issue
        /// #12 surfaces the common cases (compile failure, collision,
        /// I/O); siblings always keep spawning per Decision 11 Q4.
        errored: Vec<TaskSpawnError>,
        /// Non-fatal warnings the scheduler emitted this tick
        /// (Decision 14). Path-resolution warnings land here.
        warnings: Vec<SchedulerWarning>,
        /// True when at least one child's classification changed during
        /// this tick (stale skip marker respawned, running child
        /// respawned as skip marker, or pending task moved to Ready).
        /// Agents use this as a cheap signal that dispatch state may
        /// have shifted — `false` means the scheduler was a pure no-op.
        /// Issue #13 Round-3 polish.
        reclassified_this_tick: bool,
        /// Per-entry feedback keyed by the agent-submitted short task
        /// name. Every entry in the latest submission carries exactly
        /// one [`EntryOutcome`] so agents can route on a single pass.
        /// Also carries `orphan_candidates`: children on disk whose
        /// short names are NOT in the current task list. See Decision
        /// 10 and Issue #16.
        feedback: SchedulerFeedback,
    },

    /// Tick-wide failure that prevents classification of any task
    /// (e.g., backend list failure). Agents retry; individual tasks
    /// stay untouched on disk.
    Error { reason: String },
}

/// Per-child ledger entry returned in `SchedulerOutcome::Scheduled`.
///
/// One entry is emitted for every submitted task entry — whether or
/// not a child state file exists on disk. When the child has been
/// spawned the `state` field carries its current state name; when the
/// task is still `pending` or `blocked` the `state` is `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaterializedChild {
    /// Full composed workflow name (`<parent>.<task>`).
    pub name: String,
    /// Short task name as submitted by the agent (not the composed
    /// workflow name). Agents keying into their own task list read
    /// this field.
    pub task: String,
    /// Typed outcome discriminator.
    pub outcome: TaskOutcome,
    /// Current state of the child on disk, when spawned. `None` when
    /// the task has not yet been spawned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Copy of the submitted `waits_on` list for the convenience of
    /// agents rendering a batch view. Always present; an empty list
    /// means "no dependencies".
    pub waits_on: Vec<String>,
    /// Dispatch gate: `true` only when every `waits_on` entry is
    /// terminal (done / done_blocked / skipped) AND the child's own
    /// outcome is not `spawn_failed`. Workers filter
    /// `materialized_children` by `ready_to_drive: true AND
    /// outcome != spawn_failed` before picking up tasks (Decision 9;
    /// DESIGN-batch-child-spawning.md:1070-1086).
    ///
    /// Freshly-respawned children whose upstream deps have not yet
    /// settled remain `ready_to_drive: false` until the next tick's
    /// classification confirms their dependencies are terminal.
    pub ready_to_drive: bool,
    /// Marker indicating whether this child is a regular worker or is
    /// itself coordinating a sub-batch (its compiled template declares
    /// a state with `materialize_children`). Sticky once the parent
    /// log first appends a `SchedulerRan` event whose tick observed
    /// this child as a coordinator — downstream ticks keep reporting
    /// the same role even if the child transitions into a non-hook
    /// state.
    ///
    /// Omitted (`None`) for tasks not yet spawned. See Decision 12 Q8
    /// and Issue #16 Round-3 polish.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<ChildRole>,
    /// When `role == Some(Coordinator)`, carries a quick summary of the
    /// child's own batch (success / failed / skipped / pending counts).
    /// `None` otherwise. Gives outer-level observers visibility into
    /// nested-batch progress without a recursive `batch_final_view`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subbatch_status: Option<BatchSummary>,
    /// Why this child is still running although a task it waits on failed
    /// or was skipped: it holds something its removal would lose, so it
    /// wasn't replaced with a skip marker ([`kept_for`]). `code` is
    /// `holds_question`, and the other fields are the ones a refused
    /// `koto session cleanup` prints, without its `force_command`. Omitted
    /// when nothing kept the child on this tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<serde_json::Map<String, serde_json::Value>>,
    /// The child was cancelled ([`child_is_cancelled`]), so its `failure`
    /// can't be retried. Only [`retryable_children`] reads it; the gate's
    /// entry is what tells a caller why the child failed.
    #[serde(skip)]
    pub cancelled: bool,
}

/// Role a [`MaterializedChild`] plays in the batch.
///
/// `Worker` is the default for children whose templates carry no
/// `materialize_children` hook. `Coordinator` applies to two-hat
/// intermediate children (Decision 12 Q8): a child whose template
/// declares a `materialize_children` hook is simultaneously a worker to
/// its parent and a coordinator of its own sub-batch. Sticky once a
/// `SchedulerRan` event has appended observing the child as a
/// coordinator — subsequent ticks keep reporting `Coordinator` even if
/// the child has since transitioned to a non-hook state.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChildRole {
    /// Regular batch worker. Its template does not declare any
    /// `materialize_children` hook.
    Worker,
    /// Intermediate child coordinating a sub-batch. Its template
    /// declares at least one state with a `materialize_children` hook
    /// (detected on first sight and latched via `SchedulerRan`).
    Coordinator,
}

/// Snapshot of a child sub-batch's aggregate progress.
///
/// Emitted on [`MaterializedChild::subbatch_status`] when the child is
/// itself a coordinator, so agents walking the outer `scheduler`
/// response can see inner-batch progress without descending into the
/// child's own `koto status` output.
///
/// Counts are a pure projection of the child's
/// `materialized_children` ledger:
///
/// - `success` — children in terminal-success state.
/// - `failed` — children in terminal-failure state (including
///   `spawn_failed`).
/// - `skipped` — children in a terminal `skipped_marker` state.
/// - `pending` — everything else (running, not-yet-spawned, blocked).
///
/// Counts sum to the child sub-batch's submitted task count — there is
/// no aggregate total field; callers sum the four counts if they need
/// it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchSummary {
    /// Children in a terminal-success state.
    pub success: u32,
    /// Children in a terminal-failure state (includes `spawn_failed`).
    pub failed: u32,
    /// Children in a terminal `skipped_marker` state.
    pub skipped: u32,
    /// Children that are still in progress, not yet spawned, or
    /// blocked by unmet dependencies.
    pub pending: u32,
}

/// Per-entry feedback discriminator (Decision 10 —
/// DESIGN-batch-child-spawning.md:1916). Reserved for the
/// `SchedulerOutcome::Scheduled.feedback` map that lands in a later
/// issue; Issue #13 defines the enum so the R8-vacuous `Respawning`
/// window has a named variant and so future wire-level feedback lands
/// on a stable shape.
///
/// Variants are keyed by the agent-submitted short task name. `Round-3`
/// polish (Issue #13) pins the documentation so each `Already*` variant
/// has an unambiguous meaning:
///
/// - [`AlreadyRunning`](Self::AlreadyRunning): child state file exists
///   on disk and its current state is **non-terminal**. The variant
///   says nothing about whether a worker is *actively driving* the
///   child right now — it is a disk-state assertion, not a liveness
///   probe.
/// - [`AlreadyTerminalSuccess`](Self::AlreadyTerminalSuccess): child
///   state file exists on disk, current state is terminal, and the
///   template does NOT flag `failure: true` or `skipped_marker: true`.
///   The normal "task completed successfully" outcome.
/// - [`AlreadyTerminalFailure`](Self::AlreadyTerminalFailure): child
///   state file exists on disk, current state is terminal, and the
///   template flags `failure: true`. Kept distinct from
///   `AlreadyTerminalSuccess` so agents don't need to peek at the
///   child's template flags to tell the two apart.
/// - [`AlreadySkipped`](Self::AlreadySkipped): child state file exists
///   on disk, current state is terminal, and the template flags
///   `skipped_marker: true`. A stale skip marker (upstream has since
///   flipped to success) is detected and respawned within the same
///   tick; by the time feedback is emitted the outcome has already
///   transitioned away from `AlreadySkipped`.
/// - [`Respawning`](Self::Respawning): the target child is mid-respawn
///   in **this** tick. R8 comparison is vacuous during this window
///   (the on-disk `spawn_entry` is transiently absent), so the
///   submission is accepted; the next tick re-evaluates against the
///   committed new `spawn_entry`. See
///   DESIGN-batch-child-spawning.md:1960-1972.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum EntryOutcome {
    /// Task entry accepted; the scheduler spawned (or already has
    /// spawned) a matching child.
    Accepted,
    /// Child exists on disk and is non-terminal. This is a pure
    /// disk-state assertion; it does NOT imply a worker is actively
    /// driving the child.
    AlreadyRunning,
    /// Child exists on disk at a terminal, non-failure, non-skip state.
    AlreadyTerminalSuccess,
    /// Child exists on disk at a terminal state whose template flags
    /// `failure: true`.
    AlreadyTerminalFailure,
    /// Child exists on disk at a terminal state whose template flags
    /// `skipped_marker: true`.
    AlreadySkipped,
    /// A dependency of this entry is non-terminal (or failed under
    /// `skip_dependents`). The entry is deferred; the same tick's
    /// `materialized_children` ledger reports `outcome: blocked`.
    Blocked { waits_on: Vec<String> },
    /// Spawn failure (compile error, collision, I/O). Mirrors
    /// `TaskSpawnError.kind` so agents can key off a single string.
    Errored { kind: String },
    /// Target child is mid-respawn **this tick**. R8 comparison is
    /// vacuous for this entry; the next tick re-evaluates against the
    /// new `spawn_entry`.
    Respawning,
}

/// Per-entry feedback returned alongside [`SchedulerOutcome::Scheduled`].
///
/// `entries` is keyed by the agent-submitted short task name and
/// carries exactly one [`EntryOutcome`] per entry in the latest
/// submission — agents route on a single pass, no silent cases remain.
///
/// `orphan_candidates` carries descriptors for children that exist on
/// disk under this parent but whose short task name is NOT in the
/// current task list. This flags submissions that accidentally renamed
/// a task or dropped a previously-named one. Issue #16 surfaces the
/// detection; acknowledging and acting on it is the agent's
/// responsibility.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SchedulerFeedback {
    /// Keyed by short task name (agent-submitted, not
    /// `<parent>.<name>`). Every submitted entry in the latest
    /// submission gets exactly one outcome. Serialized as a BTreeMap
    /// so the key order is deterministic.
    pub entries: BTreeMap<String, EntryOutcome>,
    /// Children on disk under this parent whose short name is NOT in
    /// the latest submission. Empty when every on-disk child matches a
    /// submitted task.
    pub orphan_candidates: Vec<OrphanCandidate>,
}

/// Describes a child session on disk whose short task name is NOT in
/// the current batch submission.
///
/// Surfaces in [`SchedulerFeedback::orphan_candidates`] so agents can
/// acknowledge and clean up (or re-submit) orphaned children when a
/// rename or drop slips through their task list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanCandidate {
    /// Short task name of the child on disk (the suffix after the
    /// `<parent>.` prefix).
    pub name: String,
    /// Human-readable explanation for why this child is flagged.
    /// Typical values include `"not in current task list"`.
    pub reason: String,
}

/// Shared per-task outcome discriminator.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    /// Child is in a terminal, non-failure, non-skip state.
    Success,
    /// Child is in a terminal state whose template declares
    /// `failure: true`.
    Failure,
    /// Child is in a terminal state whose template declares
    /// `skipped_marker: true`.
    Skipped,
    /// Task has no child state file and has no unmet `waits_on`
    /// dependencies. Scheduler will spawn this entry on the current
    /// or a near-future tick.
    Pending,
    /// Task has no child state file and at least one `waits_on`
    /// dependency is non-terminal.
    Blocked,
    /// Child exists on disk but is not terminal yet.
    ///
    /// `Running` IS part of the on-the-wire envelope: it is serialized
    /// as `"running"` in the `materialized_children[*].outcome` field
    /// (see `tests/batch_scheduler_test.rs` line 321). Downstream
    /// agents rendering a batch view can distinguish "still in progress"
    /// from "not yet spawned" (`Pending`/`Blocked`), so the variant is
    /// intentionally kept distinct rather than collapsed into `Pending`.
    Running,
    /// A previous tick's `init_state_file` failed and no child state
    /// file exists. Caller treats this as a terminal per-task error
    /// and leaves a matching entry in `errored`.
    SpawnFailed,
}

// --------- Internal types -------------------------------------------

/// In-memory DAG representation produced by [`build_dag`]. The
/// adjacency map records predecessor edges (`name -> list of tasks
/// that the named task waits on`) and the sorted topological order is
/// the order the scheduler iterates tasks in.
///
/// Pre-condition: the supplied task list must already have passed
/// [`crate::engine::batch_validation::validate_batch_submission`]
/// (in particular R3 "no cycles" and R4 "dangling refs"). Issue #12
/// is scoped to the happy path — callers hit `BatchError::Invalid-
/// BatchDefinition` before reaching this module if either rule
/// trips, so `build_dag` itself does not re-validate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BatchDag<'a> {
    /// Adjacency: predecessor edges. `predecessors[name]` is the
    /// list of tasks `name` must wait for. Ordered as submitted so
    /// error messages stay deterministic.
    pub predecessors: HashMap<&'a str, Vec<&'a str>>,
    /// Topological order — a task appears after all of its
    /// predecessors. Stable under the input order so deterministic
    /// agents observe a deterministic sequence.
    pub topological_order: Vec<&'a str>,
}

/// Build the batch DAG.
///
/// Implements Kahn's algorithm with ties broken by the input order so
/// the topological sequence is deterministic — the order the agent
/// submitted tasks in is preserved at each "ready" frontier. Accepts
/// the `tasks` slice by reference to avoid copying strings.
///
/// # Panics
///
/// Never. Invalid DAGs (cycles, dangling refs) must be rejected
/// upstream; if they somehow reach this function, remaining entries
/// are silently dropped from the topological order. Callers that
/// care call validation first.
pub(crate) fn build_dag<'a>(tasks: &'a [TaskEntry]) -> BatchDag<'a> {
    let mut predecessors: HashMap<&str, Vec<&str>> = HashMap::with_capacity(tasks.len());
    let mut in_degree: HashMap<&str, usize> = HashMap::with_capacity(tasks.len());
    let name_set: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();

    for task in tasks {
        // Only count dependencies that resolve to submitted tasks.
        // R4 guarantees this is all of them when called on a
        // validated batch; the filter keeps `build_dag` safe under
        // a malformed input (invalid batches still produce a sane
        // topological order for the valid subset).
        let deps: Vec<&str> = task
            .waits_on
            .iter()
            .filter_map(|d| name_set.get(d.as_str()).map(|_| d.as_str()))
            .collect();
        in_degree.insert(task.name.as_str(), deps.len());
        predecessors.insert(task.name.as_str(), deps);
    }

    // Kahn's algorithm. Seed the queue with nodes of in-degree 0, in
    // submission order.
    let mut queue: Vec<&str> = tasks
        .iter()
        .filter(|t| in_degree.get(t.name.as_str()).copied().unwrap_or(0) == 0)
        .map(|t| t.name.as_str())
        .collect();

    let mut topological_order: Vec<&str> = Vec::with_capacity(tasks.len());

    // Successor map derived from predecessor map.
    let mut successors: HashMap<&str, Vec<&str>> = HashMap::with_capacity(tasks.len());
    for task in tasks {
        for dep in predecessors.get(task.name.as_str()).unwrap_or(&Vec::new()) {
            successors.entry(*dep).or_default().push(task.name.as_str());
        }
    }

    while !queue.is_empty() {
        // Drain the current frontier in submission order so the
        // output is stable. We iterate `queue` and rebuild it as the
        // "next" frontier.
        let frontier = std::mem::take(&mut queue);
        let mut next_frontier: Vec<&str> = Vec::new();
        for name in &frontier {
            topological_order.push(*name);
            if let Some(succs) = successors.get(*name) {
                for succ in succs {
                    let d = in_degree.entry(*succ).or_insert(0);
                    if *d > 0 {
                        *d -= 1;
                        if *d == 0 {
                            next_frontier.push(*succ);
                        }
                    }
                }
            }
        }
        // Maintain submission order within the next frontier so two
        // ready siblings surface in the order the agent submitted
        // them.
        next_frontier.sort_by_key(|n| name_set.get(*n).copied().unwrap_or(usize::MAX));
        queue = next_frontier;
    }

    BatchDag {
        predecessors,
        topological_order,
    }
}

/// Classification of a single task, derived strictly from disk state
/// and the known outcomes of the task's dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskClassification {
    /// Task has no child on disk, no dependencies or all dependencies
    /// have succeeded. Ready to spawn.
    Ready,
    /// Task has no child on disk and at least one dependency is
    /// non-terminal. Not ready this tick.
    BlockedByDep,
    /// Child exists on disk and is non-terminal.
    Running,
    /// Child exists on disk and is terminal-success.
    Success,
    /// Child exists on disk and is terminal-failure (template flagged
    /// `failure: true`).
    Failure,
    /// Child exists on disk and is terminal-skipped (template flagged
    /// `skipped_marker: true`).
    Skipped,
    /// A dependency of this task is in `Failure` (or transitively in
    /// `ShouldBeSkipped`) and the batch's `failure_policy` is
    /// `SkipDependents`. Issue #13 spawns a terminal skip marker for
    /// these tasks so the `children-complete` gate can tally them.
    ShouldBeSkipped,
}

impl TaskClassification {
    fn to_outcome(&self) -> TaskOutcome {
        match self {
            TaskClassification::Ready => TaskOutcome::Pending,
            TaskClassification::BlockedByDep => TaskOutcome::Blocked,
            // `ShouldBeSkipped` in the `materialized_children` ledger
            // means the task has been classified as needing a skip
            // marker but has not yet been spawned this tick. The
            // scheduler's outer loop spawns it and rewrites the
            // ledger entry to `Skipped` via the fresh read-back; this
            // arm is only hit when the spawn itself failed, in which
            // case the `errored` vector carries the detail and the
            // outcome is overridden to `SpawnFailed` upstream.
            TaskClassification::ShouldBeSkipped => TaskOutcome::Skipped,
            TaskClassification::Running => TaskOutcome::Running,
            TaskClassification::Success => TaskOutcome::Success,
            TaskClassification::Failure => TaskOutcome::Failure,
            TaskClassification::Skipped => TaskOutcome::Skipped,
        }
    }
}

/// Classify a single task.
///
/// Classification rules (Issue #12 subset):
///
/// - Child state file present and terminal:
///   - `failure: true` → [`TaskClassification::Failure`]
///   - `skipped_marker: true` → [`TaskClassification::Skipped`]
///   - otherwise → [`TaskClassification::Success`]
/// - Child state file present and non-terminal → [`TaskClassification::Running`]
/// - Child state file absent:
///   - every `waits_on` dependency is `Success` (or empty) →
///     [`TaskClassification::Ready`]
///   - at least one dependency is not-yet-`Success` →
///     [`TaskClassification::BlockedByDep`]
///
/// `ShouldBeSkipped` (failed-upstream under `skip_dependents`) is
/// checked by the scheduler's outer loop once it has classified every
/// task in topological order; this function does not by itself produce
/// that classification.
pub(crate) fn classify_task(
    task: &TaskEntry,
    existing: Option<&ChildSnapshot>,
    classifications: &HashMap<String, TaskClassification>,
    failure_policy: FailurePolicy,
) -> TaskClassification {
    if let Some(snap) = existing {
        if snap.terminal {
            if snap.failure {
                return TaskClassification::Failure;
            }
            if snap.skipped_marker {
                return TaskClassification::Skipped;
            }
            return TaskClassification::Success;
        }
        return TaskClassification::Running;
    }

    // Not yet spawned — check dependencies against the prior sweep's
    // classifications. Under `SkipDependents`, a failed or
    // transitively-skipped upstream yields `ShouldBeSkipped`; the
    // scheduler spawns a skip-marker child in that case. Under
    // `Continue`, dependents still block on non-success but never
    // inherit a failure.
    let mut should_skip = false;
    for dep in &task.waits_on {
        match classifications.get(dep.as_str()) {
            Some(TaskClassification::Success) => {}
            Some(TaskClassification::Failure) | Some(TaskClassification::Skipped)
                if matches!(failure_policy, FailurePolicy::SkipDependents) =>
            {
                should_skip = true;
            }
            Some(TaskClassification::ShouldBeSkipped)
                if matches!(failure_policy, FailurePolicy::SkipDependents) =>
            {
                should_skip = true;
            }
            _ => return TaskClassification::BlockedByDep,
        }
    }
    if should_skip {
        TaskClassification::ShouldBeSkipped
    } else {
        TaskClassification::Ready
    }
}

// --------- Pre-classification repair pass ---------------------------

/// Tempfile sweep age threshold.
///
/// Tempfiles left over from a crashed `init_state_file` are removed
/// only once they are older than this threshold. The 60-second window
/// keeps in-flight initialisations on concurrent ticks safe: even a
/// slow write-and-rename cannot exceed this bound in practice, so an
/// in-progress tempfile is never collected mid-flight.
///
/// Documented in DESIGN-batch-child-spawning.md Decision 12 Q7.
pub(crate) const TEMPFILE_SWEEP_MIN_AGE: Duration = Duration::from_secs(60);

/// Pre-classification repair of half-initialised children and stale
/// tempfiles from crashed `init_state_file` calls.
///
/// Runs first inside [`run_batch_scheduler`] — before classification
/// inspects any child state file. Two responsibilities:
///
/// 1. **Half-init detection.** For every submitted task, probe the
///    child's state file. If the file exists but contains only the
///    header (no events), delete the child session via
///    [`SessionBackend::cleanup`]. Classification then sees the task
///    as "not yet spawned" and the normal Ready path re-initialises
///    cleanly on this same tick. Phase 1's atomic `init_state_file`
///    makes header-only files unreachable from new code, but pre-
///    Phase-1 artifacts on disk (and any future bypass) are handled
///    defensively here.
///
/// 2. **Tempfile sweep.** Walks the parent's own session directory
///    and each submitted child's session directory, removing any
///    `.koto-*.tmp` file whose modification time is older than
///    [`TEMPFILE_SWEEP_MIN_AGE`]. Tempfiles younger than the
///    threshold are left alone so a concurrent `init_state_file`
///    cannot have its in-flight tempfile yanked out from under it.
///
/// The tempfile sweep is best-effort: individual I/O failures are
/// silently ignored. A scheduler tick must not be halted by a
/// tempfile sweep failure on an unrelated child directory, and the
/// next tick will retry any lingering work.
///
/// A half-initialised child whose removal failed is kept, and returned
/// as a spawn error saying so: under the cloud backend the bucket's copy
/// goes before the local one, and a removal the bucket didn't confirm
/// keeps both, which the tick reports rather than reading the child as
/// removed. Since its copy is still on disk, classification sees it and
/// nothing is spawned over it; the next tick tries the removal again.
///
/// See DESIGN-batch-child-spawning.md Decision 12 Q7 for the full
/// rationale and Issue #20 in PLAN-batch-child-spawning.md for the
/// per-criterion acceptance mapping.
#[cfg(test)]
fn repair_half_initialized_children(
    backend: &dyn SessionBackend,
    parent_name: &str,
    submitted_child_names: &[String],
) -> Vec<TaskSpawnError> {
    repair_half_initialized_children_with(backend, parent_name, submitted_child_names, None)
}

/// [`repair_half_initialized_children`] over the tick's reads: a child the
/// tick already read is judged from that read, and only a child it has no
/// read of (or one whose read found another session or failed) is probed
/// and read here. A removed child's read becomes `Absent`, so the snapshot
/// that follows sees it gone.
fn repair_half_initialized_children_with(
    backend: &dyn SessionBackend,
    parent_name: &str,
    submitted_child_names: &[String],
    mut tick_reads: Option<&mut TickReads>,
) -> Vec<TaskSpawnError> {
    use crate::cli::child_list::{ChildRead, ParentIds};
    let mut kept = Vec::new();
    // --- (1) Half-init detection ------------------------------------
    //
    // A child's state file is "half-initialised" when it has a header
    // line but no event lines. `read_events` returns `Ok((_, vec![]))`
    // in that case (it only errors on malformed / empty / sequence-
    // gap files, not on "header but no events"). Any such child is
    // deleted so classification treats the task as unspawned.
    for child_name in submitted_child_names {
        let half_init = match tick_reads.as_deref().and_then(|r| r.get(child_name)) {
            Some(ChildRead::Child(_, events)) => Some(events.is_empty()),
            Some(ChildRead::Absent) => Some(false),
            Some(ChildRead::OtherSession) | Some(ChildRead::Unreadable(_)) | None => None,
        };
        let half_init = match half_init {
            Some(h) => h,
            None => {
                if !backend.exists(child_name) {
                    continue;
                }
                // The name may be held by a child of an earlier session
                // that held the parent's name: that one isn't removed.
                matches!(
                    backend.read_events(child_name),
                    Ok((header, events)) if events.is_empty()
                        && (header.parent_session_id.is_none()
                            || ParentIds::read(backend, parent_name)
                                .is_ok_and(|ids| ids.accept(&header)))
                )
            }
        };
        match half_init {
            true => {
                // Header-only file: delete and let the scheduler
                // respawn it as a fresh Ready task later in the tick.
                // A header this host still owes the bucket goes up
                // first, since a removal refuses a copy with anything
                // required owed.
                let mut removed = backend.cleanup(child_name);
                if let (Err(e), Some(cloud)) = (&removed, backend.as_cloud()) {
                    let owed = e
                        .downcast_ref::<crate::session::RemovalUnconfirmed>()
                        .is_some_and(|u| u.reason == crate::session::RemovalReason::Owed);
                    if owed && cloud.settle_owed(child_name).is_ok() {
                        removed = backend.cleanup(child_name);
                    }
                }
                match removed {
                    Ok(()) => {
                        if let Some(r) = tick_reads.as_deref_mut() {
                            r.set_absent(child_name);
                        }
                    }
                    Err(e) => kept.push(TaskSpawnError::new(
                        child_name,
                        crate::cli::task_spawn_error::SpawnErrorKind::IoError,
                        format!(
                            "the half-initialised child was kept: its removal failed: {}",
                            e
                        ),
                    )),
                }
            }
            false => {
                // Either fully-initialised (events present) or
                // unreadable (corrupted/truncated) — either way, not
                // our business here. Corruption surfaces through the
                // normal classification path as a read error.
            }
        }
    }

    // --- (2) Tempfile sweep -----------------------------------------
    //
    // Scope: the parent's own session directory plus each submitted
    // child's session directory. `backend.session_dir` is pure path
    // computation, so missing directories are cheap to probe.
    let now = SystemTime::now();
    sweep_stale_tempfiles(&backend.session_dir(parent_name), now);
    for child_name in submitted_child_names {
        sweep_stale_tempfiles(&backend.session_dir(child_name), now);
    }
    kept
}

/// Remove `.koto-*.tmp` files inside `dir` whose modification time is
/// older than [`TEMPFILE_SWEEP_MIN_AGE`] relative to `now`.
///
/// Best-effort: missing directories, unreadable entries, and failed
/// removals are silently ignored. A stale tempfile that survives one
/// tick is swept on the next.
fn sweep_stale_tempfiles(dir: &std::path::Path, now: SystemTime) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = match file_name.to_str() {
            Some(s) => s,
            None => continue,
        };
        // Match the `.koto-*.tmp` glob documented in the design. This
        // subsumes the current `.koto-init-*.tmp` prefix and any
        // future koto-owned tempfile that conforms to the contract.
        if !(name.starts_with(".koto-") && name.ends_with(".tmp")) {
            continue;
        }
        let path = entry.path();
        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !metadata.is_file() {
            continue;
        }
        let mtime = match metadata.modified() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let age = match now.duration_since(mtime) {
            Ok(d) => d,
            // mtime is in the future (clock skew or filesystem
            // anomaly): leave the file alone.
            Err(_) => continue,
        };
        if age >= TEMPFILE_SWEEP_MIN_AGE {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// --------- Scheduler entry point ------------------------------------

/// Run one scheduler tick.
///
/// # Arguments
///
/// - `backend`: the session backend used to read child state files
///   and to spawn new ones via
///   [`crate::cli::init_child_from_parent`].
/// - `template`: the parent's compiled template.
/// - `current_state`: the parent's state at the moment
///   `advance_until_stop` returned. The scheduler only runs when this
///   state carries a `materialize_children` hook.
/// - `parent_name`: the parent workflow's identifier. Children are
///   named `<parent>.<task>`.
/// - `events`: the parent's event log.
///
/// # Behavior
///
/// Reads the `materialize_children` hook on the current state. If
/// absent, returns [`SchedulerOutcome::NoBatch`]. Otherwise, extracts
/// the task list from the latest epoch's `EvidenceSubmitted` event,
/// builds the DAG, classifies every task, and spawns children that
/// are in [`TaskClassification::Ready`].
#[allow(clippy::result_large_err)]
pub fn run_batch_scheduler(
    backend: &dyn SessionBackend,
    template: &CompiledTemplate,
    current_state: &str,
    parent_name: &str,
    events: &[Event],
) -> Result<SchedulerOutcome, BatchError> {
    run_batch_scheduler_with(backend, template, current_state, parent_name, events, None)
}

/// [`run_batch_scheduler`], handed what the advance's collection already
/// read of the parent's uncollected children (`reads`), so one advance
/// reads each open child once (DESIGN-parent-child-list.md, Test Plan
/// item 6). On the child list the tick keeps one read per uncollected
/// registered child, taken from `reads` when it names the same child and
/// session id and read by name otherwise, and the half-init repair, the
/// snapshot and the children ledger all use it. A read handed over may be a
/// moment old: a child that finished since is classified running and is
/// collected on the next advance, the same staleness the gate accepts.
#[allow(clippy::result_large_err)]
pub fn run_batch_scheduler_with(
    backend: &dyn SessionBackend,
    template: &CompiledTemplate,
    current_state: &str,
    parent_name: &str,
    events: &[Event],
    reads: Option<ChildReads>,
) -> Result<SchedulerOutcome, BatchError> {
    // Look up the hook. No hook -> no batch.
    let hook: &MaterializeChildrenSpec = match template
        .states
        .get(current_state)
        .and_then(|s| s.materialize_children.as_ref())
    {
        Some(h) => h,
        None => return Ok(SchedulerOutcome::NoBatch),
    };

    // A parent that was already running a batch when the child list
    // shipped registers the children it has before this tick registers
    // any new one, so none it already has drops out of its list
    // (DESIGN-parent-child-list.md). `handle_next` does this under the
    // batch lock when the tick starts in a batch state. A tick that only
    // reached this state during its advance holds no lock, so the backfill
    // takes it here; it is never taken when `handle_next` already holds it,
    // because then the backfill has run and the log is on the list.
    let backfilled_events;
    let events: &[Event] = if !crate::cli::child_list::backfill_needed(events) {
        events
    } else {
        let _lock = match backend.lock_state_file(parent_name) {
            Ok(guard) => guard,
            Err(e) => {
                return Ok(SchedulerOutcome::Error {
                    reason: format!(
                        "the parent's children were not registered: its batch lock \
                         couldn't be taken: {}",
                        e
                    ),
                })
            }
        };
        match crate::cli::child_list::backfill_if_needed(backend, parent_name) {
            Ok(crate::cli::child_list::Backfill::NotNeeded) => events,
            Ok(crate::cli::child_list::Backfill::Registered(_)) => {
                match backend.read_events(parent_name) {
                    Ok((_, ev)) => {
                        backfilled_events = ev;
                        &backfilled_events
                    }
                    Err(e) => {
                        return Ok(SchedulerOutcome::Error {
                            reason: format!("failed to read the parent's log: {}", e),
                        })
                    }
                }
            }
            Err(e) => {
                return Ok(SchedulerOutcome::Error {
                    reason: format!("failed to register the parent's children: {}", e),
                })
            }
        }
    };

    // Pull the task list from the latest EvidenceSubmitted event for
    // this state. We walk backward because the latest write wins.
    let field = hook.from_field.as_str();
    let tasks: Vec<TaskEntry> = match extract_tasks(events, current_state, field) {
        Some(list) => list,
        // No evidence yet (or evidence without the task field) — the
        // scheduler has nothing to do. Agents see this as an empty
        // batch view.
        None => {
            // Even with no tasks submitted, flag any on-disk children
            // under this parent as orphan_candidates so callers notice
            // the mismatch instead of seeing an empty no-op.
            let orphan_candidates =
                build_orphan_candidates(backend, parent_name, events, &HashMap::new());
            return Ok(SchedulerOutcome::Scheduled {
                spawned_this_tick: Vec::new(),
                materialized_children: Vec::new(),
                errored: Vec::new(),
                warnings: Vec::new(),
                reclassified_this_tick: false,
                feedback: SchedulerFeedback {
                    entries: BTreeMap::new(),
                    orphan_candidates,
                },
            });
        }
    };

    // Pre-classification repair pass: remove any half-initialised
    // child state files (header, no events) left behind by a crash
    // in the pre-atomic-init code path, and sweep stale `.koto-*.tmp`
    // tempfiles from the parent's directory and each child's
    // directory. Runs BEFORE classification so the repaired state is
    // what classification observes. See Decision 12 Q7.
    // A collected child is finished, so it is never half-initialised, and
    // the repair doesn't read it.
    // Each task's child is read at its registered name, `<parent>.<task>`
    // only before it has one.
    let mut registration = Registration::from_events(events);
    let collected_before_repair = crate::cli::child_list::collected_tasks(events);
    let submitted_child_names: Vec<String> = tasks
        .iter()
        .map(|t| t.name.as_str())
        .filter(|n| !collected_before_repair.contains(*n))
        .map(|n| registration.name_of(parent_name, n))
        .collect();
    let mut tick_reads = TickReads::new(backend, events, &tasks, reads);
    let kept_half_init = repair_half_initialized_children_with(
        backend,
        parent_name,
        &submitted_child_names,
        tick_reads.as_mut(),
    );

    // Build the DAG once per tick. Validated upstream, so build_dag
    // is safe to call unconditionally here.
    let dag = build_dag(&tasks);
    let name_to_task: HashMap<&str, &TaskEntry> =
        tasks.iter().map(|t| (t.name.as_str(), t)).collect();

    // Snapshot the existing children: one read_events per uncollected
    // registered child on the child list, or one backend.list() plus one
    // read_events per child for a log that isn't on it.
    let (mut snapshots, missing) = match snapshot_existing_children(
        backend,
        parent_name,
        events,
        &name_to_task,
        tick_reads.as_ref(),
    ) {
        Ok(s) => s,
        Err(reason) => return Ok(SchedulerOutcome::Error { reason }),
    };
    // The tasks the parent has collected: their outcome is in its own log,
    // and the scheduler doesn't read them again.
    let collected = crate::cli::child_list::collected_tasks(events);

    // Issue #134: augment on-disk snapshots with synthetic entries for
    // children that reached terminal and auto-cleaned. The parent's log
    // carries a `ChildCompleted` event for each such child, and the
    // scheduler must observe the terminal outcome so it does NOT respawn
    // the cleaned-up child on the next tick. On-disk snapshots always
    // win over events (they are fresher — e.g., after a retry respawn).
    //
    // Epoch filter: a ChildCompleted from an earlier epoch's child doesn't
    // count (`child_list::CompletionFilter`).
    let epoch_boundary = crate::cli::child_list::epoch_start_seq(events);
    augment_snapshots_with_child_completed(&mut snapshots, events, &name_to_task, epoch_boundary);

    let failure_policy = hook.failure_policy;

    // Classify every task in topological order so dependency
    // outcomes are known when we classify a downstream task. This is
    // the "current" classification — based on what is on disk right
    // now. Reclassification below compares against the "ideal"
    // classification (what the task SHOULD be given the current
    // upstream outcomes, regardless of what's on disk).
    let mut classifications: HashMap<String, TaskClassification> =
        HashMap::with_capacity(tasks.len());
    for name in &dag.topological_order {
        let task = match name_to_task.get(*name) {
            Some(t) => *t,
            None => continue,
        };
        let c = if missing.contains(task.name.as_str()) {
            TaskClassification::Running
        } else {
            classify_task(task, snapshots.get(*name), &classifications, failure_policy)
        };
        classifications.insert(task.name.clone(), c);
    }

    // Spawn ready tasks and reclassify-and-respawn mismatched
    // children. Per-child accumulation: failures land in `errored`
    // but never halt the tick — subsequent tasks still spawn.
    let mut spawned_this_tick: Vec<String> = Vec::new();
    let mut errored: Vec<TaskSpawnError> = kept_half_init;
    let mut warnings: Vec<SchedulerWarning> = Vec::new();
    let mut cache = TemplateCompileCache::new();
    let mut reclassified_this_tick = false;

    // Resolve the parent's template source dir + submitter cwd once.
    let (template_source_dir, submitter_cwd) = resolution_context(backend, parent_name, events);

    // Probe `template_source_dir.exists()` once per tick (AC5), via the
    // shared core check (`check_template_source_path`) so this call
    // site and the other `template_source_dir` consumers agree on a
    // single definition of "does this recorded directory exist, and on
    // whose machine". The result is threaded through every per-task
    // resolver call so the filesystem syscall is amortized across the
    // whole submission.
    let template_source_status: Option<TemplateSourceStatus> =
        check_template_source_path(template_source_dir.as_deref());
    let template_source_dir_exists: Option<bool> =
        template_source_status.as_ref().map(|s| s.exists);

    // Emit per-tick warnings (MissingTemplateSourceDir /
    // StaleTemplateSourceDir) exactly once, here at the top of the
    // tick, rather than letting the per-task resolver accumulate
    // duplicates. This is the second half of AC5 + AC3.
    emit_template_source_dir_warnings(
        template_source_status.as_ref(),
        submitter_cwd.as_deref(),
        &mut warnings,
    );

    // The parent registers each child before creating it, under the first
    // free name (DESIGN-parent-child-list.md). A task whose latest
    // registration in this epoch has no session behind it reuses that name
    // and id, so a spawn that keeps failing doesn't add a registration every
    // tick; a child removed for a respawn below drops out of this map and
    // gets a fresh id.

    // Running children this tick would have replaced with a skip marker and
    // left alone, by task name, each with what it is kept for.
    let mut kept: HashMap<String, serde_json::Map<String, serde_json::Value>> = HashMap::new();

    // Iterate tasks in topological order so a respawn that updates a
    // downstream's upstream outcome propagates within the same tick.
    for name in dag.topological_order.clone() {
        let task = match name_to_task.get(name) {
            Some(t) => *t,
            None => continue,
        };

        // A missing child is left as it is: the agent resolves it with a
        // retry or a rewind, never the scheduler with a respawn.
        if missing.contains(task.name.as_str()) {
            continue;
        }

        let current_class = classifications
            .get(task.name.as_str())
            .cloned()
            .unwrap_or(TaskClassification::BlockedByDep);

        // Derive the "ideal" classification from current upstream
        // outcomes: what WOULD we classify this task as if no child
        // existed on disk? Compare against the actual on-disk state
        // to detect stale skip markers (upstream recovered) and
        // running children whose upstream flipped to failure.
        let ideal_class = classify_task(task, None, &classifications, failure_policy);

        // Decide whether this child needs to be respawned.
        // - Skipped on disk but upstream now suggests Ready → stale
        //   skip marker, respawn as real child.
        // - Running on disk but upstream now suggests ShouldBeSkipped
        //   → respawn as skip marker.
        // - No other terminal-on-disk triggers reclassification:
        //   terminal Success / Failure stay put.
        let respawn_as = match (&current_class, &ideal_class) {
            (TaskClassification::Skipped, TaskClassification::Ready) => Some(RespawnTarget::Real),
            (TaskClassification::Running, TaskClassification::ShouldBeSkipped) => {
                Some(RespawnTarget::SkipMarker)
            }
            _ => None,
        };

        if let Some(target) = respawn_as {
            // Delete the existing child state file and respawn with
            // the current submission entry. The transient window
            // between delete and re-init is the R8-vacuous
            // `EntryOutcome::Respawning` window — any concurrent
            // submission for the same task name observes `Some(None)`
            // in `existing_children_snapshot` and defers R8.
            let child_name = registration.name_of(parent_name, &task.name);
            // A child at work may hold a question somebody still has to
            // answer. It then stays Running, so the tasks behind it stay
            // blocked, and nothing about it is stored: the next tick asks
            // again. A stale skip marker isn't asked about: kept, it would
            // count as skipped while its task still has to run. A log that is
            // missing a piece doesn't keep the child either: only a `koto next`
            // on it could show the piece, and this child isn't to go on. The
            // removal says on stderr what was missing.
            let mut missing = Vec::new();
            if matches!(target, RespawnTarget::SkipMarker) {
                if let Some(why) = kept_for(backend, &child_name) {
                    kept.insert(task.name.clone(), why);
                    continue;
                }
                let log = crate::session::state_file_name(&child_name);
                let log = backend.session_dir(&child_name).join(log);
                missing = crate::session::lost_piece::describe_in(&log);
            }
            if let Err(e) = backend.cleanup(&child_name) {
                errored.push(TaskSpawnError::new(
                    &child_name,
                    crate::cli::task_spawn_error::SpawnErrorKind::IoError,
                    format!(
                        "the stale child was kept: its removal during reclassification \
                         failed: {}",
                        e
                    ),
                ));
                // Record the spawn_failed outcome and continue with
                // the next task. The next tick will retry.
                classifications.insert(task.name.clone(), TaskClassification::Failure);
                continue;
            }
            crate::session::lost_piece::warn_removed(&child_name, &missing);
            // Drop the stale on-disk snapshot so downstream
            // ready_to_drive computation uses the post-respawn view.
            snapshots.remove(task.name.as_str());
            registration.forget(task.name.as_str());
            reclassified_this_tick = true;

            // Fall through: the classification is updated to the
            // ideal so the spawn path below treats it like a fresh
            // task.
            classifications.insert(
                task.name.clone(),
                match target {
                    RespawnTarget::Real => TaskClassification::Ready,
                    RespawnTarget::SkipMarker => TaskClassification::ShouldBeSkipped,
                },
            );
        }

        // Re-read the classification after possible reclassification
        // override.
        let effective = classifications
            .get(task.name.as_str())
            .cloned()
            .unwrap_or(TaskClassification::BlockedByDep);

        match effective {
            TaskClassification::Ready => {
                spawn_ready_task(
                    backend,
                    parent_name,
                    &mut registration,
                    task,
                    hook,
                    template_source_dir.as_deref(),
                    template_source_dir_exists,
                    submitter_cwd.as_deref(),
                    &mut cache,
                    &mut spawned_this_tick,
                    &mut errored,
                    &mut warnings,
                    &mut classifications,
                );
            }
            TaskClassification::ShouldBeSkipped => {
                spawn_skip_marker_task(
                    backend,
                    parent_name,
                    &mut registration,
                    task,
                    hook,
                    template_source_dir.as_deref(),
                    template_source_dir_exists,
                    submitter_cwd.as_deref(),
                    &mut cache,
                    &mut spawned_this_tick,
                    &mut errored,
                    &mut warnings,
                    &mut classifications,
                );
            }
            _ => {}
        }
    }

    // Sticky coordinator lookup: any child name that a prior
    // `SchedulerRan` event on the parent log observed as a
    // coordinator stays one for the life of the batch.
    let sticky_coordinators = sticky_coordinators_from_log(events);

    // Build materialized_children ledger covering every submitted
    // task, regardless of whether it has a child file on disk.
    let mut materialized_children: Vec<MaterializedChild> = Vec::with_capacity(tasks.len());
    for task in &tasks {
        let name = registration.name_of(parent_name, &task.name);
        let class = classifications
            .get(task.name.as_str())
            .cloned()
            .unwrap_or(TaskClassification::BlockedByDep);
        let task_errored = errored.iter().any(|e| e.task == name);
        let outcome = if task_errored {
            TaskOutcome::SpawnFailed
        } else {
            class.to_outcome()
        };

        // Re-read the child's events once: we need the derived state
        // AND the compiled-template coordinator probe.
        let freshly_spawned = spawned_this_tick.iter().any(|n| n == &name);
        let mut cancelled = false;
        let (state, child_role, subbatch_status) = if freshly_spawned {
            match backend.read_events(&name) {
                Ok((_, evts)) => {
                    let state = derive_state_from_log(&evts);
                    let role = detect_child_role(&evts)
                        .or_else(|| sticky_coordinators.get(&name).copied());
                    let summary = if matches!(role, Some(ChildRole::Coordinator)) {
                        compute_subbatch_status(backend, &name, &evts)
                    } else {
                        None
                    };
                    (state, role, summary)
                }
                Err(_) => (None, sticky_coordinators.get(&name).copied(), None),
            }
        } else if collected.contains(task.name.as_str()) {
            // Collected: its state is in the parent's own record, and its
            // role is the one an earlier tick observed.
            let state = snapshots
                .get(task.name.as_str())
                .map(|s| s.current_state.clone());
            (state, sticky_coordinators.get(&name).copied(), None)
        } else if snapshots.contains_key(task.name.as_str()) {
            let cached = tick_reads.as_ref().and_then(|r| r.events_of(&name));
            let read = match cached {
                Some(evts) => Ok(evts),
                None => backend.read_events(&name).map(|(_, evts)| evts),
            };
            match read {
                Ok(evts) => {
                    cancelled = child_is_cancelled(&evts);
                    let role = detect_child_role(&evts)
                        .or_else(|| sticky_coordinators.get(&name).copied());
                    let summary = if matches!(role, Some(ChildRole::Coordinator)) {
                        compute_subbatch_status(backend, &name, &evts)
                    } else {
                        None
                    };
                    let state = snapshots
                        .get(task.name.as_str())
                        .map(|s| s.current_state.clone());
                    (state, role, summary)
                }
                Err(_) => {
                    let state = snapshots
                        .get(task.name.as_str())
                        .map(|s| s.current_state.clone());
                    (state, sticky_coordinators.get(&name).copied(), None)
                }
            }
        } else {
            // Task not yet spawned — no events to read. Sticky marker
            // still applies in principle (e.g., if the child was
            // respawned but hasn't committed yet), but without a
            // readable template we can't verify.
            (None, sticky_coordinators.get(&name).copied(), None)
        };

        // `ready_to_drive` is the dispatch gate. True iff:
        //   - outcome is not `spawn_failed`, AND
        //   - every `waits_on` entry resolves to a terminal
        //     classification (success / failure / skipped).
        // A child that has not yet been spawned (outcome Pending /
        // Blocked) is never `ready_to_drive: true` even when its
        // deps are terminal — the dispatch gate is for already-on-
        // disk non-terminal children, and a Pending task has no
        // child file for a worker to drive. Nor is a missing child: there is
        // no child at its name to drive.
        let all_deps_terminal = task.waits_on.iter().all(|dep| {
            matches!(
                classifications.get(dep.as_str()),
                Some(
                    TaskClassification::Success
                        | TaskClassification::Failure
                        | TaskClassification::Skipped
                )
            )
        });
        let ready_to_drive = !task_errored
            && matches!(outcome, TaskOutcome::Running)
            && all_deps_terminal
            && !missing.contains(task.name.as_str());

        materialized_children.push(MaterializedChild {
            name,
            task: task.name.clone(),
            outcome,
            state,
            waits_on: task.waits_on.clone(),
            ready_to_drive,
            role: child_role,
            subbatch_status,
            kept: kept.remove(task.name.as_str()),
            cancelled,
        });
    }

    // `reclassified_this_tick` also flips true whenever any task
    // transitioned from not-yet-spawned to spawned in this tick: the
    // classification map was mutated, which is what the flag signals
    // to agents.
    if !spawned_this_tick.is_empty() {
        reclassified_this_tick = true;
    }

    // Build per-entry feedback keyed by short task name. Every
    // submitted entry gets exactly one outcome so agents route on a
    // single pass.
    let feedback_entries = build_feedback_entries(
        &tasks,
        &classifications,
        &snapshots,
        &errored,
        &spawned_this_tick,
        |task| registration.name_of(parent_name, task),
    );
    // Orphans come from the log as this tick left it. A parent with no
    // registrations before this tick is not on the child list in `events`,
    // and listing the store would report a child this tick spawned under a
    // suffixed name (`<parent>.<task>-2`) as an orphan; once this tick has
    // registered a child, read the log again so the list is used.
    let after_registration;
    let orphan_events: &[Event] =
        if registration.registered_this_tick && !crate::cli::child_list::uses_child_list(events) {
            match backend.read_events(parent_name) {
                Ok((_, ev)) => {
                    after_registration = ev;
                    &after_registration
                }
                Err(_) => events,
            }
        } else {
            events
        };
    let orphan_candidates =
        build_orphan_candidates(backend, parent_name, orphan_events, &name_to_task);
    let feedback = SchedulerFeedback {
        entries: feedback_entries,
        orphan_candidates,
    };

    Ok(SchedulerOutcome::Scheduled {
        spawned_this_tick,
        materialized_children,
        errored,
        warnings,
        reclassified_this_tick,
        feedback,
    })
}

/// Construct the per-entry `feedback.entries` map for the current
/// tick. Keys are short task names (what the agent submitted); every
/// entry in `tasks` contributes exactly one [`EntryOutcome`].
fn build_feedback_entries(
    tasks: &[TaskEntry],
    classifications: &HashMap<String, TaskClassification>,
    snapshots: &HashMap<String, ChildSnapshot>,
    errored: &[TaskSpawnError],
    spawned_this_tick: &[String],
    name_of: impl Fn(&str) -> String,
) -> BTreeMap<String, EntryOutcome> {
    let mut out: BTreeMap<String, EntryOutcome> = BTreeMap::new();
    for task in tasks {
        let composed = name_of(&task.name);
        // Per-task spawn error wins: it means the submission was
        // accepted at validation but the scheduler couldn't
        // materialize the child.
        if let Some(err) = errored.iter().find(|e| e.task == composed) {
            let kind_str = match serde_json::to_value(&err.kind) {
                Ok(serde_json::Value::String(s)) => s,
                _ => "io_error".to_string(),
            };
            out.insert(task.name.clone(), EntryOutcome::Errored { kind: kind_str });
            continue;
        }
        // Freshly-spawned children are accepted — report the new
        // child as `Accepted` on the tick that spawned it.
        if spawned_this_tick.iter().any(|n| n == &composed) {
            out.insert(task.name.clone(), EntryOutcome::Accepted);
            continue;
        }
        // Fall back to the classification + on-disk snapshot.
        let class = classifications
            .get(task.name.as_str())
            .cloned()
            .unwrap_or(TaskClassification::BlockedByDep);
        let entry = match (&class, snapshots.get(task.name.as_str())) {
            (TaskClassification::Running, _) => EntryOutcome::AlreadyRunning,
            (TaskClassification::Success, _) => EntryOutcome::AlreadyTerminalSuccess,
            (TaskClassification::Failure, _) => EntryOutcome::AlreadyTerminalFailure,
            (TaskClassification::Skipped, _) => EntryOutcome::AlreadySkipped,
            (TaskClassification::BlockedByDep, _) => EntryOutcome::Blocked {
                waits_on: task.waits_on.clone(),
            },
            // Ready / ShouldBeSkipped without a matching spawn means
            // the scheduler intended to spawn this tick but didn't
            // (e.g., upstream error or same-tick no-op). Fall back to
            // Accepted — the agent's submission reached the scheduler.
            _ => EntryOutcome::Accepted,
        };
        out.insert(task.name.clone(), entry);
    }
    out
}

/// Scan the parent's session backend for its children whose short name is
/// not present in `name_to_task`. These are `orphan_candidates` —
/// children on disk that the current submission dropped by omission.
fn build_orphan_candidates(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    name_to_task: &HashMap<&str, &TaskEntry>,
) -> Vec<OrphanCandidate> {
    if crate::cli::child_list::uses_child_list(events) {
        // On the child list, an orphan is a registered child still held
        // under its registered id whose task the submission dropped. A
        // child registered outside a batch (`koto init --parent`) has no
        // task; it is reported by its short name when it has the batch
        // prefix, as a listing reported it, and not at all otherwise.
        let child_prefix = format!("{}.", parent_name);
        let mut out: Vec<OrphanCandidate> = crate::cli::child_list::registered_children(events)
            .into_iter()
            .filter_map(|c| {
                let short = if crate::cli::child_list::is_unbatched(&c) {
                    c.name.strip_prefix(&child_prefix)?.to_string()
                } else {
                    c.task_name.clone()
                };
                (!name_to_task.contains_key(short.as_str())
                    && crate::cli::child_list::holds_registered(backend, &c))
                .then_some(short)
            })
            .map(|name| OrphanCandidate {
                name,
                reason: "not in current task list".to_string(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        return out;
    }
    let Ok(parent_ids) = crate::cli::child_list::ParentIds::read(backend, parent_name) else {
        return Vec::new();
    };
    let sessions = match backend.list() {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let child_prefix = format!("{}.", parent_name);
    let mut out: Vec<OrphanCandidate> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for info in sessions {
        if info.parent_workflow.as_deref() != Some(parent_name) {
            continue;
        }
        if !info.id.starts_with(&child_prefix) {
            continue;
        }
        let short_name = info.id[child_prefix.len()..].to_string();
        if name_to_task.contains_key(short_name.as_str()) {
            continue;
        }
        if !parent_ids.accept_named(backend, &info.id) {
            continue;
        }
        if !seen.insert(short_name.clone()) {
            continue;
        }
        out.push(OrphanCandidate {
            name: short_name,
            reason: "not in current task list".to_string(),
        });
    }
    // Deterministic ordering for snapshot tests.
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Detect a child's role from its event log.
///
/// Returns `Some(Coordinator)` when the child's compiled template
/// declares at least one state with a `materialize_children` hook —
/// i.e., the child is a two-hat intermediate. Returns `Some(Worker)`
/// when the template has no hook at all; `None` when we cannot read
/// the template (fallback allows sticky_coordinators to fill in).
fn detect_child_role(events: &[Event]) -> Option<ChildRole> {
    let template_path = crate::engine::persistence::recorded_template_path(events)?;
    let bytes = std::fs::read(&template_path).ok()?;
    let compiled: CompiledTemplate = serde_json::from_slice(&bytes).ok()?;
    let has_hook = compiled
        .states
        .values()
        .any(|s| s.materialize_children.is_some());
    Some(if has_hook {
        ChildRole::Coordinator
    } else {
        ChildRole::Worker
    })
}

/// Compute a [`BatchSummary`] for a coordinator child: scan its own
/// submitted task list and latest outcomes from disk. Returns `None`
/// when the child has no submitted tasks yet (i.e., it's a
/// coordinator whose own batch hasn't been primed).
fn compute_subbatch_status(
    backend: &dyn SessionBackend,
    child_name: &str,
    child_events: &[Event],
) -> Option<BatchSummary> {
    // Locate the child's current state so we can look up its own
    // `materialize_children` hook. If the current state has no hook,
    // try any state with a hook that appears in the child's log.
    let current_state = derive_state_from_log(child_events)?;
    let template_path = crate::engine::persistence::recorded_template_path(child_events)?;
    let bytes = std::fs::read(&template_path).ok()?;
    let compiled: CompiledTemplate = serde_json::from_slice(&bytes).ok()?;
    // Prefer the current state's hook; if absent, fall back to any
    // state whose hook was active earlier in the log.
    let hook = compiled
        .states
        .get(&current_state)
        .and_then(|s| s.materialize_children.as_ref())
        .or_else(|| {
            child_events.iter().rev().find_map(|e| match &e.payload {
                EventPayload::EvidenceSubmitted { state, .. } => compiled
                    .states
                    .get(state)
                    .and_then(|s| s.materialize_children.as_ref()),
                _ => None,
            })
        })?;
    let tasks =
        extract_tasks(child_events, &current_state, hook.from_field.as_str()).or_else(|| {
            // Fall back: scan any EvidenceSubmitted event whose state
            // carries the hook.
            child_events.iter().rev().find_map(|e| match &e.payload {
                EventPayload::EvidenceSubmitted { state, fields, .. } => {
                    let has_hook = compiled
                        .states
                        .get(state)
                        .and_then(|s| s.materialize_children.as_ref())
                        .is_some();
                    if !has_hook {
                        return None;
                    }
                    fields
                        .get(hook.from_field.as_str())
                        .and_then(|raw| serde_json::from_value::<Vec<TaskEntry>>(raw.clone()).ok())
                }
                _ => None,
            })
        })?;
    if tasks.is_empty() {
        return Some(BatchSummary {
            success: 0,
            failed: 0,
            skipped: 0,
            pending: 0,
        });
    }
    // Inspect each inner-child's disk state.
    let mut success = 0u32;
    let mut failed = 0u32;
    let mut skipped = 0u32;
    let mut pending = 0u32;
    let inner_names = crate::cli::child_list::registered_names(child_events);
    for task in &tasks {
        let inner_name = crate::cli::child_list::name_for(&inner_names, child_name, &task.name);
        match backend.read_events(&inner_name) {
            Ok((_, evts)) => {
                let Some(cur) = derive_state_from_log(&evts) else {
                    pending += 1;
                    continue;
                };
                match child_state_flags(&evts, &cur) {
                    Some((true, true, _)) => failed += 1,
                    Some((true, _, true)) => skipped += 1,
                    Some((true, false, false)) => success += 1,
                    _ => pending += 1,
                }
            }
            Err(_) => pending += 1,
        }
    }
    Some(BatchSummary {
        success,
        failed,
        skipped,
        pending,
    })
}

/// Walk the parent event log and collect any child name previously
/// observed as a coordinator in a `SchedulerRan` event. The event
/// itself doesn't name coordinator children directly, but since we
/// want the role to be sticky once the first SchedulerRan has
/// appended, we treat the PRESENCE of any prior SchedulerRan event as
/// unlocking the sticky marker — subsequent ticks trust their
/// own per-tick detection. Returns a map from composed child name to
/// latched role. Empty when no prior SchedulerRan exists.
fn sticky_coordinators_from_log(events: &[Event]) -> HashMap<String, ChildRole> {
    // v1 semantics: sticky detection is limited to the current tick's
    // live probe. The map is populated only when a prior SchedulerRan
    // has appended — otherwise returning an empty map preserves the
    // "detect fresh each tick" behavior while keeping the API stable
    // so future releases can carry latched coordinator names on the
    // event payload without changing call sites.
    let _seen_scheduler_ran = events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::SchedulerRan { .. }));
    HashMap::new()
}

/// What keeps the running child `child` from being replaced with a skip
/// marker, as [`MaterializedChild::kept`] carries it, or `None` when it
/// holds nothing: the check `koto session cleanup` refuses by, asked right
/// before the removal. What can't be read keeps the child too.
fn kept_for(
    backend: &dyn SessionBackend,
    child: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let dir = backend.session_dir(child);
    let base = dir.parent().unwrap_or(&dir);
    let orphans = crate::cli::session::question_holds(backend, base, child);
    if !orphans.refuses() {
        return None;
    }
    let message = kept_message(child, &orphans);
    let mut why = crate::cli::session::holds_error(child, &orphans, message);
    // The entry names the child already, and forcing the removal isn't a way
    // on that a parent's answer should offer.
    why.remove("session");
    why.remove("force_command");
    Some(why)
}

/// Why `child` wasn't replaced, and what has to happen before it can be.
fn kept_message(child: &str, orphans: &crate::decisions::questions::Orphans) -> String {
    use crate::decisions::questions::Held;
    use crate::session::hierarchy::{display_text, sanitize};

    let shown = display_text(child);
    let why = format!(
        "child '{shown}' keeps running and wasn't replaced with a skip marker, although a task \
         it waits on failed or was skipped: {}",
        crate::cli::session::holds_reasons(orphans)
    );
    if orphans.holds.iter().any(|h| h.held == Held::PersonAnswer) {
        return format!(
            "{why}. It stays until the child finishes: a person's answer is kept with the \
             session that holds it"
        );
    }
    // The questions held in one of these ways, each once, and whether there
    // is more than one.
    let of = |kinds: &[Held]| -> Option<(String, bool)> {
        let mut ids: Vec<String> = Vec::new();
        for hold in orphans.holds.iter().filter(|h| kinds.contains(&h.held)) {
            let id = sanitize(&hold.identity);
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        (!ids.is_empty()).then(|| (ids.join(" and "), ids.len() > 1))
    };
    let mut once: Vec<String> = Vec::new();
    if let Some((ids, several)) = of(&[Held::Raised, Held::PassUp]) {
        let is = if several { "are" } else { "is" };
        once.push(format!("{ids} {is} answered or withdrawn"));
    }
    if let Some((ids, several)) = of(&[Held::Answer]) {
        // koto reverses a question, never an answer.
        let what = if several {
            format!("each of the questions {ids}")
        } else {
            format!("the question {ids}")
        };
        once.push(format!(
            "{what} is reversed or the session that asked is removed"
        ));
    }
    if let Some((ids, _)) = of(&[Held::ContinuedAnswer]) {
        once.push(format!("the session that raised {ids} is removed"));
    }
    if let Some((ids, _)) = of(&[Held::ContinuedPassUp]) {
        once.push(format!(
            "the session that raised {ids} withdraws it or is removed"
        ));
    }
    if !orphans.unreadable.is_empty() {
        once.push("those decisions can be read and hold nothing".to_string());
    }
    if !orphans.copies.orphaned.is_empty() || orphans.copies.owed.keeps() {
        once.push(orphans.copies.until(child));
    }
    if !orphans.copies.unreadable.is_empty() {
        once.push(
            "a read shows that the child holds no undecided item of a removed child and owes no \
             copy"
                .to_string(),
        );
    }
    let mut text = format!(
        "{why}. Every koto next of the parent checks again, and the child can be replaced once {}",
        once.join(", and ")
    );
    let takes_over = !orphans.copies.orphaned.is_empty();
    if takes_over {
        text.push_str(
            ". An item the child takes over is its own from then on and has to be closed too",
        );
    }
    // Whatever closes a question holds the session it's recorded in by rules
    // of its own, so this names no way of closing one: a list would have to
    // follow every such way there is.
    if takes_over || of(&[Held::Raised, Held::PassUp, Held::ContinuedPassUp]).is_some() {
        text.push_str(
            ". What closes a question can keep the child too when it's recorded in the child \
             itself: a person's answer then does so until the child finishes, so keep driving it",
        );
    }
    text
}

/// Which shape to respawn a reclassified child into.
#[derive(Debug, Clone, Copy)]
enum RespawnTarget {
    /// Spawn the child with its real template at the normal initial
    /// state. Used when a stale skip marker's upstream has since
    /// flipped back to success.
    Real,
    /// Spawn the child directly into its `skipped_marker: true`
    /// terminal. Used when a running child's upstream flipped to
    /// failure.
    SkipMarker,
}

/// On-disk always wins over event — relied on by retry paths that
/// respawn (or leave Rewound) the child on disk after a prior
/// terminal+cleanup.
///
/// Issue #134: add synthetic [`ChildSnapshot`] entries for tasks whose
/// children reached terminal and auto-cleaned. The on-disk listing can
/// no longer see them, but the parent's log carries a `ChildCompleted`
/// event for each one. Without this augmentation the scheduler would
/// classify cleaned-up tasks as "not yet spawned" and respawn them
/// indefinitely.
///
/// Precedence: on-disk wins. If a task already has an on-disk snapshot
/// in `snapshots`, the event is ignored for that task — the on-disk
/// state is fresher (e.g., a post-retry respawn).
///
/// `epoch_boundary_seq`: the seq the current epoch began at
/// ([`crate::cli::child_list::epoch_start_seq`]). A record of a superseded
/// epoch is skipped: on the child list when its id isn't a registration of
/// the current epoch, otherwise when `ev.seq <= seq`.
fn augment_snapshots_with_child_completed(
    snapshots: &mut HashMap<String, ChildSnapshot>,
    events: &[Event],
    name_to_task: &HashMap<&str, &TaskEntry>,
    epoch_boundary_seq: Option<u64>,
) {
    // Latest ChildCompleted per task_name wins. Events are in append
    // order; a simple overwrite keyed by task_name yields that.
    let mut latest: HashMap<String, (TerminalOutcome, String)> = HashMap::new();
    // Records from superseded epochs are skipped: on the child list by the
    // registration's epoch, otherwise by the seq the epoch began at.
    let current = crate::cli::child_list::CompletionFilter::new(events, epoch_boundary_seq);
    for ev in events {
        if let EventPayload::ChildCompleted {
            task_name,
            outcome,
            final_state,
            session_id,
            ..
        } = &ev.payload
        {
            if !current.counts(ev.seq, task_name, session_id.as_deref()) {
                continue;
            }
            latest.insert(task_name.clone(), (*outcome, final_state.clone()));
        }
    }
    for (task_name, (outcome, final_state)) in latest {
        if !name_to_task.contains_key(task_name.as_str()) {
            continue;
        }
        if snapshots.contains_key(&task_name) {
            continue;
        }
        let (failure, skipped_marker) = match outcome {
            TerminalOutcome::Failure => (true, false),
            TerminalOutcome::Skipped => (false, true),
            TerminalOutcome::Success => (false, false),
        };
        snapshots.insert(
            task_name,
            ChildSnapshot {
                current_state: final_state,
                terminal: true,
                failure,
                skipped_marker,
                spawn_entry: None,
            },
        );
    }
}

/// Walk `backend.list()` and return a map from short task name to
/// [`ChildSnapshot`] for every child of `parent_name` that matches a
/// submitted task.
///
/// On the child list only the uncollected registered children are read; a
/// collected one is known from the parent's `child_completed`
/// ([`augment_snapshots_with_child_completed`]). The second map holds the
/// tasks whose registered child is missing (its name holds no session after
/// it was created, or another session): the scheduler neither spawns nor
/// respawns those (DESIGN-parent-child-list.md, Key Interfaces).
#[allow(clippy::type_complexity)]
fn snapshot_existing_children(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    name_to_task: &HashMap<&str, &TaskEntry>,
    tick_reads: Option<&TickReads>,
) -> Result<(HashMap<String, ChildSnapshot>, HashSet<String>), String> {
    use crate::cli::child_list::{self, ChildRead};
    if child_list::uses_child_list(events) {
        let landed = child_list::landed_tasks(events);
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        let mut missing: HashSet<String> = HashSet::new();
        for child in child_list::uncollected_children(events) {
            if !name_to_task.contains_key(child.task_name.as_str()) {
                continue;
            }
            let read = match tick_reads.and_then(|r| r.get(&child.name)) {
                Some(read) => read.clone(),
                None => child_list::read_registered(backend, &child),
            };
            match read {
                ChildRead::Child(_, child_events) => {
                    if let Some(snapshot) = child_snapshot_from_events(&child_events) {
                        snapshots.insert(child.task_name, snapshot);
                    }
                }
                ChildRead::OtherSession => {
                    missing.insert(child.task_name);
                }
                ChildRead::Absent if landed.contains(&child.task_name) => {
                    missing.insert(child.task_name);
                }
                ChildRead::Absent | ChildRead::Unreadable(_) => {}
            }
        }
        return Ok((snapshots, missing));
    }
    let parent_ids = child_list::ParentIds::read(backend, parent_name)
        .map_err(|e| format!("failed to read the parent's log: {}", e))?;
    let sessions = backend
        .list()
        .map_err(|e| format!("failed to list sessions: {}", e))?;
    let child_prefix = format!("{}.", parent_name);
    let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
    for info in sessions {
        if info.parent_workflow.as_deref() != Some(parent_name) {
            continue;
        }
        if !info.id.starts_with(&child_prefix) {
            continue;
        }
        let task_name = info.id[child_prefix.len()..].to_string();
        if !name_to_task.contains_key(task_name.as_str()) {
            continue;
        }
        let (child_header, child_events) = match backend.read_events(&info.id) {
            Ok(x) => x,
            Err(_) => continue,
        };
        if !parent_ids.accept(&child_header) {
            continue;
        }
        if let Some(snapshot) = child_snapshot_from_events(&child_events) {
            snapshots.insert(task_name, snapshot);
        }
    }
    Ok((snapshots, HashSet::new()))
}

/// The scheduler's snapshot of one child from its own log, or `None` when
/// the log has no current state.
fn child_snapshot_from_events(child_events: &[Event]) -> Option<ChildSnapshot> {
    let current = derive_state_from_log(child_events)?;
    let (terminal, failure, skipped_marker) =
        child_state_flags(child_events, &current).unwrap_or((false, false, false));
    let spawn_entry = child_events.iter().find_map(|e| match &e.payload {
        EventPayload::WorkflowInitialized { spawn_entry, .. } => spawn_entry.clone(),
        _ => None,
    });
    Some(ChildSnapshot {
        current_state: current,
        terminal,
        failure,
        skipped_marker,
        spawn_entry,
    })
}

/// What one scheduler tick read of the parent's uncollected registered
/// children, by registered name: one read each, so the half-init repair,
/// the snapshot and the children ledger don't read a child three times.
/// Kept only on the child list; a log off it is read as before.
struct TickReads {
    reads: HashMap<String, crate::cli::child_list::ChildRead>,
}

impl TickReads {
    /// The tick's reads of the uncollected registered children whose task
    /// is in `tasks`, or `None` for a log off the child list. A read in
    /// `handed` is kept when it names the same child and session id the
    /// log registers now; every other child is read once, by name.
    fn new(
        backend: &dyn SessionBackend,
        events: &[Event],
        tasks: &[TaskEntry],
        handed: Option<ChildReads>,
    ) -> Option<Self> {
        use crate::cli::child_list;
        if !child_list::uses_child_list(events) {
            return None;
        }
        let task_names: HashSet<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        let mut handed: HashMap<(String, String), child_list::ChildRead> = handed
            .unwrap_or_default()
            .into_iter()
            .map(|(child, read)| ((child.name, child.session_id), read))
            .collect();
        let mut reads = HashMap::new();
        for child in child_list::uncollected_children(events) {
            if !task_names.contains(child.task_name.as_str()) {
                continue;
            }
            let key = (child.name.clone(), child.session_id.clone());
            let read = match handed.remove(&key) {
                Some(read) => read,
                None => child_list::read_registered(backend, &child),
            };
            reads.insert(child.name, read);
        }
        Some(TickReads { reads })
    }

    /// The read of the child registered at `name`, when the tick has one.
    fn get(&self, name: &str) -> Option<&crate::cli::child_list::ChildRead> {
        self.reads.get(name)
    }

    /// The events of the registered child at `name`, when the tick read it.
    fn events_of(&self, name: &str) -> Option<Vec<Event>> {
        match self.reads.get(name) {
            Some(crate::cli::child_list::ChildRead::Child(_, events)) => Some(events.clone()),
            _ => None,
        }
    }

    /// Record that the child at `name` was removed this tick.
    fn set_absent(&mut self, name: &str) {
        if let Some(read) = self.reads.get_mut(name) {
            *read = crate::cli::child_list::ChildRead::Absent;
        }
    }
}

/// The scheduler's view of the parent's registrations during one tick: the
/// epoch it registers in and the name and id each task's latest
/// registration names, and whether this tick wrote a registration.
struct Registration {
    epoch: u64,
    children: HashMap<String, (String, String)>,
    registered_this_tick: bool,
}

impl Registration {
    /// The parent's registrations of the current epoch, from its log.
    fn from_events(events: &[Event]) -> Self {
        let children = crate::cli::child_list::registered_children(events)
            .into_iter()
            .map(|c| (c.task_name, (c.name, c.session_id)))
            .collect();
        Registration {
            epoch: crate::cli::child_list::current_epoch(events),
            children,
            registered_this_tick: false,
        }
    }

    /// The name `task_name`'s child is held under: its registered name, or
    /// `<parent>.<task>` before it has one.
    fn name_of(&self, parent_name: &str, task_name: &str) -> String {
        match self.children.get(task_name) {
            Some((name, _)) => name.clone(),
            None => format!("{}.{}", parent_name, task_name),
        }
    }

    /// Forget a task's registration, so its next spawn registers afresh.
    fn forget(&mut self, task_name: &str) {
        self.children.remove(task_name);
    }

    /// The name and session id to create `task_name`'s child with. A task
    /// whose latest registration is still in the map reuses it, so a spawn
    /// that keeps failing doesn't add a registration every tick, unless a
    /// session now holds the registered name: that session isn't the child
    /// (the child would have been read), so the task takes a new name. Any
    /// other task takes the first free name ([`free_name`]) and a fresh id,
    /// registered in the parent's log before the child exists.
    ///
    /// [`free_name`]: crate::cli::child_list::free_name
    #[allow(clippy::result_large_err)]
    fn name_and_id_for(
        &mut self,
        backend: &dyn SessionBackend,
        parent_name: &str,
        task_name: &str,
    ) -> Result<(String, String), TaskSpawnError> {
        if let Some((name, id)) = self.children.get(task_name) {
            if !backend.exists(name) {
                return Ok((name.clone(), id.clone()));
            }
        }
        let taken: HashSet<String> = self
            .children
            .iter()
            .filter(|(task, _)| task.as_str() != task_name)
            .map(|(_, (name, _))| name.clone())
            .collect();
        let child_name = crate::cli::child_list::free_name(backend, parent_name, task_name, &taken);
        let id = crate::cli::child_list::mint_and_register(
            backend,
            parent_name,
            self.epoch,
            &child_name,
            task_name,
        )
        .map_err(|e| {
            TaskSpawnError::new(
                &child_name,
                crate::cli::task_spawn_error::SpawnErrorKind::IoError,
                format!(
                    "the child was not created: registering it in the parent's log failed: {}",
                    e
                ),
            )
        })?;
        self.registered_this_tick = true;
        self.children
            .insert(task_name.to_string(), (child_name.clone(), id.clone()));
        Ok((child_name, id))
    }
}

/// Spawn a freshly-classified `Ready` task. Updates the classification
/// map to `Running` on success or `Failure` on error so downstream
/// ready/blocked decisions are consistent within the same tick.
#[allow(clippy::too_many_arguments)]
fn spawn_ready_task(
    backend: &dyn SessionBackend,
    parent_name: &str,
    registration: &mut Registration,
    task: &TaskEntry,
    hook: &MaterializeChildrenSpec,
    template_source_dir: Option<&std::path::Path>,
    template_source_dir_exists: Option<bool>,
    submitter_cwd: Option<&std::path::Path>,
    cache: &mut TemplateCompileCache,
    spawned_this_tick: &mut Vec<String>,
    errored: &mut Vec<TaskSpawnError>,
    warnings: &mut Vec<SchedulerWarning>,
    classifications: &mut HashMap<String, TaskClassification>,
) {
    let raw_template = task
        .template
        .clone()
        .unwrap_or_else(|| hook.default_template.clone());
    let resolution = crate::engine::path_resolution::resolve_template_path_with_base_status(
        &raw_template,
        template_source_dir,
        template_source_dir_exists,
        submitter_cwd,
    );
    accumulate_resolution_warnings(&resolution.warnings, warnings);

    let vars = vars_to_cli_args(&task.vars);
    let snapshot = build_spawn_entry_snapshot(task, &raw_template);
    let template_source = template_source_of(task.template.as_ref());
    let child = registration.name_of(parent_name, &task.name);
    if let Err(msg) = crate::cli::init_child::refuse_session_template(&child, &resolution.resolved)
    {
        errored.push(enrich_spawn_error(
            TaskSpawnError::new(
                child,
                crate::cli::task_spawn_error::SpawnErrorKind::TemplateNotFound,
                msg,
            ),
            canonical_paths_tried(
                &raw_template,
                template_source_dir,
                template_source_dir_exists,
                submitter_cwd,
            ),
            template_source,
        ));
        classifications.insert(task.name.clone(), TaskClassification::Failure);
        return;
    }

    let (child_name, session_id) =
        match registration.name_and_id_for(backend, parent_name, &task.name) {
            Ok(chosen) => chosen,
            Err(err) => {
                errored.push(err);
                classifications.insert(task.name.clone(), TaskClassification::Failure);
                return;
            }
        };
    match crate::cli::init_child::init_child_from_parent_with_id(
        backend,
        Some(parent_name),
        &child_name,
        &resolution.resolved,
        &vars,
        cache,
        Some(snapshot),
        &session_id,
    ) {
        Ok(()) => {
            spawned_this_tick.push(child_name);
            classifications.insert(task.name.clone(), TaskClassification::Running);
        }
        Err(err) => {
            let paths_tried = canonical_paths_tried(
                &raw_template,
                template_source_dir,
                template_source_dir_exists,
                submitter_cwd,
            );
            errored.push(enrich_spawn_error(err, paths_tried, template_source));
            classifications.insert(task.name.clone(), TaskClassification::Failure);
        }
    }
}

/// Spawn a `ShouldBeSkipped` task directly into its terminal
/// `skipped_marker: true` state. Requires compiling the child template
/// to find the skipped-marker state name — that happens via
/// [`find_skipped_state_name`].
#[allow(clippy::too_many_arguments)]
fn spawn_skip_marker_task(
    backend: &dyn SessionBackend,
    parent_name: &str,
    registration: &mut Registration,
    task: &TaskEntry,
    hook: &MaterializeChildrenSpec,
    template_source_dir: Option<&std::path::Path>,
    template_source_dir_exists: Option<bool>,
    submitter_cwd: Option<&std::path::Path>,
    cache: &mut TemplateCompileCache,
    spawned_this_tick: &mut Vec<String>,
    errored: &mut Vec<TaskSpawnError>,
    warnings: &mut Vec<SchedulerWarning>,
    classifications: &mut HashMap<String, TaskClassification>,
) {
    let raw_template = task
        .template
        .clone()
        .unwrap_or_else(|| hook.default_template.clone());
    let resolution = crate::engine::path_resolution::resolve_template_path_with_base_status(
        &raw_template,
        template_source_dir,
        template_source_dir_exists,
        submitter_cwd,
    );
    accumulate_resolution_warnings(&resolution.warnings, warnings);

    let template_source = template_source_of(task.template.as_ref());
    let paths_tried = canonical_paths_tried(
        &raw_template,
        template_source_dir,
        template_source_dir_exists,
        submitter_cwd,
    );
    let child = registration.name_of(parent_name, &task.name);
    let skipped_state = match find_skipped_state_name(&child, &resolution.resolved) {
        Ok(name) => name,
        Err(msg) => {
            let base_err = TaskSpawnError::new(
                child,
                crate::cli::task_spawn_error::SpawnErrorKind::TemplateCompileFailed,
                msg,
            );
            errored.push(enrich_spawn_error(
                base_err,
                paths_tried.clone(),
                template_source.clone(),
            ));
            classifications.insert(task.name.clone(), TaskClassification::Failure);
            return;
        }
    };

    let vars = vars_to_cli_args(&task.vars);
    let snapshot = build_spawn_entry_snapshot(task, &raw_template);

    let (child_name, session_id) =
        match registration.name_and_id_for(backend, parent_name, &task.name) {
            Ok(chosen) => chosen,
            Err(err) => {
                errored.push(err);
                classifications.insert(task.name.clone(), TaskClassification::Failure);
                return;
            }
        };
    match crate::cli::init_child::init_child_as_skip_marker_from_parent_with_id(
        backend,
        Some(parent_name),
        &child_name,
        &resolution.resolved,
        &vars,
        cache,
        Some(snapshot),
        &skipped_state,
        &session_id,
    ) {
        Ok(()) => {
            spawned_this_tick.push(child_name);
            classifications.insert(task.name.clone(), TaskClassification::Skipped);
        }
        Err(err) => {
            errored.push(enrich_spawn_error(err, paths_tried, template_source));
            classifications.insert(task.name.clone(), TaskClassification::Failure);
        }
    }
}

/// Compile the child template at `template_path` (via the on-disk
/// cache) and return the name of a state declaring `skipped_marker:
/// true`. F5 guarantees at least one such state exists on any
/// batch-eligible child template; if none is found, return an error
/// message the caller surfaces as `TaskSpawnError`.
fn find_skipped_state_name(child: &str, template_path: &std::path::Path) -> Result<String, String> {
    crate::cli::init_child::refuse_session_template(child, template_path)?;
    let canonical = std::fs::canonicalize(template_path).map_err(|e| {
        format!(
            "failed to resolve template {}: {}",
            template_path.display(),
            e
        )
    })?;
    let (cache_path, _) = crate::cache::compile_cached(&canonical, false)
        .map_err(|e| format!("failed to compile template {}: {}", canonical.display(), e))?;
    let bytes = std::fs::read(&cache_path).map_err(|e| {
        format!(
            "failed to read compiled template {}: {}",
            cache_path.display(),
            e
        )
    })?;
    let compiled: CompiledTemplate = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "failed to parse compiled template {}: {}",
            cache_path.display(),
            e
        )
    })?;
    for (name, state) in &compiled.states {
        if state.terminal && state.skipped_marker {
            return Ok(name.clone());
        }
    }
    Err(format!(
        "template {} has no terminal state with `skipped_marker: true` (F5 violation)",
        canonical.display()
    ))
}

/// Build the `spawn_entry` snapshot recorded on a child's
/// `WorkflowInitialized` event. The stored template string is the raw
/// submitted path (or inherited default), not the resolved absolute
/// path, matching Decision 10's canonical-form rule.
fn build_spawn_entry_snapshot(task: &TaskEntry, raw_template: &str) -> SpawnEntrySnapshot {
    let mut vars_map: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for (k, v) in &task.vars {
        vars_map.insert(k.clone(), v.clone());
    }
    SpawnEntrySnapshot::new(raw_template.to_string(), vars_map, task.waits_on.clone())
}

/// Dedup `MissingTemplateSourceDir` and `StaleTemplateSourceDir`
/// (both per-tick warnings, not per-task) and append the remaining
/// warnings verbatim.
///
/// Retained as a narrow safety net in case a per-task resolver call
/// still produces one of these warnings (e.g., absolute-target
/// oddities). Under normal operation
/// [`emit_template_source_dir_warnings`] has already pushed the
/// single per-tick warning before any per-task call runs.
fn accumulate_resolution_warnings(
    resolution_warnings: &[SchedulerWarning],
    warnings: &mut Vec<SchedulerWarning>,
) {
    for w in resolution_warnings {
        if matches!(w, SchedulerWarning::MissingTemplateSourceDir)
            && warnings
                .iter()
                .any(|existing| matches!(existing, SchedulerWarning::MissingTemplateSourceDir))
        {
            continue;
        }
        if let SchedulerWarning::StaleTemplateSourceDir { path, .. } = w {
            if warnings.iter().any(|existing| {
                matches!(
                    existing,
                    SchedulerWarning::StaleTemplateSourceDir { path: p, .. } if p == path
                )
            }) {
                continue;
            }
        }
        warnings.push(w.clone());
    }
}

/// Emit per-tick path-resolution warnings based on the single
/// `template_source_dir` status computed at the top of the tick via
/// [`check_template_source_path`]. Issue #21 AC3 + AC5.
///
/// - `template_source_status == None` →
///   [`SchedulerWarning::MissingTemplateSourceDir`]. Pre-feature
///   state files carry no base directory; the resolver silently falls
///   through to `submitter_cwd`, and agents see one warning per tick
///   telling them why. `check_template_source_path` only returns
///   `None` when it was given no path to check, so this arm fires
///   exactly when `template_source_dir` itself is `None`.
/// - `template_source_status == Some(status)` but `!status.exists` →
///   [`SchedulerWarning::StaleTemplateSourceDir`]. Cross-machine
///   migration left the path behind; emit once with the recorded
///   base, the machine identifier the shared check attached, and the
///   directory the scheduler is actually using (typically
///   `submitter_cwd`, or the recorded base as a best-effort when
///   `submitter_cwd` is absent).
/// - Otherwise (base is live) no warning is emitted here.
fn emit_template_source_dir_warnings(
    template_source_status: Option<&TemplateSourceStatus>,
    submitter_cwd: Option<&std::path::Path>,
    warnings: &mut Vec<SchedulerWarning>,
) {
    match template_source_status {
        None => {
            warnings.push(SchedulerWarning::MissingTemplateSourceDir);
        }
        Some(status) => {
            if !status.exists {
                let fallback = submitter_cwd
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| status.path.clone());
                warnings.push(SchedulerWarning::StaleTemplateSourceDir {
                    path: status.path.to_string_lossy().into_owned(),
                    machine_id: status.machine_id.clone(),
                    falling_back_to: fallback,
                });
            }
        }
    }
}

/// Classify whether a task's template path came from an agent
/// override or was inherited from the hook's `default_template`.
///
/// Callers pass the task's `template` field directly — `Some` means
/// the submission carried an explicit path, `None` means the hook
/// default was used.
fn template_source_of(
    task_template: Option<&String>,
) -> crate::cli::task_spawn_error::TemplateSource {
    if task_template.is_some() {
        crate::cli::task_spawn_error::TemplateSource::Override
    } else {
        crate::cli::task_spawn_error::TemplateSource::Default
    }
}

/// Enrich a per-task spawn error with the path-resolution context
/// the scheduler knows about (canonicalized `paths_tried` and the
/// `template_source` discriminator). The caller supplies the context
/// explicitly so this helper can stay side-effect free.
fn enrich_spawn_error(
    mut err: TaskSpawnError,
    paths_tried: Vec<String>,
    template_source: crate::cli::task_spawn_error::TemplateSource,
) -> TaskSpawnError {
    if !paths_tried.is_empty() && err.paths_tried.is_none() {
        err.paths_tried = Some(paths_tried);
    }
    if err.template_source.is_none() {
        err.template_source = Some(template_source);
    }
    err
}

/// Compute the canonicalized `paths_tried` list for a task's raw
/// template string, stringifying via `to_string_lossy` for JSON
/// emission. Delegates to
/// [`crate::engine::path_resolution::candidate_paths`] so the
/// canonicalization rules live alongside the resolver itself.
fn canonical_paths_tried(
    raw_template: &str,
    template_source_dir: Option<&std::path::Path>,
    template_source_dir_exists: Option<bool>,
    submitter_cwd: Option<&std::path::Path>,
) -> Vec<String> {
    crate::engine::path_resolution::candidate_paths(
        raw_template,
        template_source_dir,
        template_source_dir_exists,
        submitter_cwd,
    )
    .into_iter()
    .map(|p| p.to_string_lossy().into_owned())
    .collect()
}

// --------- Helpers ---------------------------------------------------

/// Parse the task list from the latest `EvidenceSubmitted` event for
/// `state` whose fields contain `field`. Returns `None` when no such
/// event is found.
/// Extract the task list from the latest `EvidenceSubmitted` event for
/// the given state and field. Ignores events at or before the last
/// `Rewound`, whether or not it opened an epoch: a rewound parent submits
/// its task list again, and until it does the scheduler spawns and
/// reclassifies nothing. The children themselves stay current unless the
/// rewind opened an epoch (`child_list::epoch_start_seq`).
fn extract_tasks(events: &[Event], state: &str, field: &str) -> Option<Vec<TaskEntry>> {
    let boundary = events
        .iter()
        .rev()
        .find(|e| matches!(e.payload, EventPayload::Rewound { .. }))
        .map_or(0, |e| e.seq);
    for event in events.iter().rev() {
        if event.seq <= boundary {
            // All remaining events are from a prior epoch — stop.
            break;
        }
        if let EventPayload::EvidenceSubmitted {
            state: s, fields, ..
        } = &event.payload
        {
            if s != state {
                continue;
            }
            if let Some(raw) = fields.get(field) {
                // The engine validates the field at accept time, but
                // the runtime shape is `Vec<TaskEntry>` — deserialize
                // from the JSON value.
                return serde_json::from_value::<Vec<TaskEntry>>(raw.clone()).ok();
            }
        }
    }
    None
}

/// Whether a child's run was ended by `koto cancel`, so it counts as failed
/// although its state isn't a terminal one (koto#1380). `koto next` refuses a
/// session with a cancel in its log, also after a rewind, so a cancel
/// anywhere in the log counts.
///
/// Two cancels don't: one that names a successor (`replaced_by`), which an
/// older koto wrote when a run was replaced, since the work goes on in the
/// successor and the tasks behind the child mustn't be skipped, and one on a
/// child that has recorded a result for its current arrival and so had
/// already finished.
pub(crate) fn child_is_cancelled(events: &[Event]) -> bool {
    events.iter().any(|e| {
        matches!(
            e.payload,
            EventPayload::WorkflowCancelled {
                replaced_by: None,
                ..
            }
        )
    }) && crate::engine::terminal_result::recorded_result_for_current_arrival(events).is_none()
}

/// Read back the terminal / failure / skipped_marker flags for a
/// child's current state. The child's compiled template lives under
/// the path recorded on its `WorkflowInitialized` event.
///
/// A cancelled child ([`child_is_cancelled`]) is terminal and failed
/// whatever its state, which its log says without the template.
pub(crate) fn child_state_flags(
    events: &[Event],
    current_state: &str,
) -> Option<(bool, bool, bool)> {
    if child_is_cancelled(events) {
        return Some((true, true, false));
    }
    let template_path = crate::engine::persistence::recorded_template_path(events)?;
    let bytes = std::fs::read(&template_path).ok()?;
    let compiled: CompiledTemplate = serde_json::from_slice(&bytes).ok()?;
    let state = compiled.states.get(current_state)?;
    Some((state.terminal, state.failure, state.skipped_marker))
}

/// Derive the `template_source_dir` and latest `submitter_cwd` for
/// the parent. Returns `(base, cwd)`; either can be `None`. The base
/// directory comes from the parent's state-file header; the cwd
/// comes from the latest `EvidenceSubmitted` event.
fn resolution_context(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
) -> (Option<PathBuf>, Option<PathBuf>) {
    let base = backend
        .read_events(parent_name)
        .ok()
        .and_then(|(header, _)| header.template_source_dir.clone());
    let cwd = events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::EvidenceSubmitted { submitter_cwd, .. } => submitter_cwd.clone(),
        _ => None,
    });
    (base, cwd)
}

/// Convert a task entry's `vars` map into the `KEY=VALUE` CLI-arg
/// form expected by [`crate::cli::init_child_from_parent`]. Values
/// are stringified via `to_string` so objects/arrays serialize to
/// their JSON representation.
fn vars_to_cli_args(vars: &BTreeMap<String, serde_json::Value>) -> Vec<String> {
    vars.iter()
        .map(|(k, v)| {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{}={}", k, s)
        })
        .collect()
}

/// Public helper: does this parent state trigger the batch scheduler?
/// Wired into `state_is_batch_scoped` so the advisory flock is taken
/// for states that materialize children.
pub(crate) fn state_has_materialize_children(
    compiled: &CompiledTemplate,
    state_name: &str,
) -> bool {
    compiled
        .states
        .get(state_name)
        .and_then(|s| s.materialize_children.as_ref())
        .is_some()
}

/// Build the `existing_children_snapshot` map for
/// [`crate::engine::batch_validation::validate_batch_submission`].
///
/// The returned map keys short task names (what the agent submitted, not
/// the composed `<parent>.<task>` workflow name) to the `spawn_entry`
/// snapshot recorded on the child's `WorkflowInitialized` event when the
/// child exists on disk:
///
/// - `Some(Some(snapshot))` — child exists and carries a canonical-form
///   `spawn_entry`; R8 compares the submission against it.
/// - `Some(None)` — child exists but has no `spawn_entry` (pre-feature
///   or mid-respawn window). R8 treats this as vacuously satisfied.
/// - key absent — child has never been spawned; R8 does not apply.
///
/// Note: `backend.list()` is `O(total sessions on backend)`, not
/// `O(children)`. Under `CloudBackend` this becomes a cross-host
/// metadata listing. Acceptable for v1; revisit when batch scale tests
/// land.
pub(crate) fn build_existing_children_snapshot(
    backend: &dyn SessionBackend,
    parent_name: &str,
) -> HashMap<String, Option<SpawnEntrySnapshot>> {
    let mut snapshot: HashMap<String, Option<SpawnEntrySnapshot>> = HashMap::new();
    // The caller has just read the parent's log; with none to read there is
    // no telling whose children these are.
    let Ok((parent_header, parent_events)) = backend.read_events(parent_name) else {
        return snapshot;
    };
    if crate::cli::child_list::uses_child_list(&parent_events) {
        for child in crate::cli::child_list::registered_children(&parent_events) {
            match crate::cli::child_list::read_registered(backend, &child) {
                crate::cli::child_list::ChildRead::Child(_, child_events) => {
                    let spawn_entry = child_events.iter().find_map(|e| match &e.payload {
                        EventPayload::WorkflowInitialized { spawn_entry, .. } => {
                            spawn_entry.clone()
                        }
                        _ => None,
                    });
                    snapshot.insert(child.task_name, spawn_entry);
                }
                crate::cli::child_list::ChildRead::Unreadable(_) => {
                    snapshot.insert(child.task_name, None);
                }
                crate::cli::child_list::ChildRead::Absent
                | crate::cli::child_list::ChildRead::OtherSession => {}
            }
        }
        return snapshot;
    }
    let parent_ids = crate::cli::child_list::ParentIds::of(&parent_header, &parent_events);
    let sessions = match backend.list() {
        Ok(s) => s,
        Err(_) => return snapshot,
    };
    let child_prefix = format!("{}.", parent_name);
    for info in sessions {
        if info.parent_workflow.as_deref() != Some(parent_name) {
            continue;
        }
        if !info.id.starts_with(&child_prefix) {
            continue;
        }
        let task_name = info.id[child_prefix.len()..].to_string();
        let (child_header, child_events) = match backend.read_events(&info.id) {
            Ok(x) => x,
            Err(_) => {
                // Child exists on disk but we can't read it. Record the
                // name with no spawn_entry so R8 is vacuous rather than
                // silently skipping the entry.
                snapshot.insert(task_name, None);
                continue;
            }
        };
        if !parent_ids.accept(&child_header) {
            continue;
        }
        let spawn_entry = child_events.iter().find_map(|e| match &e.payload {
            EventPayload::WorkflowInitialized { spawn_entry, .. } => spawn_entry.clone(),
            _ => None,
        });
        snapshot.insert(task_name, spawn_entry);
    }
    snapshot
}

// --------- children-complete gate output -----------------------------

/// The `reason` and the `reason_source` of a cancelled child's gate entry.
const CANCELLED_REASON: &str = "cancelled";

/// Per-child entry in the extended `children-complete` gate output.
///
/// Carries the outcome enum, derived attribution fields, and
/// `reason_source` projection that agents use to route on batch
/// outcomes. See DESIGN-batch-child-spawning.md Decision 5 and the
/// `reason_source` projection section for the full schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChildGateEntry {
    /// Full composed workflow name (`<parent>.<task>`).
    pub name: String,
    /// Current state of the child on disk, or empty when the task has
    /// not yet been spawned.
    pub state: String,
    /// True when the child's current state is terminal, or the child was
    /// cancelled.
    pub complete: bool,
    /// Per-child outcome. Matches [`TaskOutcome`] serialization: one of
    /// `success | failure | skipped | pending | blocked | spawn_failed`.
    pub outcome: TaskOutcome,
    /// Name of the failure state a failed child ended in. Omitted for
    /// non-failed outcomes, and for a cancelled child, which ended in none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_mode: Option<String>,
    /// Why a failed child failed: the `failure_reason` recorded with the
    /// child's result on its terminal tick (see
    /// [`crate::engine::terminal_result::failure_reason_for_current_run`]),
    /// or else its state name, with `reason_source` saying which. For a
    /// cancelled child it is `cancelled`. It is the field `koto status` has
    /// always shown for a failed task, so the gate output,
    /// `batch_final_view` and the status batch view share one shape.
    /// Omitted for non-failed outcomes. A view frozen before this field
    /// existed gains the state name on read through
    /// [`BatchFinalView::from_gate_output`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Direct upstream blocker name for skipped children. Omitted when
    /// not skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_because: Option<String>,
    /// Non-terminal `waits_on` entries that are keeping a blocked
    /// child from spawning. Omitted when not blocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<Vec<String>>,
    /// Full attribution path for skipped children — unique failed
    /// ancestors in topological order (closest-first, root-failure
    /// last). Empty when not skipped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_because_chain: Vec<String>,
    /// Source of the failure/skip `reason` projection. One of
    /// `failure_reason | state_name | cancelled | skipped | not_spawned`.
    /// Omitted for successful or non-terminal children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_source: Option<String>,
    /// The child's auto-promoted result, inlined at the converge point
    /// so a parent reads it without opening the child's log
    /// (DESIGN-request-store-converge.md Decision 3 / 4).
    ///
    /// Walking-skeleton scope (Issue 1): read from the parent's own
    /// `ChildCompleted.result`. Omitted when the child carries no
    /// promoted result (e.g. a pre-feature parent log).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<WorkflowResult>,
}

/// Snapshot of the `children-complete` gate output captured at the
/// moment a batch finalizes (Issue #17 / DESIGN Decision 13).
///
/// Emitted as the `view` payload of a `BatchFinalized` event so that
/// subsequent `koto status` reads and terminal `done` responses can
/// replay the final batch shape even after the parent transitions
/// past its batched state.
///
/// The field set mirrors the JSON produced by
/// [`build_children_complete_output`] — aggregate counts, derived
/// booleans, and the per-child ledger — so agents reading the stored
/// view see exactly what the gate reported at finalization time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BatchFinalView {
    /// Total number of submitted tasks.
    pub total: usize,
    /// Number of children in a terminal state (success + failed +
    /// skipped).
    pub completed: usize,
    /// Number of pending children (spawned-but-not-terminal or
    /// not-yet-spawned).
    pub pending: usize,
    /// Number of children in terminal-success state.
    pub success: usize,
    /// Number of children in terminal-failure state.
    pub failed: usize,
    /// Number of children carrying `skipped_marker` in their terminal
    /// state.
    pub skipped: usize,
    /// Number of children whose dependencies are not yet terminal.
    pub blocked: usize,
    /// Number of children whose spawn failed during the scheduler tick.
    pub spawn_failed: usize,
    /// `true` when every submitted task reached a terminal outcome.
    pub all_complete: bool,
    /// `true` when every submitted task succeeded.
    pub all_success: bool,
    /// `true` when at least one child failed.
    pub any_failed: bool,
    /// `true` when at least one child was skipped.
    pub any_skipped: bool,
    /// `true` when at least one child failed to spawn.
    pub any_spawn_failed: bool,
    /// Convenience disjunction of `any_failed | any_skipped |
    /// any_spawn_failed`.
    pub needs_attention: bool,
    /// Per-child ledger frozen at finalization time.
    pub children: Vec<ChildGateEntry>,
}

impl BatchFinalView {
    /// Construct a `BatchFinalView` from the JSON value produced by
    /// [`build_children_complete_output`]. Returns `None` when the
    /// shape does not match (e.g., the gate reported an `error`
    /// outcome). Used at `BatchFinalized` append time to freeze the
    /// live gate output into a serializable payload, and again whenever a
    /// frozen view is read, where it also brings a view frozen by an older
    /// koto up to the current shape (a failed child's `reason`).
    pub fn from_gate_output(value: &serde_json::Value) -> Option<Self> {
        let obj = value.as_object()?;
        let children_val = obj.get("children")?;
        let mut children: Vec<ChildGateEntry> =
            serde_json::from_value(children_val.clone()).ok()?;
        // A view frozen before failed children carried `reason` has only
        // `failure_mode`; give it the same `reason` a fresh view has.
        for child in &mut children {
            if child.outcome == TaskOutcome::Failure && child.reason.is_none() {
                child.reason = child.failure_mode.clone();
            }
        }
        Some(BatchFinalView {
            total: obj.get("total").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            completed: obj.get("completed").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            pending: obj.get("pending").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            success: obj.get("success").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            failed: obj.get("failed").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            skipped: obj.get("skipped").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            blocked: obj.get("blocked").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
            spawn_failed: obj
                .get("spawn_failed")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize,
            all_complete: obj
                .get("all_complete")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            all_success: obj
                .get("all_success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            any_failed: obj
                .get("any_failed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            any_skipped: obj
                .get("any_skipped")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            any_spawn_failed: obj
                .get("any_spawn_failed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            needs_attention: obj
                .get("needs_attention")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            children,
        })
    }
}

/// One child the `children-complete` gate reads: its session name, its task
/// name, and its events, `None` when it exists but couldn't be read.
type GateCandidate = (String, String, Option<Vec<Event>>);

/// What the collection read of each uncollected child, handed to the gate.
pub type ChildReads = Vec<(
    crate::cli::child_list::RegisteredChild,
    crate::cli::child_list::ChildRead,
)>;

/// What the `children-complete` gate read of a parent's children.
#[derive(Default)]
struct GateCandidates {
    /// The children read, as [`GateCandidate`]s.
    read: Vec<GateCandidate>,
    /// Registered children whose name holds no session, or a session with
    /// another id: `(task name, registered name)`.
    missing: Vec<(String, String)>,
    /// The names of registered children that exist and couldn't be read.
    unreadable: HashSet<String>,
    /// The names of missing children that finished and were removed before
    /// the parent recorded their result (`result_lost`).
    lost: HashSet<String>,
}

/// The children the `children-complete` gate reads.
///
/// A parent whose log holds the child list reads only its registered,
/// uncollected children of the current epoch, by name, and keeps only those
/// whose header carries the registered id (DESIGN-parent-child-list.md). A
/// collected child is known from the parent's own `child_completed` and is
/// not read. `reads` hands over what the advance's collection already read,
/// so no child is read twice in one advance. Any other parent lists the
/// store and keeps each session whose header names it, by name and by one
/// of its [`crate::cli::child_list::ParentIds`].
fn gate_child_candidates(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    name_filter: Option<&str>,
    reads: Option<ChildReads>,
) -> anyhow::Result<GateCandidates> {
    use crate::cli::child_list::{self, ChildRead};
    let passes_filter = |id: &str| name_filter.is_none_or(|f| id.starts_with(f));
    if child_list::uses_child_list(events) {
        let reads = match reads {
            Some(r) => r,
            None => child_list::uncollected_children(events)
                .into_iter()
                .filter(|c| passes_filter(&c.name))
                .map(|c| {
                    let read = child_list::read_registered(backend, &c);
                    (c, read)
                })
                .collect(),
        };
        let landed = child_list::landed_tasks(events);
        let mut out = GateCandidates::default();
        for (child, read) in reads {
            if !passes_filter(&child.name) {
                continue;
            }
            match read {
                ChildRead::Child(_, child_events) => {
                    out.read
                        .push((child.name, child.task_name, Some(child_events)));
                }
                ChildRead::Unreadable(_) => {
                    out.unreadable.insert(child.name.clone());
                    out.read.push((child.name, child.task_name, None));
                }
                // The name holds another session: whatever it is, it isn't
                // this child, and the child can't be created there.
                ChildRead::OtherSession => out.missing.push((child.task_name, child.name)),
                // No session at the name: missing once the child is known to
                // have been created, otherwise a spawn that never landed,
                // which the scheduler retries.
                // A child cleanup removed before the parent could record it
                // left an uncollected record under its registered id.
                ChildRead::Absent => {
                    if removed_uncollected(backend, &child) {
                        out.lost.insert(child.name.clone());
                        out.missing.push((child.task_name, child.name));
                    } else if landed.contains(&child.task_name) {
                        out.missing.push((child.task_name, child.name));
                    }
                }
            }
        }
        return Ok(out);
    }
    let parent_ids = child_list::ParentIds::read(backend, parent_name)?;
    let child_prefix = format!("{}.", parent_name);
    let mut out = GateCandidates::default();
    for info in backend.list()? {
        if info.parent_workflow.as_deref() != Some(parent_name) {
            continue;
        }
        if !passes_filter(&info.id) {
            continue;
        }
        let task_name = match info.id.strip_prefix(&child_prefix) {
            Some(rest) => rest.to_string(),
            None => info.id.clone(),
        };
        let read = match backend.read_events(&info.id) {
            Ok((header, _)) if !parent_ids.accept(&header) => continue,
            Ok((_, child_events)) => Some(child_events),
            // Its log can't be read; its header may still name another parent.
            Err(_) if !parent_ids.accept_named(backend, &info.id) => continue,
            Err(_) => None,
        };
        out.read.push((info.id, task_name, read));
    }
    Ok(out)
}

/// True when `koto session cleanup` removed `child` finished and
/// uncollected: an uncollected record at its name carries its registered id.
fn removed_uncollected(
    backend: &dyn SessionBackend,
    child: &crate::cli::child_list::RegisteredChild,
) -> bool {
    let session_dir = backend.session_dir(&child.name);
    let Some(base) = crate::session::finished::base_of(&session_dir) else {
        return false;
    };
    matches!(
        crate::session::uncollected::read(base, &child.name),
        Ok(Some(r)) if r.session_id == child.session_id
    )
}

/// Build the extended `children-complete` gate output.
///
/// Classifies every submitted task (via the `materialize_children`
/// hook) plus any on-disk child that matches the `parent.` prefix, then
/// assembles the aggregate counts, derived booleans, and per-child
/// entries. Returns a `serde_json::Value` ready to splice into the
/// gate `output` field.
///
/// When the current state carries no `materialize_children` hook,
/// falls back to the legacy shape: every on-disk child is classified
/// from its template's `terminal` flag alone.
#[allow(clippy::too_many_arguments)]
pub fn build_children_complete_output(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    template: &CompiledTemplate,
    current_state: &str,
    name_filter: Option<&str>,
) -> (bool, serde_json::Value) {
    build_children_complete_output_with(
        backend,
        parent_name,
        events,
        template,
        current_state,
        name_filter,
        None,
    )
}

/// [`build_children_complete_output`], given the reads the advance's
/// collection already made of the parent's uncollected children
/// ([`crate::cli::child_list::collect`]), so the gate reads none of them
/// again. `None` reads them here.
#[allow(clippy::too_many_arguments)]
pub fn build_children_complete_output_with(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    template: &CompiledTemplate,
    current_state: &str,
    name_filter: Option<&str>,
    reads: Option<ChildReads>,
) -> (bool, serde_json::Value) {
    build_children_complete_output_classified(
        backend,
        parent_name,
        events,
        template,
        current_state,
        name_filter,
        reads,
        &|_, events, state| child_state_flags(events, state),
    )
}

/// How a caller of [`build_children_complete_output_classified`] reads a
/// child's [`child_state_flags`], given the child's session name, its events
/// and its current state.
pub(crate) type ChildFlags<'a> = dyn Fn(&str, &[Event], &str) -> Option<(bool, bool, bool)> + 'a;

/// [`build_children_complete_output_with`], with the read of a child's state
/// flags given by the caller: the read-only batch view's also reaches a
/// child's template in the bucket, which the gate's doesn't.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_children_complete_output_classified(
    backend: &dyn SessionBackend,
    parent_name: &str,
    events: &[Event],
    template: &CompiledTemplate,
    current_state: &str,
    name_filter: Option<&str>,
    reads: Option<ChildReads>,
    child_flags: &ChildFlags<'_>,
) -> (bool, serde_json::Value) {
    // Resolve the materialize_children hook for the current state, if any.
    let hook_opt: Option<&MaterializeChildrenSpec> = template
        .states
        .get(current_state)
        .and_then(|s| s.materialize_children.as_ref());

    // Pull the task list from the latest EvidenceSubmitted event for the
    // state, if a hook is declared.
    let tasks: Vec<TaskEntry> = match hook_opt {
        Some(hook) => {
            extract_tasks(events, current_state, hook.from_field.as_str()).unwrap_or_default()
        }
        None => Vec::new(),
    };
    let failure_policy = hook_opt
        .map(|h| h.failure_policy)
        .unwrap_or(FailurePolicy::SkipDependents);

    // Snapshot every on-disk child of this parent, keyed by short task
    // name (the piece after `parent.`). Used for both the task-driven
    // classification path (hook present) and the fallback path
    // (hook absent).
    let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
    let mut on_disk_order: Vec<String> = Vec::new();
    // Map from short task name (post-`<parent>.` prefix) to the raw
    // session id. Non-composed children (legacy `koto init --parent`
    // without a batch hook) key both fields to the raw id.
    let mut task_to_session_id: HashMap<String, String> = HashMap::new();
    // Live-child converge read: each on-disk child's auto-promoted
    // result, read from its OWN `request_store.result` event, keyed by
    // raw session id (DESIGN-request-store-converge.md Decision 3, AC2).
    // This is the only dereference source for a child still on disk with
    // a readable, classified log; the parent's `ChildCompleted.result`
    // copy is the fallback once the child has been auto-cleaned or when
    // its log can't be read. The targeted event is read directly — no
    // working/session transcript is ever replayed (AC3).
    let mut result_by_session: HashMap<String, WorkflowResult> = HashMap::new();
    // On-disk children whose own log is the authority for their result: a
    // readable log whose current state the child's template classifies.
    // For these the parent's `ChildCompleted` copy is never read, because
    // it may belong to an earlier arrival (see the inlining loop below). An
    // unreadable log or template is not in this set, and for those the
    // parent's copy stays a usable fallback.
    let mut own_log_authoritative: HashSet<String> = HashSet::new();
    // The `failure_reason` each on-disk child recorded with its current
    // arrival's result (koto#278), keyed like `result_by_session` and read
    // under the same rule; see the inlining loop below.
    let mut failure_reason_by_session: HashMap<String, String> = HashMap::new();
    // The on-disk children that were cancelled, by session name. Such a child
    // never records a result, and its state isn't why it failed.
    let mut cancelled_sessions: HashSet<String> = HashSet::new();
    // The children to read: a batch parent whose log holds the child list
    // reads its registered children of the current epoch by name, each
    // checked against its registered id (DESIGN-parent-child-list.md); any
    // other parent keeps the header scan of the whole store.
    let GateCandidates {
        read: candidates,
        missing,
        unreadable,
        lost,
    } = match gate_child_candidates(backend, parent_name, events, name_filter, reads) {
        Ok(c) => c,
        Err(e) => {
            return (
                false,
                serde_json::json!({
                    "total": 0,
                    "completed": 0,
                    "pending": 0,
                    "success": 0,
                    "failed": 0,
                    "skipped": 0,
                    "blocked": 0,
                    "spawn_failed": 0,
                    "all_complete": false,
                    "all_success": false,
                    "any_failed": false,
                    "any_skipped": false,
                    "any_spawn_failed": false,
                    "needs_attention": false,
                    "children": [],
                    "error": format!("failed to list sessions: {}", e),
                }),
            );
        }
    };
    for (child_id, task_name, read) in candidates {
        task_to_session_id.insert(task_name.clone(), child_id.clone());
        let child_events = match read {
            Some(x) => x,
            None => {
                // Treat unreadable child as a non-terminal placeholder.
                on_disk_order.push(task_name.clone());
                on_disk.insert(
                    task_name,
                    ChildSnapshot {
                        current_state: String::new(),
                        terminal: false,
                        failure: false,
                        skipped_marker: false,
                        spawn_entry: None,
                    },
                );
                continue;
            }
        };
        let current = derive_state_from_log(&child_events).unwrap_or_default();
        let flags = child_flags(&child_id, &child_events, &current);
        if flags.is_some() {
            own_log_authoritative.insert(child_id.clone());
        }
        if child_is_cancelled(&child_events) {
            cancelled_sessions.insert(child_id.clone());
        }
        let (terminal, failure, skipped_marker) = flags.unwrap_or((false, false, false));
        if let Some(reason) =
            crate::engine::terminal_result::recorded_failure_reason_for_current_arrival(
                &child_events,
            )
        {
            failure_reason_by_session.insert(child_id.clone(), reason);
        }
        let spawn_entry = child_events.iter().find_map(|e| match &e.payload {
            EventPayload::WorkflowInitialized { spawn_entry, .. } => spawn_entry.clone(),
            _ => None,
        });
        // Dereference the live child's auto-promoted result from
        // its OWN log: the `request_store.result` recorded for
        // its current arrival (AC2). A malformed result event (e.g.
        // one missing the required `result` field) is a serde
        // DESERIALIZATION
        // FAILURE, not the `Unknown` arm (which only catches
        // unrecognized type STRINGS). Such a failure is absorbed
        // here, not propagated: a corrupt child log makes
        // `read_events` return `Err` above, so this dereference
        // simply finds no `request_store.result` and the converge
        // falls back to the parent's `ChildCompleted.result` copy
        // (`result_by_child`, merged below) rather than aborting
        // (AC4 / AC5). No transcript is replayed — only the
        // targeted event is read (AC3).
        //
        // Only a result recorded for the child's *current* arrival
        // counts. A child kept on disk after a failure terminal and
        // then retried or rewound still carries its earlier arrival's
        // result; reading that would report a stale failure for a
        // child that is running again (koto issue 240).
        if let Some(r) =
            crate::engine::terminal_result::recorded_result_for_current_arrival(&child_events)
        {
            result_by_session.insert(child_id.clone(), r);
        }
        on_disk_order.push(task_name.clone());
        on_disk.insert(
            task_name,
            ChildSnapshot {
                current_state: current,
                terminal,
                failure,
                skipped_marker,
                spawn_entry,
            },
        );
    }

    // Issue #134: synthesize `ChildSnapshot` entries for children that
    // have already been cleaned up from disk but left a `ChildCompleted`
    // event on the parent's log. On-disk snapshots always win (they
    // are fresher — e.g., after a retry respawn), so entries already
    // present in `on_disk` are left untouched. The synthesized snapshot
    // carries the terminal flags the gate needs to project the outcome
    // back into `success` / `failure` / `skipped`.
    //
    // Scan the latest event per task_name so a post-retry
    // ChildCompleted supersedes any earlier one. Events are iterated in
    // append order; a simple overwrite yields "latest wins".
    //
    // Epoch filter: a ChildCompleted from an earlier epoch's child doesn't
    // count (`CompletionFilter`, below).
    let epoch_boundary = crate::cli::child_list::epoch_start_seq(events);
    let mut event_snapshots: HashMap<String, (TerminalOutcome, String, String)> = HashMap::new();
    // Walking-skeleton converge read: the auto-promoted result copy
    // carried on the parent's own `ChildCompleted.result`, keyed by the
    // child's name as its record states it, so it inlines into the
    // matching gate entry without opening the child's log
    // (DESIGN-request-store-converge.md Decision 3 / 4). Latest event
    // per child wins, mirroring `event_snapshots`.
    let mut result_by_child: HashMap<String, WorkflowResult> = HashMap::new();
    // The parent's copy of each child's recorded `failure_reason`, keyed like
    // `result_by_child` but superseded differently: the latest record
    // decides even when it has none, so a record without a reason clears an
    // earlier one. A result is always present on a current record, so
    // keeping an earlier one costs nothing; a reason is often absent, and
    // keeping the earlier one would show a retried child's first-run reason
    // for a later failure that gave none.
    let mut failure_reason_by_child: HashMap<String, String> = HashMap::new();
    // On the child list, a record naming a child id other than the task's
    // registration in this epoch belongs to a child the parent has since
    // replaced, or to an earlier epoch's child.
    let current = crate::cli::child_list::CompletionFilter::new(events, epoch_boundary);
    // Each task's child is reported under its registered name.
    let registered_names = crate::cli::child_list::registered_names(events);
    for ev in events {
        if let EventPayload::ChildCompleted {
            child_name,
            task_name,
            outcome,
            final_state,
            result,
            failure_reason,
            session_id,
        } = &ev.payload
        {
            if !current.counts(ev.seq, task_name, session_id.as_deref()) {
                continue;
            }
            event_snapshots.insert(
                task_name.clone(),
                (*outcome, final_state.clone(), child_name.clone()),
            );
            // A child known only from this record keeps its full session
            // name, so its entry and its `result_by_child` copy share a key.
            // Without this a cleaned-up `<parent>.<task>` child without a
            // batch hook was listed as `<task>`, never matched its result,
            // and stayed outstanding. An on-disk child already put its own
            // id here.
            task_to_session_id
                .entry(task_name.clone())
                .or_insert_with(|| child_name.clone());
            if let Some(r) = result {
                result_by_child.insert(child_name.clone(), r.clone());
            }
            match failure_reason {
                Some(reason) => {
                    failure_reason_by_child.insert(child_name.clone(), reason.clone());
                }
                None => {
                    failure_reason_by_child.remove(child_name);
                }
            }
        }
    }
    for (task_name, (outcome, final_state, child_name)) in event_snapshots {
        // Respect the name filter if present, against the child's name as
        // its record states it.
        if let Some(filter) = name_filter {
            if !child_name.starts_with(filter) {
                continue;
            }
        }
        if on_disk.contains_key(&task_name) {
            // On-disk wins (fresher — e.g., a retry respawn after a
            // prior terminal visit).
            continue;
        }
        let (failure, skipped_marker) = match outcome {
            TerminalOutcome::Failure => (true, false),
            TerminalOutcome::Skipped => (false, true),
            TerminalOutcome::Success => (false, false),
        };
        on_disk_order.push(task_name.clone());
        on_disk.insert(
            task_name,
            ChildSnapshot {
                current_state: final_state,
                terminal: true,
                failure,
                skipped_marker,
                spawn_entry: None,
            },
        );
    }

    // A registered child that is missing stays in the batch as a pending
    // child, so it is not spawned again and the gate doesn't pass over it;
    // its entry says it is missing. A record of its result in the parent's
    // log (an older koto's child wrote one) answers for it instead.
    let mut missing_names: HashSet<String> = HashSet::new();
    for (task_name, name) in missing {
        if on_disk.contains_key(&task_name) {
            continue;
        }
        task_to_session_id
            .entry(task_name.clone())
            .or_insert_with(|| name.clone());
        missing_names.insert(name);
        on_disk_order.push(task_name.clone());
        on_disk.insert(
            task_name,
            ChildSnapshot {
                current_state: String::new(),
                terminal: false,
                failure: false,
                skipped_marker: false,
                spawn_entry: None,
            },
        );
    }

    // If we have a task list, classify each task in topological order
    // and build per-task entries. Otherwise, fall back to the on-disk
    // enumeration.
    let (mut entries, error_message) = if !tasks.is_empty() {
        build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|task: &str| crate::cli::child_list::name_for(&registered_names, parent_name, task),
            failure_policy,
            events,
            template,
        )
    } else if !on_disk_order.is_empty() {
        (
            build_entries_from_disk(&on_disk_order, &on_disk, &task_to_session_id),
            String::new(),
        )
    } else {
        (Vec::new(), "no matching children found".to_string())
    };

    // For the gate output, `Running` children are not a distinct
    // outcome — the design's outcome enum is
    // `success | failure | skipped | pending | blocked | spawn_failed`.
    // Running children (spawned but not terminal) fold into `pending`
    // so agents see a single "in-progress" bucket. The per-child
    // `outcome` field projects Running → "pending" via the mapping
    // below.
    let total = entries.len();
    let mut success = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut pending = 0usize;
    let mut blocked = 0usize;
    let mut spawn_failed_count = 0usize;
    for entry in &mut entries {
        // Project Running → Pending for the wire-level outcome.
        if matches!(entry.outcome, TaskOutcome::Running) {
            entry.outcome = TaskOutcome::Pending;
        }
        match entry.outcome {
            TaskOutcome::Success => success += 1,
            TaskOutcome::Failure => failed += 1,
            TaskOutcome::Skipped => skipped += 1,
            TaskOutcome::Pending => pending += 1,
            TaskOutcome::Blocked => blocked += 1,
            TaskOutcome::SpawnFailed => spawn_failed_count += 1,
            TaskOutcome::Running => unreachable!(),
        }
    }
    let completed = success + failed + skipped;
    let all_complete = total > 0 && pending == 0 && blocked == 0 && spawn_failed_count == 0;
    let all_success = all_complete && failed == 0 && skipped == 0 && spawn_failed_count == 0;
    let any_failed = failed > 0;
    let any_skipped = skipped > 0;
    let any_spawn_failed = spawn_failed_count > 0;
    let any_missing = entries.iter().any(|e| missing_names.contains(&e.name));
    let any_unreadable = entries.iter().any(|e| unreadable.contains(&e.name));
    let needs_attention =
        any_failed || any_skipped || any_spawn_failed || any_missing || any_unreadable;

    // Inline each child's auto-promoted result with a dual-source
    // dereference (DESIGN-request-store-converge.md Decision 3 / 4, AC2).
    // The converge read never opens or replays a child working log — it
    // reads only the targeted `request_store.result` event (live child)
    // or the `ChildCompleted.result` copy (cleaned-up child):
    //
    //   * PREFER the live child's own `request_store.result` event
    //     (`result_by_session`), populated above while the on-disk child
    //     session still exists. This is the durable record on the child's
    //     own log.
    //   * FALL BACK to the parent's `ChildCompleted.result`
    //     (`result_by_child`) when the child has been auto-cleaned and is
    //     no longer on disk — the existing Issue 1 path — or when its log
    //     or template cannot be read, so its own record can't be trusted.
    //
    // Both maps are keyed by the child's full session id: `entry.name` is
    // the composed `<parent>.<task>` identity (the raw session id for
    // legacy non-composed children) set by both entry builders;
    // `result_by_session` is keyed by the on-disk `info.id` (the same
    // composed id) and `result_by_child` by `ChildCompleted.child_name`.
    //
    // The parent's copy is not a fallback for a child whose own log is
    // readable and classified. A child retried or rewound out of a kept
    // failure terminal has no result for its current arrival until its
    // new terminal tick records one, and the parent's copy is the earlier
    // arrival's; inlining it would report a stale answer, whether the
    // child is running again or has just landed in a terminal (koto issue
    // 240). Such a child reads as having no result yet, and its next tick
    // records one. A child gone from disk, or unreadable, still falls back
    // to the copy.
    for entry in &mut entries {
        if let Some(r) = result_by_session.get(&entry.name).or_else(|| {
            if own_log_authoritative.contains(&entry.name) {
                None
            } else {
                result_by_child.get(&entry.name)
            }
        }) {
            entry.result = Some(r.clone());
        }
        // A failed child whose result recorded a `failure_reason` reports it
        // in place of its state name, read from the same source as the
        // result and for the same reason. `failure_mode` keeps the state
        // name, which is what it has always meant.
        if matches!(entry.outcome, TaskOutcome::Failure) {
            let recorded = failure_reason_by_session.get(&entry.name).or_else(|| {
                if own_log_authoritative.contains(&entry.name) {
                    None
                } else {
                    failure_reason_by_child.get(&entry.name)
                }
            });
            if let Some(reason) = recorded {
                entry.reason = Some(reason.clone());
                entry.reason_source = Some("failure_reason".to_string());
            }
        }
        // A cancelled child stopped in a state that says nothing about why,
        // and never records a result. It gets the reason and the result
        // here, so the gate doesn't wait for one (koto#1380).
        if cancelled_sessions.contains(&entry.name) {
            entry.failure_mode = None;
            entry.reason = Some(CANCELLED_REASON.to_string());
            entry.reason_source = Some(CANCELLED_REASON.to_string());
            entry.result = Some(WorkflowResult {
                status: TerminalOutcome::Failure,
                summary: format!("cancelled in state '{}'", entry.state),
                payload: None,
            });
        }
        // A `Skipped` child with no evidence never produces an
        // auto-promoted result via the dual-source dereference above (it
        // had no terminal evidence to promote, and may have been spawned
        // directly into its skip marker). Synthesize the skipped-status
        // default-summary result inline so the converge always surfaces a
        // typed result for a skipped child — and so the predicate below
        // never treats a legitimately-skipped child as outstanding
        // (DESIGN-request-store-converge.md Decision 4, AC1).
        if entry.result.is_none() && matches!(entry.outcome, TaskOutcome::Skipped) {
            entry.result = Some(WorkflowResult {
                status: TerminalOutcome::Skipped,
                summary: if entry.state.is_empty() {
                    "skipped".to_string()
                } else {
                    format!("skipped at {}", entry.state)
                },
                payload: None,
            });
        }
    }

    // Converge pass-predicate (DESIGN-request-store-converge.md Decision 4,
    // AC1/AC2/AC3). The `children-complete` gate is the converge point: it
    // must not pass while any non-skipped child in the dispatched set has
    // NO result available.
    //
    // CRITICAL: the blocking decision keys on the DEREFERENCED
    // `entry.result.is_none()` — the authoritative "is a result available
    // from EITHER the live child log OR the parent `ChildCompleted.result`
    // copy" — NOT on the raw terminal-index `has_result` flag. AC1's
    // literal wording says "has_result == false"; we deviate deliberately.
    // `has_result` is gated on the child-log append succeeding, but a
    // result can still be readable from the parent copy when that append
    // failed (`has_result == false`). Keying on the flag alone would block
    // a converge FOREVER for a child gone from disk whose child-log append
    // failed yet whose parent copy is present. The merge above is exactly
    // that dual-source dereference, so `entry.result` is the correct
    // authority. (`has_result` remains useful only as a cheap scan hint
    // upstream.) A child still on disk with a readable, classified log is
    // read only from that log: if its own append failed it stays
    // outstanding until its next tick, which is still an arrival and
    // records the result, rather than being answered by a parent copy that
    // may belong to an earlier arrival.
    //
    // A `Skipped` child never blocks: it carries a synthesized
    // skipped-status default-summary result (above) and is excluded here.
    let outstanding: Vec<String> = entries
        .iter()
        .filter(|e| !matches!(e.outcome, TaskOutcome::Skipped) && e.result.is_none())
        .map(|e| e.name.clone())
        .collect();
    let results_in = outstanding.is_empty();

    // The gate passes only when terminal completion AND every non-skipped
    // child's result is in. `all_complete` already encodes terminal
    // completion (no pending/blocked/spawn_failed); the converge gate adds
    // the results-in conjunct so the parent is not advanced until results
    // land (AC2: parent NOT advanced while non-passing; AC3: cleared
    // directive carries every result inline).
    let converge_passes = all_complete && results_in;

    let children_json: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| {
            let mut json = child_entry_to_json(entry);
            if let Some(obj) = json.as_object_mut() {
                if missing_names.contains(&entry.name) {
                    obj.insert("child_missing".to_string(), serde_json::json!(true));
                    if lost.contains(&entry.name) {
                        obj.insert("result_lost".to_string(), serde_json::json!(true));
                    }
                }
                if unreadable.contains(&entry.name) {
                    obj.insert("unreadable".to_string(), serde_json::json!(true));
                }
            }
            json
        })
        .collect();

    (
        converge_passes,
        serde_json::json!({
            "total": total,
            "completed": completed,
            "pending": pending,
            "success": success,
            "failed": failed,
            "skipped": skipped,
            "blocked": blocked,
            "spawn_failed": spawn_failed_count,
            // `all_complete` retains its terminal-completion meaning so
            // existing consumers (e.g. should_append_batch_finalized) and
            // tests are unaffected; the converge conjunct is surfaced
            // separately via `results_in` / `converge_blocked`.
            "all_complete": all_complete,
            "all_success": all_success,
            "any_failed": any_failed,
            "any_skipped": any_skipped,
            "any_spawn_failed": any_spawn_failed,
            "needs_attention": needs_attention,
            // Converge surface (DESIGN Decision 4): `results_in` is true
            // once every non-skipped child's result is dereferenceable;
            // `converge_blocked` is the gate-non-passing signal;
            // `outstanding` names the blocking children by their fan-out
            // identity (composed `<parent>.<task>`) for the GateBlocked
            // blocking_condition (AC2).
            "results_in": results_in,
            // `converge_blocked` == `all_complete && !results_in`: blocked
            // SPECIFICALLY on results (every child is terminal but at least
            // one non-skipped child's result is not yet dereferenceable).
            // This is NOT the same as `!converge_passes`, which is ALSO true
            // while children are still running (`!all_complete`). Keep the
            // distinction so a future consolidation never mislabels a
            // still-running batch as converge-blocked.
            "converge_blocked": all_complete && !results_in,
            "outstanding": outstanding,
            "children": children_json,
            "error": error_message,
        }),
    )
}

/// Render a `ChildGateEntry` as a JSON object, omitting absent optional
/// fields (matching the serde `skip_serializing_if` directives).
fn child_entry_to_json(entry: &ChildGateEntry) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("name".to_string(), serde_json::json!(entry.name));
    obj.insert("state".to_string(), serde_json::json!(entry.state));
    obj.insert("complete".to_string(), serde_json::json!(entry.complete));
    obj.insert(
        "outcome".to_string(),
        serde_json::to_value(entry.outcome).unwrap_or(serde_json::Value::Null),
    );
    if let Some(fm) = &entry.failure_mode {
        obj.insert("failure_mode".to_string(), serde_json::json!(fm));
    }
    if let Some(r) = &entry.reason {
        obj.insert("reason".to_string(), serde_json::json!(r));
    }
    if let Some(sb) = &entry.skipped_because {
        obj.insert("skipped_because".to_string(), serde_json::json!(sb));
    }
    if let Some(bb) = &entry.blocked_by {
        obj.insert("blocked_by".to_string(), serde_json::json!(bb));
    }
    if !entry.skipped_because_chain.is_empty() {
        obj.insert(
            "skipped_because_chain".to_string(),
            serde_json::json!(entry.skipped_because_chain),
        );
    }
    if let Some(rs) = &entry.reason_source {
        obj.insert("reason_source".to_string(), serde_json::json!(rs));
    }
    if let Some(r) = &entry.result {
        obj.insert(
            "result".to_string(),
            serde_json::to_value(r).unwrap_or(serde_json::Value::Null),
        );
    }
    serde_json::Value::Object(obj)
}

/// Classify every submitted task and build a `ChildGateEntry` for
/// each. Preserves submission order so the gate output is deterministic.
fn build_entries_from_tasks(
    tasks: &[TaskEntry],
    on_disk: &HashMap<String, ChildSnapshot>,
    name_of: &dyn Fn(&str) -> String,
    failure_policy: FailurePolicy,
    _parent_events: &[Event],
    _template: &CompiledTemplate,
) -> (Vec<ChildGateEntry>, String) {
    let dag = build_dag(tasks);
    let name_to_task: HashMap<&str, &TaskEntry> =
        tasks.iter().map(|t| (t.name.as_str(), t)).collect();

    // Step 1: classify in topological order so dependent tasks observe
    // upstream outcomes.
    let mut classifications: HashMap<String, TaskClassification> = HashMap::new();
    for name in &dag.topological_order {
        let task = match name_to_task.get(*name) {
            Some(t) => *t,
            None => continue,
        };
        let c = classify_task(task, on_disk.get(*name), &classifications, failure_policy);
        classifications.insert(task.name.clone(), c);
    }

    // Step 2: for skipped-class tasks, walk waits_on upstream through
    // failed/skipped ancestors so we can build skipped_because and the
    // chain. Submission order matters for tie-breaks.
    let submission_index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();

    // Step 3: emit entries in submission order.
    let mut entries = Vec::with_capacity(tasks.len());
    for task in tasks {
        let class = classifications
            .get(task.name.as_str())
            .cloned()
            .unwrap_or(TaskClassification::BlockedByDep);
        let outcome = class.to_outcome();
        let composed = name_of(&task.name);
        let snap = on_disk.get(task.name.as_str());
        let state = snap.map(|s| s.current_state.clone()).unwrap_or_default();
        let complete = snap.map(|s| s.terminal).unwrap_or(false);

        let mut entry = ChildGateEntry {
            name: composed,
            state,
            complete,
            outcome,
            failure_mode: None,
            reason: None,
            skipped_because: None,
            blocked_by: None,
            skipped_because_chain: Vec::new(),
            reason_source: None,
            result: None,
        };

        match outcome {
            TaskOutcome::Failure => {
                // The state name, as both failure_mode and the fallback
                // reason. A failure_reason the child wrote replaces the
                // reason in build_children_complete_output.
                if let Some(s) = snap {
                    entry.failure_mode = Some(s.current_state.clone());
                    entry.reason = entry.failure_mode.clone();
                }
                entry.reason_source = Some("state_name".to_string());
            }
            TaskOutcome::Skipped => {
                let (direct, chain) = compute_skip_attribution(
                    task,
                    tasks,
                    &classifications,
                    &submission_index,
                    name_of,
                );
                entry.skipped_because = direct;
                entry.skipped_because_chain = chain;
                entry.reason_source = Some("skipped".to_string());
            }
            TaskOutcome::Blocked => {
                // blocked_by lists the non-terminal waits_on entries.
                let bb: Vec<String> = task
                    .waits_on
                    .iter()
                    .filter(|dep| {
                        !matches!(
                            classifications.get(dep.as_str()),
                            Some(
                                TaskClassification::Success
                                    | TaskClassification::Failure
                                    | TaskClassification::Skipped
                                    | TaskClassification::ShouldBeSkipped,
                            )
                        )
                    })
                    .map(|d| name_of(d))
                    .collect();
                if !bb.is_empty() {
                    entry.blocked_by = Some(bb);
                }
            }
            TaskOutcome::SpawnFailed => {
                entry.reason_source = Some("not_spawned".to_string());
            }
            _ => {}
        }

        entries.push(entry);
    }

    (entries, String::new())
}

/// Walk `task.waits_on` upstream through failed/skipped ancestors to
/// assemble the `skipped_because_chain` (closest-first). Also returns
/// the earliest-in-submission-order failed ancestor for singular
/// `skipped_because`.
fn compute_skip_attribution(
    task: &TaskEntry,
    tasks: &[TaskEntry],
    classifications: &HashMap<String, TaskClassification>,
    submission_index: &HashMap<&str, usize>,
    name_of: &dyn Fn(&str) -> String,
) -> (Option<String>, Vec<String>) {
    // Collect all unique failed ancestors reachable via waits_on
    // through failed/skipped nodes. BFS preserves closest-first order.
    let name_to_task: HashMap<&str, &TaskEntry> =
        tasks.iter().map(|t| (t.name.as_str(), t)).collect();

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut chain: Vec<String> = Vec::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    for dep in &task.waits_on {
        queue.push_back(dep.clone());
    }
    while let Some(name) = queue.pop_front() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let cls = classifications.get(name.as_str());
        match cls {
            Some(TaskClassification::Failure) => {
                // Terminal failed ancestor — add to chain but do not
                // continue past it (its own deps are not part of the
                // skip attribution for this task).
                chain.push(name.clone());
            }
            Some(TaskClassification::Skipped | TaskClassification::ShouldBeSkipped) => {
                // Walk further: a skipped ancestor's own failed
                // ancestors are the root causes we care about.
                if let Some(upstream_task) = name_to_task.get(name.as_str()) {
                    for dep in &upstream_task.waits_on {
                        queue.push_back(dep.clone());
                    }
                }
            }
            _ => {}
        }
    }

    // Direct blocker — the waits_on entry of `task` that is itself
    // failed or (transitively) skipped, selected by earliest submission
    // order. This matches the design's `skipped_because` tie-break.
    let mut direct: Option<String> = None;
    let mut direct_idx: usize = usize::MAX;
    for dep in &task.waits_on {
        let cls = classifications.get(dep.as_str());
        if matches!(
            cls,
            Some(
                TaskClassification::Failure
                    | TaskClassification::Skipped
                    | TaskClassification::ShouldBeSkipped,
            )
        ) {
            let idx = submission_index
                .get(dep.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            if idx < direct_idx {
                direct_idx = idx;
                direct = Some(name_of(dep));
            }
        }
    }

    // Project the chain to the children's names.
    let chain_composed: Vec<String> = chain.into_iter().map(|n| name_of(&n)).collect();

    (direct, chain_composed)
}

/// Fallback path: no `materialize_children` hook on the current state.
/// Enumerate on-disk children directly and classify by template flags
/// alone. Preserves the legacy `children-complete` shape for
/// non-batch parents that rely on the gate.
fn build_entries_from_disk(
    order: &[String],
    on_disk: &HashMap<String, ChildSnapshot>,
    task_to_session_id: &HashMap<String, String>,
) -> Vec<ChildGateEntry> {
    let mut entries = Vec::with_capacity(order.len());
    for task_name in order {
        let Some(snap) = on_disk.get(task_name) else {
            continue;
        };
        let outcome = if snap.terminal {
            if snap.failure {
                TaskOutcome::Failure
            } else if snap.skipped_marker {
                TaskOutcome::Skipped
            } else {
                TaskOutcome::Success
            }
        } else if snap.current_state.is_empty() {
            TaskOutcome::Pending
        } else {
            TaskOutcome::Running
        };
        let session_id = task_to_session_id
            .get(task_name)
            .cloned()
            .unwrap_or_else(|| task_name.clone());
        let mut entry = ChildGateEntry {
            name: session_id,
            state: snap.current_state.clone(),
            complete: snap.terminal,
            outcome,
            failure_mode: None,
            reason: None,
            skipped_because: None,
            blocked_by: None,
            skipped_because_chain: Vec::new(),
            reason_source: None,
            result: None,
        };
        match outcome {
            TaskOutcome::Failure => {
                entry.failure_mode = Some(snap.current_state.clone());
                entry.reason = entry.failure_mode.clone();
                entry.reason_source = Some("state_name".to_string());
            }
            TaskOutcome::Skipped => {
                entry.reason_source = Some("skipped".to_string());
            }
            _ => {}
        }
        entries.push(entry);
    }
    entries
}

// --------- BatchFinalized helpers (Issue #17) ----------------------

/// Render a frozen `BatchFinalized` view in the current shape. A view
/// frozen by an older koto passes through [`BatchFinalView::from_gate_output`],
/// which adds what it lacks (a failed child's `reason`); a value that does
/// not parse as a view is returned unchanged.
pub fn normalize_frozen_view(view: &serde_json::Value) -> serde_json::Value {
    BatchFinalView::from_gate_output(view)
        .and_then(|v| serde_json::to_value(v).ok())
        .unwrap_or_else(|| view.clone())
}

/// Return the most recent `BatchFinalized` event in `events`, if any.
///
/// Walks the log in reverse so the first match is the latest
/// finalization. Consumers that want the frozen `batch_final_view`
/// always read from this event — prior `BatchFinalized` entries are
/// stale and will carry a `superseded_by` marker when rendered via
/// [`annotate_superseded_batch_finalized`].
pub fn find_most_recent_batch_finalized(events: &[Event]) -> Option<&Event> {
    events
        .iter()
        .rev()
        .find(|e| matches!(e.payload, EventPayload::BatchFinalized { .. }))
}

/// Decide whether a fresh `BatchFinalized` event should append for
/// `batch_state`'s batch on the current tick (Issue #17 acceptance
/// criterion 2).
///
/// Returns `true` only when the `children-complete` gate output reports
/// `all_complete: true` and one of these holds:
///   - no `BatchFinalized` for `batch_state` exists yet;
///   - a later event started the batch over: a `retry_failed` submission
///     naming at least one of `batch_tasks` (the batch's task names), or
///     a `Rewound` event on the parent;
///   - the batch's outcome differs from the last one recorded for this
///     state -- a child the view lists, or an outcome, changed.
///
/// The append-once-per-finalization guarantee falls out of this
/// predicate: a no-op re-tick observes the prior `BatchFinalized`, no
/// retry, and the same outcomes, so no new event appends.
///
/// The question is asked per batching state, not of the log as a whole
/// (Issue #275). Judged log-wide, a second batching state's batch never
/// appended, and `batch_final_view` kept the first batch's view. The
/// outcome comparison records a batch that changed without a retry or a
/// rewind -- a new task list submitted on a later visit. A retry is matched
/// to a batch by the children it names, not by the state it was submitted
/// in: the recommended shape submits it from a later state that routes
/// back, and a retry of another batch's children must not reopen this one.
/// Coming back to a state whose batch has not changed, with no retry of it
/// or rewind since its record, records nothing, since it is the same
/// batch. `current_view` is the view this tick would record.
pub fn should_append_batch_finalized(
    events: &[Event],
    batch_state: &str,
    batch_tasks: &[String],
    all_complete: bool,
    current_view: &serde_json::Value,
) -> bool {
    if !all_complete {
        return false;
    }
    // The most recent BatchFinalized for this state, if any.
    let last_bf = events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::BatchFinalized { state, view, .. } if state == batch_state => {
            Some((e.seq, view))
        }
        _ => None,
    });
    match last_bf {
        None => true, // no prior finalization — append fresh.
        Some((seq, prior_view)) => {
            events
                .iter()
                .filter(|e| e.seq > seq)
                .any(|e| restarts_batch(e, batch_tasks))
                || batch_outcomes(prior_view) != batch_outcomes(current_view)
        }
    }
}

/// The part of a batch view that identifies its outcome: each listed
/// child's name, outcome and `reason_source`, sorted by name. Result text,
/// child states and the other fields are left out, because a view rebuilt
/// after a child's log was cleaned up reads them from the parent's copy and
/// need not match byte for byte what was recorded while the child was on
/// disk. The reason text is left out for the same reason, and so that a view
/// frozen before `reason` existed does not count as a changed batch.
///
/// `reason_source` is in because a tick can see a failed child between its
/// terminal transition and the append that records its result and
/// `failure_reason`; the view frozen then says `state_name`. When the record
/// lands, the source becomes `failure_reason` and the batch is recorded again
/// with the reason the child gave (koto#278). A view frozen by an older koto
/// already carries `reason_source`, so upgrading does not re-record it.
fn batch_outcomes(view: &serde_json::Value) -> Vec<(String, String, String)> {
    let mut outcomes: Vec<(String, String, String)> = view
        .get("children")
        .and_then(|c| c.as_array())
        .map(|children| {
            children
                .iter()
                .map(|c| {
                    let field = |k: &str| {
                        c.get(k)
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string()
                    };
                    (field("name"), field("outcome"), field("reason_source"))
                })
                .collect()
        })
        .unwrap_or_default();
    outcomes.sort();
    outcomes
}

/// Record a completed batch: append `BatchFinalized` and write the
/// `batch_final_view` context key, when `batch_state`'s batch is complete
/// and [`should_append_batch_finalized`] says it has not been recorded as it
/// stands.
///
/// `batch_state` is the state that owns the batch -- the one carrying
/// `materialize_children` -- not the state the tick happens to stop in.
/// The two differ whenever the tick that completes the batch also
/// advances out of it (a transition routed on
/// `gates.<gate>.all_complete: true`), which is the usual shape of a
/// parent that summarizes its batch in a later state. Deciding on the
/// stopping state there wrote nothing, and no later tick looks at the
/// batching state again (Issue #263).
///
/// Callers may ask about the same batch on consecutive ticks:
/// [`should_append_batch_finalized`] keeps it to one write per completed
/// batch. The view is built from the log, so it freezes the batch's final
/// shape (Issue #17). `before_seq`, when given, limits the parent's log to
/// the events before it, so what the rest of a tick wrote after leaving the
/// state is not read (Issue #263). The children are still read as they are
/// now: their logs are separate, and this call does not freeze them.
///
/// Callers hold the parent's state-file lock (`lock_state_file`), as every
/// path in `handle_next` that calls this does: the read, the decision and
/// the append must not interleave with another tick's, or one completed
/// batch could be recorded twice.
///
/// Failures to append or write are warnings, as they were when this
/// lived inline in `handle_next`: the tick itself has already been
/// recorded, and the event log remains the durable record.
pub(crate) fn finalize_batch_if_complete(
    backend: &dyn SessionBackend,
    context_store: &dyn crate::session::context::ContextStore,
    parent_name: &str,
    template: &CompiledTemplate,
    batch_state: &str,
    before_seq: Option<u64>,
) {
    let post_events: Vec<Event> = match backend.read_events(parent_name) {
        Ok((_, events)) => events
            .into_iter()
            .filter(|e| before_seq.is_none_or(|b| e.seq < b))
            .collect(),
        Err(e) => {
            eprintln!(
                "warning: could not read the log to finalize the batch in '{}': {}",
                batch_state, e
            );
            return;
        }
    };
    // A batch exists only once this state's task list has been submitted
    // (in the current epoch: a parent rewind clears it). Before that, the
    // view below would fall back to every child the parent has on record,
    // which on a second batching state is the earlier batch's children --
    // all complete, so they would be recorded as this state's batch the
    // moment the tick arrived (Issue #275).
    let Some(hook) = template
        .states
        .get(batch_state)
        .and_then(|s| s.materialize_children.as_ref())
    else {
        return;
    };
    let batch_tasks: Vec<String> =
        match extract_tasks(&post_events, batch_state, hook.from_field.as_str()) {
            Some(tasks) if !tasks.is_empty() => tasks.into_iter().map(|t| t.name).collect(),
            _ => return,
        };
    let (_converge_passes, gate_output) = build_children_complete_output(
        backend,
        parent_name,
        &post_events,
        template,
        batch_state,
        None,
    );
    // Finalization tracks terminal completion, not the converge
    // pass-predicate: a batch is "finalized" once every child reached a
    // terminal outcome, independent of whether the converge gate has
    // cleared its results-in conjunct. Read the `all_complete` field from
    // the gate output rather than the returned converge bool
    // (DESIGN-request-store-converge.md Decision 4).
    let all_complete = gate_output
        .get("all_complete")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let Some(view) = BatchFinalView::from_gate_output(&gate_output) else {
        return;
    };
    let view_json = serde_json::to_value(&view).unwrap_or(serde_json::Value::Null);
    if !should_append_batch_finalized(
        &post_events,
        batch_state,
        &batch_tasks,
        all_complete,
        &view_json,
    ) {
        return;
    }
    let ts = crate::engine::types::now_iso8601();
    let payload = EventPayload::BatchFinalized {
        state: batch_state.to_string(),
        view: view_json.clone(),
        timestamp: ts.clone(),
        superseded_by: None,
    };
    if let Err(e) = backend.append_event(parent_name, &payload, &ts) {
        eprintln!("warning: failed to append BatchFinalized event: {}", e);
    }
    // Persist batch_final_view to the context store so agents can retrieve
    // it via `koto context get <wf> batch_final_view` without parsing the
    // event log or terminal response. koto is the writer, and the write is
    // logged right after it lands, best-effort.
    if let Ok(serialized) = serde_json::to_string_pretty(&view_json) {
        use crate::session::context_log::{
            added_event, append_to_session_best_effort, WRITER_KOTO,
        };
        match context_store.add_with_writer(
            parent_name,
            "batch_final_view",
            serialized.as_bytes(),
            WRITER_KOTO,
        ) {
            Ok(()) => {
                append_to_session_best_effort(
                    backend,
                    parent_name,
                    &added_event("batch_final_view", serialized.as_bytes(), WRITER_KOTO),
                );
            }
            Err(e) => {
                eprintln!(
                    "warning: failed to write batch_final_view to context: {}",
                    e
                );
            }
        }
    }
}

/// Whether `state`'s template shape can ever qualify for
/// [`retryable_children_after_batch`]: non-terminal, no
/// `materialize_children`, an `accepts` block, and at least one transition
/// guarded on `evidence.retry_failed`. Needs no log, so a caller can skip
/// reading one for a state that can never offer a retry.
pub fn state_may_offer_retry(template: &CompiledTemplate, state: &str) -> bool {
    template.states.get(state).is_some_and(|s| {
        !s.terminal
            && s.materialize_children.is_none()
            && s.accepts.is_some()
            && s.transitions.iter().any(|t| {
                t.when
                    .as_ref()
                    .is_some_and(|w| w.contains_key("evidence.retry_failed"))
            })
    })
}

/// The short task names a retry is offered for, from what this tick's
/// scheduler listed: those whose outcome is `failure`, `skipped` or
/// `spawn_failed`. A cancelled child isn't offered, because `retry_failed`
/// refuses it, and neither is a child skipped because of one, because its
/// upstream can't succeed any more.
pub fn retryable_children(children: &[MaterializedChild]) -> Vec<String> {
    let mut out_of_reach: HashSet<&str> = children
        .iter()
        .filter(|c| c.cancelled)
        .map(|c| c.task.as_str())
        .collect();
    // The list is in submission order, so a dependent can come before what
    // it waits on: go over it until nothing is added.
    loop {
        let before = out_of_reach.len();
        for c in children {
            if c.outcome == TaskOutcome::Skipped
                && c.waits_on
                    .iter()
                    .any(|dep| out_of_reach.contains(dep.as_str()))
            {
                out_of_reach.insert(c.task.as_str());
            }
        }
        if out_of_reach.len() == before {
            break;
        }
    }
    children
        .iter()
        .filter(|c| outcome_may_be_retried(c.outcome) && !out_of_reach.contains(c.task.as_str()))
        .map(|c| c.task.clone())
        .collect()
}

fn outcome_may_be_retried(outcome: TaskOutcome) -> bool {
    matches!(
        outcome,
        TaskOutcome::Failure | TaskOutcome::Skipped | TaskOutcome::SpawnFailed
    )
}

/// The children a parent standing in `state` can retry from there, when the
/// batch that made them retryable was recorded before the parent reached
/// `state` (koto#277).
///
/// The scheduler, whose outcome `reserved_actions` is normally built from,
/// runs only in a state that declares `materialize_children`. A parent that
/// routes out of its batching state on the tick the batch completes -- the
/// usual way to reach an analysis state -- stops somewhere the scheduler
/// never runs, so without this its response offered no retry at all.
///
/// Returns the short task names whose outcome in the most recent
/// `BatchFinalized` view is `failure`, `skipped` or `spawn_failed`, less the
/// cancelled ones and those skipped because of one
/// ([`retryable_children`] says why), and whose
/// session exists (`child_exists`, given the composed `<parent>.<task>`
/// name), but only when all of these hold, and an empty list otherwise:
///
/// - `state` declares no `materialize_children` (there, the scheduler's
///   own list answers), is not terminal, and has an `accepts` block (koto
///   refuses `--with-data` for a state without one, so the invocation could
///   not be submitted);
/// - `state` has a transition guarded on `evidence.retry_failed` whose
///   target is the batching state that recorded the batch, so the template
///   routes a retry of that batch from here -- a state that has moved on,
///   or that retries a different batch, is not offered one;
/// - no `retry_failed` submission or `Rewound` came after that view, which
///   would have started the batch over.
///
/// The existence filter matters because `retry_failed` rejects a name with
/// no session on disk. A dependent that the batch marked skipped has none
/// when the parent left the batching state on the completing tick, since the
/// scheduler that writes skip markers never ran; retrying its failed
/// upstream is enough, and the scheduler re-materializes the dependent when
/// the retry routes back.
pub fn retryable_children_after_batch(
    events: &[Event],
    template: &CompiledTemplate,
    state: &str,
    parent_name: &str,
    child_exists: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    if !state_may_offer_retry(template, state) {
        return Vec::new();
    }
    let Some(template_state) = template.states.get(state) else {
        return Vec::new();
    };
    let Some(bf) = find_most_recent_batch_finalized(events) else {
        return Vec::new();
    };
    let EventPayload::BatchFinalized {
        state: batch_state,
        view,
        ..
    } = &bf.payload
    else {
        return Vec::new();
    };
    let routes_retry_to_batch = template_state.transitions.iter().any(|t| {
        &t.target == batch_state
            && t.when
                .as_ref()
                .is_some_and(|w| w.contains_key("evidence.retry_failed"))
    });
    if !routes_retry_to_batch {
        return Vec::new();
    }
    if events
        .iter()
        .any(|e| e.seq > bf.seq && is_batch_invalidator(e))
    {
        return Vec::new();
    }
    let Some(view) = BatchFinalView::from_gate_output(view) else {
        return Vec::new();
    };
    let prefix = format!("{}.", parent_name);
    let task_of_name = crate::cli::child_list::task_of_name(events);
    let cancelled: HashSet<&str> = view
        .children
        .iter()
        .filter(|c| c.reason_source.as_deref() == Some(CANCELLED_REASON))
        .map(|c| c.name.as_str())
        .collect();
    view.children
        .iter()
        .filter(|c| {
            outcome_may_be_retried(c.outcome)
                && !cancelled.contains(c.name.as_str())
                && !c
                    .skipped_because_chain
                    .iter()
                    .any(|up| cancelled.contains(up.as_str()))
                && child_exists(&c.name)
        })
        .map(|c| match task_of_name.get(&c.name) {
            Some(task) => task.clone(),
            None => c.name.strip_prefix(&prefix).unwrap_or(&c.name).to_string(),
        })
        .collect()
}

/// An event counts as a batch invalidator when it re-enters the
/// batched state: either a retry_failed evidence submission on the
/// parent or any `Rewound` event (e.g., retry fast-path).
fn is_batch_invalidator(e: &Event) -> bool {
    match &e.payload {
        EventPayload::EvidenceSubmitted { fields, .. } => fields.contains_key("retry_failed"),
        EventPayload::Rewound { .. } => true,
        _ => false,
    }
}

/// Whether `e` starts over the batch whose task names are `batch_tasks`: a
/// `retry_failed` submission naming at least one of them, or any `Rewound`
/// on the parent: one that opened an epoch left the batch behind, and one
/// that didn't may re-enter it, so it is recorded again when it completes.
fn restarts_batch(e: &Event, batch_tasks: &[String]) -> bool {
    match &e.payload {
        EventPayload::EvidenceSubmitted { fields, .. } => fields
            .get("retry_failed")
            .and_then(|r| r.get("children"))
            .and_then(|c| c.as_array())
            .is_some_and(|children| {
                children
                    .iter()
                    .filter_map(|c| c.as_str())
                    .any(|name| batch_tasks.iter().any(|t| t == name))
            }),
        EventPayload::Rewound { .. } => true,
        _ => false,
    }
}

/// Return a copy of `events` with every stale `BatchFinalized` payload
/// annotated with its `superseded_by` marker (Issue #17 Round-3
/// polish).
///
/// A `BatchFinalized` is stale when:
///   - a later `BatchFinalized` exists in the log (superseded_by →
///     the later finalization), OR
///   - a later invalidator (`retry_failed` evidence or a `Rewound`
///     event) appears after it without an intervening fresh
///     `BatchFinalized`.
///
/// The most recent `BatchFinalized` is only marked superseded when a
/// later invalidator exists — which is the design's "stale with phase
/// flipping back to active" case.
///
/// Events with other payload types are returned unchanged.
pub fn annotate_superseded_batch_finalized(events: &[Event]) -> Vec<Event> {
    // Build a list of (index, seq, type, timestamp) for every event
    // after which a BatchFinalized would be invalidated. Walking this
    // list forward lets us assign the FIRST superseding event to the
    // oldest stale BatchFinalized.
    let mut out = events.to_vec();
    let n = events.len();
    for i in 0..n {
        let EventPayload::BatchFinalized { .. } = &events[i].payload else {
            continue;
        };
        // Look for the first event after index i that either (a) is a
        // later BatchFinalized, or (b) is a retry/rewind invalidator.
        let mut sup: Option<&Event> = None;
        for later in events.iter().skip(i + 1) {
            if matches!(later.payload, EventPayload::BatchFinalized { .. })
                || is_batch_invalidator(later)
            {
                sup = Some(later);
                break;
            }
        }
        if let Some(later) = sup {
            if let EventPayload::BatchFinalized {
                state,
                view,
                timestamp,
                ..
            } = &events[i].payload
            {
                out[i].payload = EventPayload::BatchFinalized {
                    state: state.clone(),
                    view: view.clone(),
                    timestamp: timestamp.clone(),
                    superseded_by: Some(crate::engine::types::SupersededByRef {
                        seq: later.seq,
                        event_type: later.payload.type_name().to_string(),
                        timestamp: later.timestamp.clone(),
                    }),
                };
            }
        }
    }
    out
}

/// Return the derived `batch.phase` for the current state's event log
/// (Issue #17 Round-3 polish).
///
/// `"final"` once a `BatchFinalized` event has appended and is still
/// the most recent signal (not yet invalidated by a later retry). The
/// design treats the stale window where a retry has landed but no new
/// finalization has appended yet as `"final"` too — the event's
/// existence is load-bearing, not the parent's current state.
/// `"active"` otherwise.
pub fn derive_batch_phase(events: &[Event]) -> &'static str {
    if events
        .iter()
        .any(|e| matches!(e.payload, EventPayload::BatchFinalized { .. }))
    {
        "final"
    } else {
        "active"
    }
}

// --------- Tests ----------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::types::TemplateState;

    fn task(name: &str, waits_on: &[&str]) -> TaskEntry {
        TaskEntry {
            name: name.to_string(),
            template: None,
            vars: BTreeMap::new(),
            waits_on: waits_on.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn build_dag_linear_chain_topological_order_matches_submission() {
        let tasks = vec![task("a", &[]), task("b", &["a"]), task("c", &["b"])];
        let dag = build_dag(&tasks);
        assert_eq!(dag.topological_order, vec!["a", "b", "c"]);
    }

    #[test]
    fn build_dag_diamond_topological_order_is_valid() {
        // a -> b, a -> c, b -> d, c -> d
        let tasks = vec![
            task("a", &[]),
            task("b", &["a"]),
            task("c", &["a"]),
            task("d", &["b", "c"]),
        ];
        let dag = build_dag(&tasks);
        // a before b/c, b/c before d.
        let idx = |n: &str| {
            dag.topological_order
                .iter()
                .position(|&x| x == n)
                .expect("in order")
        };
        assert!(idx("a") < idx("b"));
        assert!(idx("a") < idx("c"));
        assert!(idx("b") < idx("d"));
        assert!(idx("c") < idx("d"));
        assert_eq!(dag.topological_order.len(), 4);
    }

    #[test]
    fn build_dag_preserves_submission_order_at_each_frontier() {
        // Two independent parallel tasks: submission order is b, a.
        let tasks = vec![task("b", &[]), task("a", &[])];
        let dag = build_dag(&tasks);
        assert_eq!(dag.topological_order, vec!["b", "a"]);
    }

    #[test]
    fn classify_task_unspawned_ready_when_no_deps() {
        let t = task("a", &[]);
        let classifications = HashMap::new();
        assert_eq!(
            classify_task(&t, None, &classifications, FailurePolicy::SkipDependents),
            TaskClassification::Ready
        );
    }

    #[test]
    fn classify_task_unspawned_blocked_when_dep_not_success() {
        let t = task("b", &["a"]);
        let mut classifications = HashMap::new();
        classifications.insert("a".to_string(), TaskClassification::Running);
        assert_eq!(
            classify_task(&t, None, &classifications, FailurePolicy::SkipDependents),
            TaskClassification::BlockedByDep
        );
    }

    #[test]
    fn classify_task_unspawned_ready_when_all_deps_succeed() {
        let t = task("b", &["a"]);
        let mut classifications = HashMap::new();
        classifications.insert("a".to_string(), TaskClassification::Success);
        assert_eq!(
            classify_task(&t, None, &classifications, FailurePolicy::SkipDependents),
            TaskClassification::Ready
        );
    }

    #[test]
    fn classify_task_spawned_running_when_non_terminal() {
        let t = task("a", &[]);
        let snap = ChildSnapshot {
            current_state: "work".to_string(),
            terminal: false,
            failure: false,
            skipped_marker: false,
            spawn_entry: None,
        };
        let classifications = HashMap::new();
        assert_eq!(
            classify_task(
                &t,
                Some(&snap),
                &classifications,
                FailurePolicy::SkipDependents
            ),
            TaskClassification::Running
        );
    }

    #[test]
    fn classify_task_spawned_success_when_terminal_non_failure() {
        let t = task("a", &[]);
        let snap = ChildSnapshot {
            current_state: "done".to_string(),
            terminal: true,
            failure: false,
            skipped_marker: false,
            spawn_entry: None,
        };
        let classifications = HashMap::new();
        assert_eq!(
            classify_task(
                &t,
                Some(&snap),
                &classifications,
                FailurePolicy::SkipDependents
            ),
            TaskClassification::Success
        );
    }

    #[test]
    fn classify_task_spawned_failure_takes_priority_over_skipped_marker() {
        let t = task("a", &[]);
        let snap = ChildSnapshot {
            current_state: "failed".to_string(),
            terminal: true,
            failure: true,
            skipped_marker: false,
            spawn_entry: None,
        };
        let classifications = HashMap::new();
        assert_eq!(
            classify_task(
                &t,
                Some(&snap),
                &classifications,
                FailurePolicy::SkipDependents
            ),
            TaskClassification::Failure
        );
    }

    #[test]
    fn classify_task_spawned_skipped_when_flagged() {
        let t = task("a", &[]);
        let snap = ChildSnapshot {
            current_state: "skipped".to_string(),
            terminal: true,
            failure: false,
            skipped_marker: true,
            spawn_entry: None,
        };
        let classifications = HashMap::new();
        assert_eq!(
            classify_task(
                &t,
                Some(&snap),
                &classifications,
                FailurePolicy::SkipDependents
            ),
            TaskClassification::Skipped
        );
    }

    #[test]
    fn state_has_materialize_children_true_when_hook_present() {
        use crate::template::types::{
            default_failure_policy, FailurePolicy, MaterializeChildrenSpec, TemplateState,
        };
        let mut compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "t".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let _ = FailurePolicy::SkipDependents; // silence unused import
        let mut state = TemplateState {
            directive: "x".to_string(),
            details: String::new(),
            transitions: Vec::new(),
            terminal: false,
            gates: BTreeMap::new(),
            accepts: None,
            integration: None,
            default_action: None,
            materialize_children: None,
            failure: false,
            skipped_marker: false,
            skip_if: None,
            result: None,
            clear_on_entry: Vec::new(),
            directive_rules: Vec::new(),
            wait: Vec::new(),
            title: None,
        };
        compiled.states.insert("s".to_string(), state.clone());
        assert!(!state_has_materialize_children(&compiled, "s"));
        state.materialize_children = Some(MaterializeChildrenSpec {
            from_field: "tasks".to_string(),
            default_template: "child.md".to_string(),
            failure_policy: default_failure_policy(),
        });
        compiled.states.insert("s".to_string(), state);
        assert!(state_has_materialize_children(&compiled, "s"));
    }

    // --- children-complete gate output (Issue #15) ---------------------
    //
    // The following tests exercise the new aggregate counters, derived
    // booleans, per-child outcome projection, and skip-attribution via
    // the internal helpers (`build_entries_from_tasks`,
    // `build_entries_from_disk`) so they can run without a session
    // backend. End-to-end coverage (backend.list → full JSON) lives in
    // `tests/integration_test.rs`.

    /// Build a synthesized `ChildSnapshot` for a given `TaskOutcome`-ish
    /// state. Used by gate-output tests that don't need a real backend.
    fn snap(
        current_state: &str,
        terminal: bool,
        failure: bool,
        skipped_marker: bool,
    ) -> ChildSnapshot {
        ChildSnapshot {
            current_state: current_state.to_string(),
            terminal,
            failure,
            skipped_marker,
            spawn_entry: None,
        }
    }

    /// Aggregate snapshot returned by [`aggregates`] for the gate
    /// output tests below. Fields mirror the JSON gate output.
    #[derive(Debug)]
    struct GateAgg {
        total: usize,
        success: usize,
        failed: usize,
        skipped: usize,
        pending: usize,
        blocked: usize,
        spawn_failed: usize,
        all_complete: bool,
        all_success: bool,
        any_failed: bool,
        any_skipped: bool,
        any_spawn_failed: bool,
        needs_attention: bool,
    }

    /// Compute aggregates + derived booleans the same way
    /// `build_children_complete_output` does, given a pre-built list
    /// of entries.
    fn aggregates(entries: &mut [ChildGateEntry]) -> GateAgg {
        let total = entries.len();
        let mut success = 0;
        let mut failed = 0;
        let mut skipped = 0;
        let mut pending = 0;
        let mut blocked = 0;
        let mut spawn_failed = 0;
        for e in entries.iter_mut() {
            if matches!(e.outcome, TaskOutcome::Running) {
                e.outcome = TaskOutcome::Pending;
            }
            match e.outcome {
                TaskOutcome::Success => success += 1,
                TaskOutcome::Failure => failed += 1,
                TaskOutcome::Skipped => skipped += 1,
                TaskOutcome::Pending => pending += 1,
                TaskOutcome::Blocked => blocked += 1,
                TaskOutcome::SpawnFailed => spawn_failed += 1,
                TaskOutcome::Running => unreachable!(),
            }
        }
        let all_complete = total > 0 && pending == 0 && blocked == 0 && spawn_failed == 0;
        let all_success = all_complete && failed == 0 && skipped == 0 && spawn_failed == 0;
        let any_failed = failed > 0;
        let any_skipped = skipped > 0;
        let any_spawn_failed = spawn_failed > 0;
        let needs_attention = any_failed || any_skipped || any_spawn_failed;
        GateAgg {
            total,
            success,
            failed,
            skipped,
            pending,
            blocked,
            spawn_failed,
            all_complete,
            all_success,
            any_failed,
            any_skipped,
            any_spawn_failed,
            needs_attention,
        }
    }

    #[test]
    fn gate_output_all_success_sets_all_complete_and_all_success() {
        // Three tasks, all terminal-success on disk.
        let tasks = vec![task("a", &[]), task("b", &[]), task("c", &[])];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        for name in ["a", "b", "c"] {
            on_disk.insert(name.to_string(), snap("done", true, false, false));
        }
        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let (mut entries, _err) = build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|t: &str| format!("parent.{}", t),
            FailurePolicy::SkipDependents,
            &[],
            &compiled,
        );
        let agg = aggregates(&mut entries);
        assert_eq!(agg.total, 3);
        assert_eq!(agg.success, 3);
        assert!(agg.all_complete);
        assert!(agg.all_success);
        assert!(!agg.any_failed);
        assert!(!agg.needs_attention);
        assert!(entries
            .iter()
            .all(|e| matches!(e.outcome, TaskOutcome::Success)));
    }

    #[test]
    fn gate_output_mixed_success_failed_skipped_blocked() {
        // Chain: a (success) -> b (failure) -> c (skipped, via b fail) ;
        // plus d with waits_on=[e] where e is still running so d is
        // blocked.
        let tasks = vec![
            task("a", &[]),
            task("b", &["a"]),
            task("c", &["b"]),
            task("d", &["e"]),
            task("e", &[]),
        ];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        on_disk.insert("a".to_string(), snap("done", true, false, false));
        on_disk.insert("b".to_string(), snap("failed", true, true, false));
        // c and d not spawned yet; e is running (non-terminal).
        on_disk.insert("e".to_string(), snap("work", false, false, false));

        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let (mut entries, _) = build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|t: &str| format!("parent.{}", t),
            FailurePolicy::SkipDependents,
            &[],
            &compiled,
        );
        let agg = aggregates(&mut entries);
        // total=5: a success, b failure, c ShouldBeSkipped → skipped,
        // d blocked (waits on Running e), e Running → pending.
        assert_eq!(agg.total, 5);
        assert_eq!(agg.success, 1, "success");
        assert_eq!(agg.failed, 1, "failed");
        assert_eq!(agg.skipped, 1, "skipped");
        assert_eq!(agg.pending, 1, "pending (running e folds in)");
        assert_eq!(agg.blocked, 1, "blocked (d)");
        assert_eq!(agg.spawn_failed, 0, "spawn_failed");
        assert!(
            !agg.all_complete,
            "all_complete should be false (pending/blocked)"
        );
        assert!(
            !agg.all_success,
            "all_success should be false (has failures)"
        );
        assert!(agg.any_failed, "any_failed");
        assert!(agg.any_skipped, "any_skipped");
        assert!(!agg.any_spawn_failed, "any_spawn_failed");
        assert!(agg.needs_attention, "needs_attention");
    }

    #[test]
    fn gate_output_spawn_failed_blocks_all_complete() {
        // Synthesize an entry with TaskOutcome::SpawnFailed directly
        // (the classification path doesn't naturally produce it — the
        // scheduler does — but the aggregator must treat it correctly).
        let mut entries = vec![
            ChildGateEntry {
                name: "parent.a".to_string(),
                state: "done".to_string(),
                complete: true,
                outcome: TaskOutcome::Success,
                failure_mode: None,
                reason: None,
                skipped_because: None,
                blocked_by: None,
                skipped_because_chain: Vec::new(),
                reason_source: None,
                result: None,
            },
            ChildGateEntry {
                name: "parent.b".to_string(),
                state: String::new(),
                complete: false,
                outcome: TaskOutcome::SpawnFailed,
                failure_mode: None,
                reason: None,
                skipped_because: None,
                blocked_by: None,
                skipped_because_chain: Vec::new(),
                reason_source: Some("not_spawned".to_string()),
                result: None,
            },
        ];
        let agg = aggregates(&mut entries);
        assert_eq!(agg.spawn_failed, 1, "spawn_failed count");
        assert!(
            !agg.all_complete,
            "all_complete must be false when spawn_failed > 0"
        );
        assert!(agg.any_spawn_failed, "any_spawn_failed");
        assert!(
            agg.needs_attention,
            "needs_attention folds in any_spawn_failed"
        );
    }

    #[test]
    fn gate_output_needs_attention_on_any_failed() {
        let mut entries = vec![
            ChildGateEntry {
                name: "parent.a".to_string(),
                state: "done".to_string(),
                complete: true,
                outcome: TaskOutcome::Success,
                failure_mode: None,
                reason: None,
                skipped_because: None,
                blocked_by: None,
                skipped_because_chain: Vec::new(),
                reason_source: None,
                result: None,
            },
            ChildGateEntry {
                name: "parent.b".to_string(),
                state: "failed".to_string(),
                complete: true,
                outcome: TaskOutcome::Failure,
                failure_mode: Some("failed".to_string()),
                reason: Some("failed".to_string()),
                skipped_because: None,
                blocked_by: None,
                skipped_because_chain: Vec::new(),
                reason_source: Some("state_name".to_string()),
                result: None,
            },
        ];
        let agg = aggregates(&mut entries);
        assert!(agg.all_complete, "all_complete true (all terminal)");
        assert!(!agg.all_success, "all_success false (one failed)");
        assert!(agg.any_failed, "any_failed");
        assert!(agg.needs_attention, "needs_attention");
    }

    #[test]
    fn gate_output_diamond_skip_chain_collects_both_failed_ancestors() {
        // Submission order: A, B, C, D, E.
        //   A -> C, B -> D, C -> E, D -> E.
        // A fails, B fails (earliest-in-submission-order is A, but E's
        // direct waits_on are C and D — both skipped because of
        // failed ancestors A/B). The chain for E must contain both
        // A and B (unique failed ancestors) in topological order.
        let tasks = vec![
            task("A", &[]),
            task("B", &[]),
            task("C", &["A"]),
            task("D", &["B"]),
            task("E", &["C", "D"]),
        ];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        on_disk.insert("A".to_string(), snap("failed", true, true, false));
        on_disk.insert("B".to_string(), snap("failed", true, true, false));
        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let (entries, _) = build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|t: &str| format!("parent.{}", t),
            FailurePolicy::SkipDependents,
            &[],
            &compiled,
        );
        let e_entry = entries
            .iter()
            .find(|e| e.name == "parent.E")
            .expect("E entry present");
        assert!(matches!(e_entry.outcome, TaskOutcome::Skipped));
        // Both root failures A and B appear in the chain.
        assert!(
            e_entry
                .skipped_because_chain
                .contains(&"parent.A".to_string()),
            "chain must contain parent.A: {:?}",
            e_entry.skipped_because_chain
        );
        assert!(
            e_entry
                .skipped_because_chain
                .contains(&"parent.B".to_string()),
            "chain must contain parent.B: {:?}",
            e_entry.skipped_because_chain
        );
        assert_eq!(e_entry.reason_source.as_deref(), Some("skipped"));
    }

    #[test]
    fn gate_output_blocked_by_lists_non_terminal_deps() {
        // a is not terminal (still running); b depends on a; b should
        // be Blocked with blocked_by = ["parent.a"].
        let tasks = vec![task("a", &[]), task("b", &["a"])];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        on_disk.insert("a".to_string(), snap("work", false, false, false));
        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let (entries, _) = build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|t: &str| format!("parent.{}", t),
            FailurePolicy::SkipDependents,
            &[],
            &compiled,
        );
        let b = entries
            .iter()
            .find(|e| e.name == "parent.b")
            .expect("b entry present");
        assert!(matches!(b.outcome, TaskOutcome::Blocked));
        assert_eq!(
            b.blocked_by.as_deref(),
            Some(&["parent.a".to_string()][..]),
            "blocked_by names the composed upstream"
        );
    }

    #[test]
    fn gate_output_skipped_because_direct_vs_chain_distinction() {
        // A → B → C. A fails, B skipped, C skipped.
        // - B: skipped_because = parent.A, chain = [parent.A].
        // - C: skipped_because = parent.B (direct), chain contains
        //   parent.A (root failure ancestor).
        let tasks = vec![task("A", &[]), task("B", &["A"]), task("C", &["B"])];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        on_disk.insert("A".to_string(), snap("failed", true, true, false));
        let compiled = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "s".to_string(),
            variables: BTreeMap::new(),
            states: BTreeMap::new(),
        };
        let (entries, _) = build_entries_from_tasks(
            &tasks,
            &on_disk,
            &|t: &str| format!("parent.{}", t),
            FailurePolicy::SkipDependents,
            &[],
            &compiled,
        );
        let b = entries
            .iter()
            .find(|e| e.name == "parent.B")
            .expect("B entry present");
        assert_eq!(b.skipped_because.as_deref(), Some("parent.A"));
        assert_eq!(b.skipped_because_chain, vec!["parent.A".to_string()]);

        let c = entries
            .iter()
            .find(|e| e.name == "parent.C")
            .expect("C entry present");
        // Direct blocker is B (the waits_on of C), but the chain
        // walks through the skipped B to reach the root failure A.
        assert_eq!(c.skipped_because.as_deref(), Some("parent.B"));
        assert!(
            c.skipped_because_chain.contains(&"parent.A".to_string()),
            "chain walks upstream through skipped ancestors to the root failure: {:?}",
            c.skipped_because_chain
        );
    }

    #[test]
    fn gate_output_reason_source_vocabulary_complete() {
        // Each of these reason_source values lands in at least one
        // per-child entry under the right conditions.
        // - failed: state_name
        // - skipped: skipped
        // - spawn_failed: not_spawned
        // - failed with a recorded failure_reason: failure_reason. That
        //   value is set by build_children_complete_output from the
        //   child's recorded result (koto#278), not by the entry builders
        //   this test drives, so only its JSON round-trip is checked here;
        //   tests/batch_failure_reason_test.rs covers it end to end.
        // - cancelled: cancelled, set in the same place, and covered end
        //   to end by tests/batch_cancelled_child_test.rs.
        let entry_state_name = ChildGateEntry {
            name: "p.a".to_string(),
            state: "failed".to_string(),
            complete: true,
            outcome: TaskOutcome::Failure,
            failure_mode: Some("failed".to_string()),
            reason: Some("failed".to_string()),
            skipped_because: None,
            blocked_by: None,
            skipped_because_chain: Vec::new(),
            reason_source: Some("state_name".to_string()),
            result: None,
        };
        let entry_skipped = ChildGateEntry {
            name: "p.b".to_string(),
            state: "skipped".to_string(),
            complete: true,
            outcome: TaskOutcome::Skipped,
            failure_mode: None,
            reason: None,
            skipped_because: Some("p.a".to_string()),
            blocked_by: None,
            skipped_because_chain: vec!["p.a".to_string()],
            reason_source: Some("skipped".to_string()),
            result: None,
        };
        let entry_not_spawned = ChildGateEntry {
            name: "p.c".to_string(),
            state: String::new(),
            complete: false,
            outcome: TaskOutcome::SpawnFailed,
            failure_mode: None,
            reason: None,
            skipped_because: None,
            blocked_by: None,
            skipped_because_chain: Vec::new(),
            reason_source: Some("not_spawned".to_string()),
            result: None,
        };
        for (entry, want) in [
            (&entry_state_name, "state_name"),
            (&entry_skipped, "skipped"),
            (&entry_not_spawned, "not_spawned"),
        ] {
            let json = child_entry_to_json(entry);
            assert_eq!(
                json["reason_source"].as_str(),
                Some(want),
                "reason_source projection for {}",
                entry.name
            );
        }
        // The failure_reason variant: verify its JSON round-trip through
        // ChildGateEntry.
        let entry_failure_reason = ChildGateEntry {
            reason_source: Some("failure_reason".to_string()),
            result: None,
            ..entry_state_name.clone()
        };
        let j = child_entry_to_json(&entry_failure_reason);
        assert_eq!(j["reason_source"].as_str(), Some("failure_reason"));
    }

    #[test]
    fn task_outcome_spawn_failed_round_trip() {
        // Issue #15 AC3: ChildOutcome/TaskOutcome enum round-trips
        // `spawn_failed` through serde.
        let outcome = TaskOutcome::SpawnFailed;
        let s = serde_json::to_string(&outcome).unwrap();
        assert_eq!(s, "\"spawn_failed\"");
        let back: TaskOutcome = serde_json::from_str(&s).unwrap();
        assert_eq!(back, TaskOutcome::SpawnFailed);
    }

    #[test]
    fn gate_output_fallback_from_disk_no_hook() {
        // With no hook (no task list), children are enumerated from
        // disk. Non-terminal children project to Pending (legacy
        // behavior); terminal-success to Success; failure/skipped
        // templates to Failure/Skipped.
        let order = vec!["x".to_string(), "y".to_string(), "z".to_string()];
        let mut on_disk: HashMap<String, ChildSnapshot> = HashMap::new();
        on_disk.insert("x".to_string(), snap("done", true, false, false));
        on_disk.insert("y".to_string(), snap("failed", true, true, false));
        on_disk.insert("z".to_string(), snap("work", false, false, false));
        let task_to_session: HashMap<String, String> =
            order.iter().map(|n| (n.clone(), n.clone())).collect();
        let entries = build_entries_from_disk(&order, &on_disk, &task_to_session);
        assert_eq!(entries.len(), 3);
        let x = entries.iter().find(|e| e.name == "x").unwrap();
        assert!(matches!(x.outcome, TaskOutcome::Success));
        let y = entries.iter().find(|e| e.name == "y").unwrap();
        assert!(matches!(y.outcome, TaskOutcome::Failure));
        assert_eq!(y.failure_mode.as_deref(), Some("failed"));
        assert_eq!(y.reason_source.as_deref(), Some("state_name"));
        let z = entries.iter().find(|e| e.name == "z").unwrap();
        // Running collapses to Pending in the wire-level aggregation
        // step; the pre-aggregation outcome is Running here.
        assert!(matches!(z.outcome, TaskOutcome::Running));
    }

    // --------- Issue #16: SchedulerOutcome JSON round-trip and shape
    //                      snapshot tests
    // -----------------------------------------------------------------

    #[test]
    fn scheduler_outcome_json_round_trip_with_all_new_fields() {
        // Build a SchedulerOutcome::Scheduled with every field
        // populated so the snapshot pins the canonical wire shape.
        let mut entries: BTreeMap<String, EntryOutcome> = BTreeMap::new();
        entries.insert("task-a".to_string(), EntryOutcome::Accepted);
        entries.insert("task-b".to_string(), EntryOutcome::AlreadyRunning);
        entries.insert(
            "task-c".to_string(),
            EntryOutcome::Blocked {
                waits_on: vec!["task-a".to_string()],
            },
        );
        entries.insert(
            "task-d".to_string(),
            EntryOutcome::Errored {
                kind: "io_error".to_string(),
            },
        );
        entries.insert("task-e".to_string(), EntryOutcome::Respawning);
        entries.insert("task-f".to_string(), EntryOutcome::AlreadyTerminalSuccess);
        entries.insert("task-g".to_string(), EntryOutcome::AlreadyTerminalFailure);
        entries.insert("task-h".to_string(), EntryOutcome::AlreadySkipped);
        let feedback = SchedulerFeedback {
            entries,
            orphan_candidates: vec![OrphanCandidate {
                name: "ghost".to_string(),
                reason: "not in current task list".to_string(),
            }],
        };
        let outcome = SchedulerOutcome::Scheduled {
            spawned_this_tick: vec!["parent.task-a".to_string()],
            materialized_children: vec![MaterializedChild {
                name: "parent.task-a".to_string(),
                task: "task-a".to_string(),
                outcome: TaskOutcome::Running,
                state: Some("work".to_string()),
                waits_on: vec![],
                ready_to_drive: true,
                role: Some(ChildRole::Worker),
                subbatch_status: None,
                kept: None,
                cancelled: false,
            }],
            errored: vec![],
            warnings: vec![],
            reclassified_this_tick: true,
            feedback,
        };
        // Round-trip through JSON.
        let json = serde_json::to_string(&outcome).expect("serialize");
        let back: SchedulerOutcome = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(outcome, back);
        // Pin wire-level expectations: new fields are present.
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["kind"], "scheduled");
        assert!(v["spawned_this_tick"].is_array());
        assert!(v["materialized_children"].is_array());
        assert!(v["feedback"].is_object());
        assert!(v["feedback"]["entries"].is_object());
        assert!(v["feedback"]["orphan_candidates"].is_array());
        assert_eq!(
            v["feedback"]["entries"]["task-a"]["outcome"], "accepted",
            "accepted variant serializes as tagged outcome"
        );
        assert_eq!(v["feedback"]["entries"]["task-c"]["outcome"], "blocked");
        assert_eq!(v["feedback"]["entries"]["task-c"]["waits_on"][0], "task-a");
        assert_eq!(v["feedback"]["entries"]["task-d"]["kind"], "io_error");
        assert_eq!(v["feedback"]["orphan_candidates"][0]["name"], "ghost");
        assert_eq!(
            v["feedback"]["orphan_candidates"][0]["reason"],
            "not in current task list"
        );
        // MaterializedChild.role + subbatch_status serialize correctly.
        let mc0 = &v["materialized_children"][0];
        assert_eq!(mc0["role"], "worker");
        // subbatch_status: None is omitted, and so is kept.
        assert!(mc0.get("subbatch_status").is_none());
        assert!(mc0.get("kept").is_none());
    }

    /// The message of a child kept for `holds` and `unreadable`.
    fn kept_text(
        holds: &[(crate::decisions::questions::Held, &str)],
        unreadable: &[&str],
    ) -> String {
        use crate::decisions::questions::{Held, Hold, Orphans};
        let holds = holds
            .iter()
            .map(|(held, identity)| Hold {
                identity: identity.to_string(),
                held: *held,
                raiser: "asker".to_string(),
                answer: (*held == Held::PersonAnswer).then(|| "s/1".to_string()),
                by: matches!(held, Held::ContinuedAnswer | Held::ContinuedPassUp)
                    .then(|| "later".to_string()),
            })
            .collect();
        kept_message(
            "p.B",
            &Orphans {
                holds,
                unreadable: unreadable.iter().map(|u| u.to_string()).collect(),
                ..Default::default()
            },
        )
    }

    const KEEPS_IN_TURN: &str = ". What closes a question can keep the child too when it's \
                                 recorded in the child itself: a person's answer then does so \
                                 until the child finishes, so keep driving it";

    #[test]
    fn a_kept_childs_message_says_what_ends_each_kind_of_hold() {
        use crate::decisions::questions::Held;
        for (held, ends) in [
            (Held::Raised, "once a/1 is answered or withdrawn"),
            (Held::PassUp, "once a/1 is answered or withdrawn"),
            (
                Held::Answer,
                "once the question a/1 is reversed or the session that asked is removed",
            ),
            (Held::PersonAnswer, "It stays until the child finishes"),
            (
                Held::ContinuedAnswer,
                "once the session that raised a/1 is removed",
            ),
            (
                Held::ContinuedPassUp,
                "once the session that raised a/1 withdraws it or is removed",
            ),
        ] {
            let text = kept_text(&[(held, "a/1")], &[]);
            assert!(text.starts_with("child 'p.B' keeps running"), "{text}");
            assert!(text.contains(ends), "{held:?}: {text}");
            assert!(!text.contains("--force"), "{text}");
            // Said wherever closing a question is what frees the child.
            assert_eq!(
                text.contains(KEEPS_IN_TURN),
                matches!(held, Held::Raised | Held::PassUp | Held::ContinuedPassUp),
                "{held:?}: {text}"
            );
            assert!(!text.contains("takes over"), "{held:?}: {text}");
        }
        let text = kept_text(&[], &["the decisions of 'p.B' can't be read"]);
        assert!(
            text.contains("the decisions of 'p.B' can't be read")
                && text.ends_with("once those decisions can be read and hold nothing"),
            "{text}"
        );
    }

    #[test]
    fn a_kept_childs_message_names_every_condition_unless_one_never_ends() {
        use crate::decisions::questions::Held;
        let text = kept_text(
            &[
                (Held::Raised, "a/1"),
                (Held::Raised, "a/2"),
                (Held::Answer, "b/1"),
                (Held::Answer, "b/2"),
            ],
            &["c/1 can't be read"],
        );
        let ends = format!(
            "once a/1 and a/2 are answered or withdrawn, and each of the questions b/1 and b/2 is \
             reversed or the session that asked is removed, and those decisions can be read and \
             hold nothing{KEEPS_IN_TURN}"
        );
        assert!(text.ends_with(&ends), "{text}");
        // Answering a/1 wouldn't free a child that holds a person's answer.
        let text = kept_text(&[(Held::Raised, "a/1"), (Held::PersonAnswer, "b/1")], &[]);
        assert!(text.contains("until the child finishes"), "{text}");
        assert!(!text.contains("answered or withdrawn"), "{text}");
    }

    /// A child that raised a question and passed it up holds it twice, and
    /// has one thing to wait for.
    #[test]
    fn a_kept_childs_message_names_a_question_held_twice_once() {
        use crate::decisions::questions::Held;
        let text = kept_text(&[(Held::Raised, "a/1"), (Held::PassUp, "a/1")], &[]);
        assert!(text.contains("once a/1 is answered or withdrawn"), "{text}");
        let text = kept_text(
            &[
                (Held::Raised, "a/1"),
                (Held::Raised, "a/2"),
                (Held::PassUp, "a/1"),
            ],
            &[],
        );
        assert!(
            text.contains("once a/1 and a/2 are answered or withdrawn"),
            "{text}"
        );
    }

    /// Being able to read a removed child's items doesn't free the child:
    /// they can turn out to hold something. The condition is named beside
    /// the others too.
    #[test]
    fn a_kept_childs_message_says_what_copies_it_cant_read_wait_for() {
        use crate::decisions::children::orphaned::{HeldCopies, Orphaned};
        use crate::decisions::questions::Orphans;
        const READ: &str = "a read shows that the child holds no undecided item of a removed \
                            child and owes no copy";
        let text = |orphaned: Vec<Orphaned>| {
            let copies = HeldCopies {
                orphaned,
                unreadable: vec!["the copies of 'p.B' can't be read".to_string()],
                ..HeldCopies::EMPTY
            };
            kept_message(
                "p.B",
                &Orphans {
                    copies,
                    ..Default::default()
                },
            )
        };
        let alone = text(Vec::new());
        assert!(alone.ends_with(&format!("once {READ}")), "{alone}");
        let beside = text(vec![Orphaned {
            identity: "gone/1".to_string(),
            what: "question",
            child: "p.B.x".to_string(),
            child_prefix: String::new(),
        }]);
        assert!(
            beside.contains("koto decisions inherit gone/1 --in p.B")
                && beside.contains(&format!(", and {READ}. An item the child takes over")),
            "{beside}"
        );
    }

    /// Taking over a removed child's item doesn't free the child: the item is
    /// then its own open one.
    #[test]
    fn a_kept_childs_message_says_what_taking_over_an_item_does() {
        use crate::decisions::children::orphaned::{HeldCopies, Orphaned};
        use crate::decisions::questions::Orphans;
        let copies = HeldCopies {
            orphaned: vec![Orphaned {
                identity: "gone/1".to_string(),
                what: "question",
                child: "p.B.x".to_string(),
                child_prefix: String::new(),
            }],
            ..HeldCopies::EMPTY
        };
        let text = kept_message(
            "p.B",
            &Orphans {
                copies,
                ..Default::default()
            },
        );
        assert!(
            text.contains("koto decisions inherit gone/1 --in p.B")
                && text.contains("koto decisions dismiss gone/1 --in p.B"),
            "{text}"
        );
        let ends = format!(
            ". An item the child takes over is its own from then on and has to be closed \
             too{KEEPS_IN_TURN}"
        );
        assert!(text.ends_with(&ends), "{text}");
    }

    #[test]
    fn orphan_candidate_serializes_with_name_and_reason() {
        let oc = OrphanCandidate {
            name: "leftover".to_string(),
            reason: "not in current task list".to_string(),
        };
        let v = serde_json::to_value(&oc).unwrap();
        assert_eq!(v["name"], "leftover");
        assert_eq!(v["reason"], "not in current task list");
    }

    #[test]
    fn child_role_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(ChildRole::Worker).unwrap(),
            serde_json::json!("worker")
        );
        assert_eq!(
            serde_json::to_value(ChildRole::Coordinator).unwrap(),
            serde_json::json!("coordinator")
        );
    }

    #[test]
    fn batch_summary_serializes_four_counts() {
        let s = BatchSummary {
            success: 2,
            failed: 1,
            skipped: 0,
            pending: 3,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["success"], 2);
        assert_eq!(v["failed"], 1);
        assert_eq!(v["skipped"], 0);
        assert_eq!(v["pending"], 3);
    }

    #[test]
    fn scheduler_tick_summary_round_trips() {
        use crate::engine::types::SchedulerTickSummary;
        let s = SchedulerTickSummary {
            spawned_count: 3,
            errored_count: 1,
            skipped_count: 2,
            reclassified: true,
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: SchedulerTickSummary = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn scheduler_ran_event_round_trips() {
        use crate::engine::types::{Event, EventPayload, SchedulerTickSummary};
        let ev = Event {
            seq: 42,
            timestamp: "2026-04-14T00:00:00Z".to_string(),
            event_type: "scheduler_ran".to_string(),
            payload: EventPayload::SchedulerRan {
                state: "dispatch".to_string(),
                tick_summary: SchedulerTickSummary {
                    spawned_count: 1,
                    errored_count: 0,
                    skipped_count: 0,
                    reclassified: true,
                },
                timestamp: "2026-04-14T00:00:00Z".to_string(),
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(
            json.contains("\"type\":\"scheduler_ran\""),
            "event type string must match: {}",
            json
        );
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, back);
    }

    #[test]
    fn build_feedback_entries_returns_one_per_task_in_submission() {
        // Four tasks: a spawned this tick, b blocked, c already
        // running (on disk, non-terminal), d errored.
        let tasks = vec![
            task("a", &[]),
            task("b", &["a"]),
            task("c", &[]),
            task("d", &[]),
        ];
        let mut classifications: HashMap<String, TaskClassification> = HashMap::new();
        classifications.insert("a".to_string(), TaskClassification::Running);
        classifications.insert("b".to_string(), TaskClassification::BlockedByDep);
        classifications.insert("c".to_string(), TaskClassification::Running);
        classifications.insert("d".to_string(), TaskClassification::Failure);
        // snapshots: 'c' exists on disk non-terminal.
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        snapshots.insert(
            "c".to_string(),
            ChildSnapshot {
                current_state: "work".to_string(),
                terminal: false,
                failure: false,
                skipped_marker: false,
                spawn_entry: None,
            },
        );
        let errored = vec![TaskSpawnError::new(
            "parent.d",
            crate::cli::task_spawn_error::SpawnErrorKind::IoError,
            "boom",
        )];
        let spawned = vec!["parent.a".to_string()];
        let out = build_feedback_entries(
            &tasks,
            &classifications,
            &snapshots,
            &errored,
            &spawned,
            |t: &str| format!("parent.{}", t),
        );
        assert_eq!(out.len(), 4);
        assert!(matches!(out.get("a"), Some(EntryOutcome::Accepted)));
        assert!(matches!(out.get("b"), Some(EntryOutcome::Blocked { .. })));
        assert!(matches!(out.get("c"), Some(EntryOutcome::AlreadyRunning)));
        match out.get("d") {
            Some(EntryOutcome::Errored { kind }) => assert_eq!(kind, "io_error"),
            other => panic!("expected Errored, got {:?}", other),
        }
    }

    // --------- Issue #17: BatchFinalized helpers ---------------------

    /// The task names of the batch the retry fixtures name (`A`).
    fn tasks_a() -> Vec<String> {
        vec!["A".to_string()]
    }

    fn bf_event(seq: u64, ts: &str) -> Event {
        Event {
            seq,
            timestamp: ts.to_string(),
            event_type: "batch_finalized".to_string(),
            payload: EventPayload::BatchFinalized {
                state: "plan".to_string(),
                view: serde_json::json!({}),
                timestamp: ts.to_string(),
                superseded_by: None,
            },
            idempotency_hash: None,
        }
    }

    fn retry_evidence_event(seq: u64, ts: &str) -> Event {
        let mut fields: HashMap<String, serde_json::Value> = HashMap::new();
        fields.insert(
            "retry_failed".to_string(),
            serde_json::json!({"children": ["A"]}),
        );
        Event {
            seq,
            timestamp: ts.to_string(),
            event_type: "evidence_submitted".to_string(),
            payload: EventPayload::EvidenceSubmitted {
                state: "plan".to_string(),
                fields,
                submitter_cwd: None,
                source: None,
                exported_fields: None,
            },
            idempotency_hash: None,
        }
    }

    #[test]
    fn should_append_batch_finalized_when_no_prior_event() {
        let events: Vec<Event> = vec![];
        assert!(should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &serde_json::json!({})
        ));
        // all_complete false short-circuits.
        assert!(!should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            false,
            &serde_json::json!({})
        ));
    }

    #[test]
    fn should_not_append_batch_finalized_when_prior_not_invalidated() {
        let events = vec![bf_event(5, "2026-04-14T10:00:00Z")];
        assert!(!should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &serde_json::json!({})
        ));
    }

    #[test]
    fn should_append_batch_finalized_when_retry_intervened() {
        let events = vec![
            bf_event(5, "2026-04-14T10:00:00Z"),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
        ];
        assert!(should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &serde_json::json!({})
        ));
    }

    fn bf_event_for(seq: u64, state: &str, view: serde_json::Value) -> Event {
        let mut e = bf_event(seq, "2026-04-14T10:00:00Z");
        if let EventPayload::BatchFinalized {
            state: s, view: v, ..
        } = &mut e.payload
        {
            *s = state.to_string();
            *v = view;
        }
        e
    }

    fn view_of(children: &[(&str, &str)]) -> serde_json::Value {
        serde_json::json!({
            "children": children
                .iter()
                .map(|(n, o)| serde_json::json!({"name": n, "outcome": o, "state": "done"}))
                .collect::<Vec<_>>()
        })
    }

    #[test]
    fn another_states_batch_finalized_does_not_suppress_this_one() {
        // Issue #275: a second batching state's batch is its own.
        let first = view_of(&[("p.b1-A", "success")]);
        let events = vec![bf_event_for(5, "plan1", first.clone())];
        let second = view_of(&[("p.b2-B", "failure")]);
        assert!(should_append_batch_finalized(
            &events,
            "plan2",
            &tasks_a(),
            true,
            &second
        ));
        assert!(!should_append_batch_finalized(
            &events,
            "plan1",
            &tasks_a(),
            true,
            &first
        ));
    }

    #[test]
    fn another_states_record_with_the_same_outcomes_does_not_count() {
        // Per-state scoping on its own: the outcomes match, so only the
        // state filter tells the two batches apart (Issue #275).
        let view = view_of(&[("p.A", "success")]);
        let events = vec![bf_event_for(5, "plan1", view.clone())];
        assert!(should_append_batch_finalized(
            &events,
            "plan2",
            &tasks_a(),
            true,
            &view
        ));
    }

    #[test]
    fn a_retry_of_another_batchs_children_does_not_reopen_this_one() {
        // The retry fixture names child `A`. A batch of `B` is not retried
        // by it; a batch that holds `A` is.
        let view = view_of(&[("p.B", "success")]);
        let events = vec![
            bf_event_for(5, "plan", view.clone()),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
        ];
        let tasks_b = vec!["B".to_string()];
        assert!(!should_append_batch_finalized(
            &events, "plan", &tasks_b, true, &view
        ));
        assert!(should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &view
        ));
    }

    /// koto#277: the retry offered outside the batching state comes from the
    /// most recent recorded batch, names only children that exist, and is
    /// withdrawn once a retry or a rewind has started that batch over.
    #[test]
    fn retryable_children_after_batch_follows_the_recorded_batch() {
        let when = |key: &str| {
            let mut w = BTreeMap::new();
            w.insert(key.to_string(), serde_json::json!("present"));
            Some(w)
        };
        let retry_to = |target: &str| crate::template::types::Transition {
            target: target.to_string(),
            when: when("evidence.retry_failed"),
            context_assignments: BTreeMap::new(),
        };
        let some_accepts = || Some(BTreeMap::new());
        let mut states = BTreeMap::new();
        states.insert(
            "analyze".to_string(),
            TemplateState {
                transitions: vec![retry_to("plan")],
                accepts: some_accepts(),
                ..TemplateState::default()
            },
        );
        // Routes a retry, but to a different batching state.
        states.insert(
            "elsewhere".to_string(),
            TemplateState {
                transitions: vec![retry_to("other_plan")],
                accepts: some_accepts(),
                ..TemplateState::default()
            },
        );
        // Routes a retry to the right state but takes no evidence.
        states.insert(
            "gate_only".to_string(),
            TemplateState {
                transitions: vec![retry_to("plan")],
                ..TemplateState::default()
            },
        );
        // Takes evidence but routes no retry.
        states.insert(
            "report".to_string(),
            TemplateState {
                accepts: some_accepts(),
                ..TemplateState::default()
            },
        );
        let template = CompiledTemplate {
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "analyze".to_string(),
            variables: BTreeMap::new(),
            states,
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
        };
        let child = |name: &str, outcome: &str| serde_json::json!({"name": name, "state": "x", "complete": true, "outcome": outcome});
        let view = serde_json::json!({
            "children": [
                child("p.A", "failure"),
                child("p.B", "success"),
                child("p.C", "skipped"),
            ]
        });
        let recorded = vec![bf_event_for(5, "plan", view)];
        let all_exist = |_: &str| true;
        let offered = |events: &[Event], state: &str| {
            retryable_children_after_batch(events, &template, state, "p", &all_exist)
        };
        assert_eq!(
            offered(&recorded, "analyze"),
            vec!["A".to_string(), "C".to_string()]
        );
        // A skipped dependent with no session (no skip marker was written)
        // is left out; retrying its upstream brings it back.
        let only_a = |name: &str| name == "p.A";
        assert_eq!(
            retryable_children_after_batch(&recorded, &template, "analyze", "p", &only_a),
            vec!["A".to_string()]
        );
        // No retry route, a route to another batching state, or no accepts
        // block: nothing is offered.
        assert!(offered(&recorded, "report").is_empty());
        assert!(offered(&recorded, "elsewhere").is_empty());
        assert!(offered(&recorded, "gate_only").is_empty());

        // A retry after the recorded batch starts it over.
        let mut retried = recorded.clone();
        retried.push(retry_evidence_event(7, "2026-04-14T10:05:00Z"));
        assert!(offered(&retried, "analyze").is_empty());

        // So does a rewind of the parent.
        let mut rewound = recorded.clone();
        rewound.push(Event {
            seq: 8,
            timestamp: "2026-04-14T10:06:00Z".to_string(),
            event_type: "rewound".to_string(),
            payload: EventPayload::Rewound {
                from: "analyze".to_string(),
                to: "plan".to_string(),
                rationale: None,
                opens_epoch: None,
            },
            idempotency_hash: None,
        });
        assert!(offered(&rewound, "analyze").is_empty());

        // No recorded batch, nothing to offer.
        assert!(offered(&[], "analyze").is_empty());
    }

    #[test]
    fn a_changed_outcome_records_the_batch_again() {
        // A new task list on a later visit, with no retry or rewind in
        // between: the batch now holds a different child.
        let before = view_of(&[("p.A", "failure")]);
        let events = vec![bf_event_for(5, "plan", before)];
        let after = view_of(&[("p.C", "success")]);
        assert!(should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &after
        ));
    }

    #[test]
    fn the_same_outcome_does_not_record_again() {
        // Coming back to a state whose batch has not changed, or a view
        // rebuilt with different result text, is the same batch.
        let recorded = view_of(&[("p.B", "success"), ("p.A", "failure")]);
        let events = vec![bf_event_for(5, "plan", recorded)];
        let mut rebuilt = view_of(&[("p.A", "failure"), ("p.B", "success")]);
        rebuilt["children"][0]["state"] = serde_json::json!("failed");
        assert!(!should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &rebuilt
        ));
    }

    #[test]
    fn a_failed_childs_reason_arriving_late_records_the_batch_again() {
        // A tick saw the child's terminal transition before its recorded
        // failure_reason: the view froze with the state name. Once the record
        // lands the source changes and the batch is recorded again (koto#278).
        let mut early = view_of(&[("p.A", "failure")]);
        early["children"][0]["reason_source"] = serde_json::json!("state_name");
        early["children"][0]["reason"] = serde_json::json!("failed");
        let events = vec![bf_event_for(5, "plan", early.clone())];
        let mut late = early.clone();
        late["children"][0]["reason_source"] = serde_json::json!("failure_reason");
        late["children"][0]["reason"] = serde_json::json!("disk full");
        assert!(should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &late
        ));

        // A view frozen before `reason` existed has the same source as one
        // read now, so upgrading records nothing new.
        let mut old = early.clone();
        old["children"][0].as_object_mut().unwrap().remove("reason");
        let events = vec![bf_event_for(5, "plan", old)];
        assert!(!should_append_batch_finalized(
            &events,
            "plan",
            &tasks_a(),
            true,
            &early
        ));
    }

    #[test]
    fn find_most_recent_batch_finalized_returns_latest() {
        let events = vec![
            bf_event(5, "2026-04-14T10:00:00Z"),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
            bf_event(12, "2026-04-14T10:10:00Z"),
        ];
        let latest = find_most_recent_batch_finalized(&events).expect("latest exists");
        assert_eq!(latest.seq, 12);
    }

    #[test]
    fn annotate_superseded_by_marks_prior_batch_finalized() {
        // Scenario: BatchFinalized (seq 5) → retry evidence (seq 7)
        // → BatchFinalized (seq 12). The first BatchFinalized should
        // be annotated with superseded_by pointing at seq 7 (the
        // retry), which is the FIRST invalidator after it. The second
        // BatchFinalized is still the most recent and no invalidator
        // follows it, so it stays unmarked.
        let events = vec![
            bf_event(5, "2026-04-14T10:00:00Z"),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
            bf_event(12, "2026-04-14T10:10:00Z"),
        ];
        let annotated = annotate_superseded_batch_finalized(&events);
        match &annotated[0].payload {
            EventPayload::BatchFinalized { superseded_by, .. } => {
                let sup = superseded_by.as_ref().expect("prior BF must be marked");
                assert_eq!(sup.seq, 7);
                assert_eq!(sup.event_type, "evidence_submitted");
            }
            other => panic!("expected BatchFinalized, got {:?}", other),
        }
        match &annotated[2].payload {
            EventPayload::BatchFinalized { superseded_by, .. } => {
                assert!(
                    superseded_by.is_none(),
                    "most recent BatchFinalized must not be superseded"
                );
            }
            other => panic!("expected BatchFinalized, got {:?}", other),
        }
    }

    #[test]
    fn annotate_superseded_by_marks_batch_finalized_when_later_invalidator_exists() {
        // Stale window: BatchFinalized (seq 5) followed by a retry
        // (seq 7) but no new BatchFinalized yet. The event is still
        // stale; `superseded_by` points at the retry.
        let events = vec![
            bf_event(5, "2026-04-14T10:00:00Z"),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
        ];
        let annotated = annotate_superseded_batch_finalized(&events);
        match &annotated[0].payload {
            EventPayload::BatchFinalized { superseded_by, .. } => {
                let sup = superseded_by.as_ref().expect("stale BF must be marked");
                assert_eq!(sup.seq, 7);
            }
            other => panic!("expected BatchFinalized, got {:?}", other),
        }
    }

    #[test]
    fn derive_batch_phase_active_when_no_batch_finalized() {
        let events: Vec<Event> = vec![];
        assert_eq!(derive_batch_phase(&events), "active");
    }

    #[test]
    fn derive_batch_phase_final_once_batch_finalized_appended() {
        let events = vec![bf_event(5, "2026-04-14T10:00:00Z")];
        assert_eq!(derive_batch_phase(&events), "final");
        // Sticky across retries: phase stays final even after a retry
        // invalidates the prior finalization (design Decision 13).
        let events_with_retry = vec![
            bf_event(5, "2026-04-14T10:00:00Z"),
            retry_evidence_event(7, "2026-04-14T10:05:00Z"),
        ];
        assert_eq!(derive_batch_phase(&events_with_retry), "final");
    }

    #[test]
    fn batch_final_view_from_gate_output_round_trip() {
        // Serialized gate output round-trips through BatchFinalView.
        let gate_output = serde_json::json!({
            "total": 2,
            "completed": 2,
            "pending": 0,
            "success": 1,
            "failed": 1,
            "skipped": 0,
            "blocked": 0,
            "spawn_failed": 0,
            "all_complete": true,
            "all_success": false,
            "any_failed": true,
            "any_skipped": false,
            "any_spawn_failed": false,
            "needs_attention": true,
            "children": [],
        });
        let view = BatchFinalView::from_gate_output(&gate_output).expect("parses");
        assert_eq!(view.total, 2);
        assert_eq!(view.completed, 2);
        assert_eq!(view.failed, 1);
        assert!(view.all_complete);
        assert!(!view.all_success);
        assert!(view.any_failed);
        // Serialize → deserialize round-trip.
        let json = serde_json::to_string(&view).unwrap();
        let back: BatchFinalView = serde_json::from_str(&json).unwrap();
        assert_eq!(view, back);
    }

    // --- Issue #20: repair_half_initialized_children + tempfile sweep ---
    //
    // These tests exercise `sweep_stale_tempfiles` and
    // `repair_half_initialized_children` directly against a
    // `LocalBackend` on a tempdir. The sweep helper takes `now` as an
    // explicit parameter so tests can simulate age windows without
    // touching filesystem mtimes.

    use crate::engine::persistence;
    use crate::engine::types::StateFileHeader;
    use crate::session::state_file_name;
    use tempfile::TempDir;

    /// Write a header-only state file for `id` under `base_dir`.
    /// Produces the "half-initialised" shape: the header line is
    /// present but no events follow.
    fn write_half_init_state_file(base_dir: &std::path::Path, id: &str) {
        let session_dir = base_dir.join(id);
        std::fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name(id));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: id.to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: Some("p".to_string()),
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();
    }

    #[test]
    fn sweep_keeps_tempfile_younger_than_threshold() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let young = dir.join(".koto-init-young.tmp");
        std::fs::write(&young, b"pending").unwrap();

        // `now` equals the file's mtime ± a few ms -> age is well
        // under 60 seconds. The file must survive.
        sweep_stale_tempfiles(dir, SystemTime::now());
        assert!(
            young.exists(),
            "young tempfile must not be swept (< 60s old)"
        );
    }

    #[test]
    fn sweep_removes_tempfile_older_than_threshold() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let old = dir.join(".koto-init-old.tmp");
        std::fs::write(&old, b"stale from crash").unwrap();

        // Advance `now` by 61 seconds to push the file over the
        // threshold without touching filesystem mtimes. This matches
        // what would happen naturally after a minute of uptime.
        let future_now = SystemTime::now() + Duration::from_secs(61);
        sweep_stale_tempfiles(dir, future_now);
        assert!(
            !old.exists(),
            "tempfile older than 60s must be removed by the sweep"
        );
    }

    #[test]
    fn sweep_ignores_non_koto_tempfiles() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let unrelated = dir.join("random.tmp");
        std::fs::write(&unrelated, b"not ours").unwrap();
        let also_unrelated = dir.join(".koto-something-else.json");
        std::fs::write(&also_unrelated, b"wrong suffix").unwrap();

        let future_now = SystemTime::now() + Duration::from_secs(300);
        sweep_stale_tempfiles(dir, future_now);

        assert!(
            unrelated.exists(),
            "files without the .koto- prefix must not be swept"
        );
        assert!(
            also_unrelated.exists(),
            "files without the .tmp suffix must not be swept"
        );
    }

    #[test]
    fn sweep_handles_missing_directory_silently() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist");
        // Must not panic on a non-existent directory.
        sweep_stale_tempfiles(&missing, SystemTime::now());
    }

    #[test]
    fn repair_deletes_half_initialized_child_state_file() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // Pre-Phase-1-style crash: parent spawned child "a" but
        // crashed after writing the header and before any event. The
        // session directory has a header-only state file.
        write_half_init_state_file(tmp.path(), "p.a");
        assert!(backend.exists("p.a"));
        let (_, events) = backend.read_events("p.a").unwrap();
        assert!(events.is_empty(), "precondition: header but no events");

        repair_half_initialized_children(&backend, "p", &["p.a".to_string()]);

        // After repair, the half-init child is gone. The scheduler
        // will classify the task as unspawned and re-initialise it on
        // the same tick via the normal Ready path.
        assert!(
            !backend.exists("p.a"),
            "half-init child must be deleted by repair"
        );
    }

    #[test]
    fn repair_preserves_fully_initialized_child_state_file() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // Write a header AND an event so the file looks like a
        // successfully-initialised child.
        let session_dir = tmp.path().join("p.b");
        std::fs::create_dir_all(&session_dir).unwrap();
        let state_path = session_dir.join(state_file_name("p.b"));
        let header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "p.b".to_string(),
            template_hash: "h".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: Some("p".to_string()),
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        persistence::append_header(&state_path, &header).unwrap();
        // Append a WorkflowInitialized event so the file is
        // non-empty on the event dimension.
        backend
            .append_event(
                "p.b",
                &EventPayload::WorkflowInitialized {
                    template_path: "child.md".to_string(),
                    variables: std::collections::HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();

        repair_half_initialized_children(&backend, "p", &["p.b".to_string()]);

        assert!(
            backend.exists("p.b"),
            "fully-initialised child must NOT be deleted"
        );
        let (_, events) = backend.read_events("p.b").unwrap();
        assert_eq!(events.len(), 1, "event must still be present");
    }

    #[test]
    fn repair_sweeps_tempfiles_in_parent_and_child_dirs() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // Parent session dir with a stale tempfile (simulate via age
        // by patching mtime). Also drop one in a submitted child's
        // session dir so we prove the sweep walks both scopes.
        std::fs::create_dir_all(tmp.path().join("p")).unwrap();
        std::fs::create_dir_all(tmp.path().join("p.c")).unwrap();
        let parent_tmp = tmp.path().join("p").join(".koto-init-parent.tmp");
        let child_tmp = tmp.path().join("p.c").join(".koto-init-child.tmp");
        std::fs::write(&parent_tmp, b"stale").unwrap();
        std::fs::write(&child_tmp, b"stale").unwrap();

        // Age the files out of the protection window by setting their
        // mtime to well in the past. `set_modified` is stable since
        // Rust 1.75 and lets us do this without pulling in filetime.
        let long_ago = SystemTime::now() - Duration::from_secs(300);
        std::fs::File::options()
            .write(true)
            .open(&parent_tmp)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&child_tmp)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();

        repair_half_initialized_children(&backend, "p", &["p.c".to_string()]);

        assert!(
            !parent_tmp.exists(),
            "stale tempfile in parent dir must be swept"
        );
        assert!(
            !child_tmp.exists(),
            "stale tempfile in child dir must be swept"
        );
    }

    #[test]
    fn repair_removes_nothing_under_a_name_that_isnt_a_sessions() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        std::fs::create_dir_all(&base).unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(base);
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(300);
        let kept = [tmp.path().join(".koto-a.tmp"), outside.join(".koto-b.tmp")];
        for path in &kept {
            std::fs::write(path, b"not koto's").unwrap();
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        let names = ["..", outside.to_str().unwrap()].map(String::from);
        repair_half_initialized_children(&backend, "p", &names);
        for path in &kept {
            assert!(path.exists(), "{}", path.display());
        }
    }

    /// A child's recorded name that leads to a folder elsewhere with a
    /// header-only log in it, which is what a half-started child looks like.
    #[test]
    fn repair_removes_no_folder_outside_the_sessions_folder() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("sessions");
        std::fs::create_dir_all(&base).unwrap();
        write_half_init_state_file(&base, "half");
        let backend = crate::session::local::LocalBackend::with_base_dir(base.clone());
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("note.txt"), b"keep").unwrap();
        let name = outside.to_str().unwrap().to_string();
        let log = std::fs::read(base.join("half").join(state_file_name("half"))).unwrap();
        for at in [
            outside.join(format!("koto-{name}.state.jsonl")),
            tmp.path().join("koto-...state.jsonl"),
        ] {
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, &log).unwrap();
        }
        repair_half_initialized_children(&backend, "p", &["..".to_string(), name]);
        assert_eq!(std::fs::read(outside.join("note.txt")).unwrap(), b"keep");
        assert!(tmp.path().join("koto-...state.jsonl").exists());
        assert!(base.join("half").exists());
    }

    #[test]
    fn repair_leaves_fresh_tempfiles_alone_during_concurrent_init() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // A concurrent `init_state_file` in a sibling tick is
        // represented by a very-recent `.koto-init-*.tmp` in the
        // child's session dir. The sweep must leave it alone.
        std::fs::create_dir_all(tmp.path().join("p.d")).unwrap();
        let in_flight = tmp.path().join("p.d").join(".koto-init-in-flight.tmp");
        std::fs::write(&in_flight, b"mid-write").unwrap();

        repair_half_initialized_children(&backend, "p", &["p.d".to_string()]);

        assert!(
            in_flight.exists(),
            "in-flight tempfile must survive the sweep (< 60s old)"
        );
    }

    // --------- Issue #134: ChildCompleted snapshot augmentation --------

    /// Helper: build a `ChildCompleted` event for tests. `outcome` is
    /// the snake_case wire form (`"success"`, `"failure"`, `"skipped"`)
    /// so each test reads like the JSONL it exercises; the helper
    /// re-projects it into the typed enum.
    fn child_completed_event(seq: u64, task_name: &str, outcome: &str, final_state: &str) -> Event {
        let outcome = match outcome {
            "success" => TerminalOutcome::Success,
            "failure" => TerminalOutcome::Failure,
            "skipped" => TerminalOutcome::Skipped,
            other => panic!("unknown outcome in test: {}", other),
        };
        Event {
            seq,
            timestamp: "2026-04-15T00:00:00Z".to_string(),
            event_type: "child_completed".to_string(),
            payload: EventPayload::ChildCompleted {
                child_name: format!("parent.{}", task_name),
                task_name: task_name.to_string(),
                outcome,
                final_state: final_state.to_string(),
                result: None,
                failure_reason: None,
                session_id: None,
            },
            idempotency_hash: None,
        }
    }

    /// AC5: a parent reads a completed child's auto-promoted result
    /// from its OWN `ChildCompleted.result` event, with the child
    /// session absent from disk (already auto-cleaned). The gate output
    /// inlines the result without the child log ever being opened or
    /// replayed.
    #[test]
    fn gate_inlines_child_result_without_replaying_child_log() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // A parent session on disk, no materialize_children hook (so the
        // fallback classification path runs), carrying a ChildCompleted
        // event whose `result` was auto-promoted on the child's terminal
        // tick. The child `parent.alpha` is deliberately NOT created on
        // disk: it has been auto-cleaned, so the only place the result
        // can be read from is the parent's own log.
        let parent_header = StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: "parent".to_string(),
            template_hash: "testhash".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: None,
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        };
        backend
            .init_state_file("parent", parent_header, vec![])
            .unwrap();
        // The parent dispatched one child, `alpha`, recorded as the
        // submitted task list on the converge state's evidence.
        backend
            .append_event(
                "parent",
                &EventPayload::EvidenceSubmitted {
                    state: "converge".to_string(),
                    fields: HashMap::from([(
                        "tasks".to_string(),
                        serde_json::json!([{"name": "alpha", "waits_on": []}]),
                    )]),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        // The child completed and was auto-cleaned; its auto-promoted
        // result rode the parent's ChildCompleted event.
        backend
            .append_event(
                "parent",
                &EventPayload::ChildCompleted {
                    child_name: "parent.alpha".to_string(),
                    task_name: "alpha".to_string(),
                    outcome: TerminalOutcome::Success,
                    final_state: "done".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "alpha evaluated 42".to_string(),
                        payload: Some(serde_json::json!({"score": 42})),
                    }),
                    failure_reason: None,
                    session_id: None,
                },
                "2026-01-01T00:00:02Z",
            )
            .unwrap();

        assert!(
            !backend.exists("parent.alpha"),
            "child must be absent from disk so the result can only come \
             from the parent's own ChildCompleted.result"
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();

        // Compiled template: the converge state declares a
        // materialize_children hook so the task-driven classification
        // path runs and names entries by composed `<parent>.<task>`.
        let converge = TemplateState {
            materialize_children: Some(MaterializeChildrenSpec {
                from_field: "tasks".to_string(),
                default_template: "child.md".to_string(),
                failure_policy: FailurePolicy::SkipDependents,
            }),
            ..TemplateState::default()
        };
        let mut states = BTreeMap::new();
        states.insert("converge".to_string(), converge);
        let template = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "parent".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "converge".to_string(),
            variables: BTreeMap::new(),
            states,
        };

        let (_all_complete, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        let children = output["children"].as_array().expect("children array");
        let entry = children
            .iter()
            .find(|c| c["name"] == "parent.alpha")
            .expect("entry for the cleaned-up child");
        assert_eq!(
            entry["result"]["summary"], "alpha evaluated 42",
            "the child's result must be inlined from the parent's own log"
        );
        assert_eq!(entry["result"]["status"], "success");
        assert_eq!(entry["result"]["payload"]["score"], 42);
    }

    /// Helper: a child header with `parent` as its parent_workflow.
    #[cfg(test)]
    fn child_header_for(parent: &str, child: &str) -> StateFileHeader {
        StateFileHeader {
            command_environment: None,
            schema_version: 1,
            workflow: child.to_string(),
            template_hash: "h".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            parent_workflow: Some(parent.to_string()),
            template_source_dir: None,
            template_source_file: None,
            origin: None,
            execution_dir: None,
            session_id: String::new(),
            intent: None,
            template_name: None,
            needs_agent: None,
            role: None,
            inputs: None,
            coordinator_of_record: None,
            requested_by: None,
            assignment_claim: None,
            dispatch_epoch: 0,
            priority: None,
            deadline: None,
            retry_count: None,
            agent_config: None,
            kind: None,
            holds_recorded: None,
            absorbed: Vec::new(),
            root: None,
            root_session_id: None,
            parent_session_id: None,
            respawn_generation: None,
        }
    }

    /// Helper: compiled parent template whose `converge` state declares a
    /// `materialize_children` hook so entries are named by composed
    /// `<parent>.<task>` identity.
    #[cfg(test)]
    fn converge_template(parent: &str) -> CompiledTemplate {
        let converge = TemplateState {
            materialize_children: Some(MaterializeChildrenSpec {
                from_field: "tasks".to_string(),
                default_template: "child.md".to_string(),
                failure_policy: FailurePolicy::SkipDependents,
            }),
            ..TemplateState::default()
        };
        let mut states = BTreeMap::new();
        states.insert("converge".to_string(), converge);
        CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: parent.to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "converge".to_string(),
            variables: BTreeMap::new(),
            states,
        }
    }

    /// Helper: parent session with a `converge` state whose evidence
    /// lists `tasks`, plus a terminal child of the parent still live on
    /// disk carrying its own `request_store.result` event.
    #[cfg(test)]
    fn setup_parent_with_live_terminal_child(
        backend: &crate::session::local::LocalBackend,
        child_result_event: EventPayload,
    ) {
        backend
            .init_state_file("parent", child_header_for("", "parent"), vec![])
            .unwrap();
        // strip parent_workflow on the parent itself.
        // (init via child_header_for("",..) set parent_workflow=Some(""))
        // Overwrite by re-initialising is awkward; instead the list scan
        // filters on parent_workflow == Some("parent"), and a parent
        // with parent_workflow Some("") is simply not its own child, so
        // it is harmless. Append the converge evidence next.
        backend
            .append_event(
                "parent",
                &EventPayload::EvidenceSubmitted {
                    state: "converge".to_string(),
                    fields: HashMap::from([(
                        "tasks".to_string(),
                        serde_json::json!([{"name": "alpha", "waits_on": []}]),
                    )]),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();

        // The child session, still LIVE on disk (not cleaned up). It is
        // terminal and carries its own request_store.result event.
        backend
            .init_state_file(
                "parent.alpha",
                child_header_for("parent", "parent.alpha"),
                vec![],
            )
            .unwrap();
        backend
            .append_event(
                "parent.alpha",
                &EventPayload::WorkflowInitialized {
                    template_path: "child.md".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
                "2026-01-01T00:00:02Z",
            )
            .unwrap();
        backend
            .append_event("parent.alpha", &child_result_event, "2026-01-01T00:00:03Z")
            .unwrap();
    }

    /// AC2 (live-child dereference): when the child session STILL EXISTS,
    /// the converge read dereferences the result from the child's OWN
    /// `request_store.result` event, NOT from the parent's
    /// `ChildCompleted.result`. Here the two copies carry different
    /// summaries; the live child's value must win.
    #[test]
    fn gate_prefers_live_child_request_store_result_over_parent_copy() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_parent_with_live_terminal_child(
            &backend,
            EventPayload::RequestStoreResult {
                result: WorkflowResult {
                    status: TerminalOutcome::Success,
                    summary: "LIVE child-log result".to_string(),
                    payload: Some(serde_json::json!({"score": 99})),
                },
                failure_reason: None,
            },
        );
        // Also append a ChildCompleted to the parent carrying a DIFFERENT
        // summary, so we can prove the live child's event is preferred.
        backend
            .append_event(
                "parent",
                &EventPayload::ChildCompleted {
                    child_name: "parent.alpha".to_string(),
                    task_name: "alpha".to_string(),
                    outcome: TerminalOutcome::Success,
                    final_state: "done".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "STALE parent copy".to_string(),
                        payload: None,
                    }),
                    failure_reason: None,
                    session_id: None,
                },
                "2026-01-01T00:00:04Z",
            )
            .unwrap();

        assert!(
            backend.exists("parent.alpha"),
            "child must be live on disk for this test"
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (_all_complete, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        let children = output["children"].as_array().expect("children array");
        let entry = children
            .iter()
            .find(|c| c["name"] == "parent.alpha")
            .expect("entry for the live child");
        assert_eq!(
            entry["result"]["summary"], "LIVE child-log result",
            "the live child's own request_store.result event must be preferred \
             over the parent's ChildCompleted.result copy"
        );
        assert_eq!(entry["result"]["payload"]["score"], 99);
    }

    /// AC4 (malformed-event skip): a `request_store.result` line with a
    /// malformed payload is a serde DESERIALIZATION FAILURE on that
    /// event — NOT the `Unknown` arm (which only catches unrecognized
    /// type STRINGS). Here the malformed line is the LAST line of the
    /// child log, so `read_events` recovers it under the truncated-final-
    /// line discipline (warn + return events up to it). The dereference
    /// then finds no `request_store.result`, and the converge falls back
    /// to the parent's `ChildCompleted.result` copy — the converge is
    /// not aborted. (The mid-log variant, where the malformed line is
    /// followed by valid lines and `read_events` returns `Err`, is
    /// covered by
    /// `mid_log_malformed_child_result_still_falls_back_to_parent_copy`.)
    ///
    /// The fixture's template path does not resolve, so the child's state
    /// cannot be classified either; that is what keeps the parent's copy
    /// eligible. A child whose log reads and whose template classifies is
    /// read only from its own log (see the inlining loop).
    /// A cleaned-up `<parent>.<task>` child of a parent WITHOUT a batch
    /// hook, known only from the parent's `ChildCompleted`, keeps its full
    /// name, so it matches the result copied under that name and is not
    /// left outstanding. Before the fix it was listed as `<task>` and never
    /// matched `result_by_child`, so the gate could never pass.
    #[test]
    fn a_cleaned_up_child_of_a_hookless_parent_matches_its_result() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());
        backend
            .init_state_file("p", child_header_for("", "p"), vec![])
            .unwrap();
        backend
            .append_event(
                "p",
                &EventPayload::ChildCompleted {
                    child_name: "p.t".to_string(),
                    task_name: "t".to_string(),
                    outcome: TerminalOutcome::Success,
                    final_state: "done".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "completed at done".to_string(),
                        payload: None,
                    }),
                    failure_reason: None,
                    session_id: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        assert!(!backend.exists("p.t"), "the child is gone from disk");

        // A parent template with no `materialize_children` hook.
        let mut states = BTreeMap::new();
        states.insert("wait".to_string(), TemplateState::default());
        let template = CompiledTemplate {
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "wait".to_string(),
            variables: BTreeMap::new(),
            states,
        };
        let (_, parent_events) = backend.read_events("p").unwrap();
        let (passes, output) =
            build_children_complete_output(&backend, "p", &parent_events, &template, "wait", None);

        let children = output["children"].as_array().expect("children array");
        assert_eq!(children.len(), 1, "{output}");
        assert_eq!(children[0]["name"], "p.t", "{output}");
        assert_eq!(
            children[0]["result"]["summary"], "completed at done",
            "{output}"
        );
        assert_eq!(output["outstanding"], serde_json::json!([]), "{output}");
        assert!(passes, "the gate passes once the result matches: {output}");
    }

    /// A cleaned-up failed child's reason comes from the parent's latest
    /// `ChildCompleted`, and a later record without one clears it: a child
    /// that failed with a reason, was retried, failed again without one and
    /// was then cleaned up reports its state name, not the first run's
    /// reason (koto#278).
    #[test]
    fn a_cleaned_up_childs_reason_is_its_latest_records() {
        let failed = |seq: u64, reason: Option<&str>| {
            (
                EventPayload::ChildCompleted {
                    child_name: "p.t".to_string(),
                    task_name: "t".to_string(),
                    outcome: TerminalOutcome::Failure,
                    final_state: "failed".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Failure,
                        summary: "failed at failed".to_string(),
                        payload: None,
                    }),
                    failure_reason: reason.map(str::to_string),
                    session_id: None,
                },
                format!("2026-01-01T00:00:0{seq}Z"),
            )
        };
        let mut states = BTreeMap::new();
        states.insert("wait".to_string(), TemplateState::default());
        let template = CompiledTemplate {
            format_version: 1,
            name: "p".to_string(),
            version: "1".to_string(),
            description: String::new(),
            initial_state: "wait".to_string(),
            variables: BTreeMap::new(),
            states,
            pass_env: Vec::new(),
            review_vocabulary: Default::default(),
        };
        let gate_entry = |records: &[(EventPayload, String)]| {
            let tmp = TempDir::new().unwrap();
            let backend =
                crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());
            backend
                .init_state_file("p", child_header_for("", "p"), vec![])
                .unwrap();
            for (payload, ts) in records {
                backend.append_event("p", payload, ts).unwrap();
            }
            let (_, parent_events) = backend.read_events("p").unwrap();
            let (_, output) = build_children_complete_output(
                &backend,
                "p",
                &parent_events,
                &template,
                "wait",
                None,
            );
            output["children"][0].clone()
        };

        let entry = gate_entry(&[failed(1, Some("first run"))]);
        assert_eq!(entry["reason"], "first run", "{entry}");
        assert_eq!(entry["reason_source"], "failure_reason", "{entry}");

        let entry = gate_entry(&[failed(1, Some("first run")), failed(2, None)]);
        assert_eq!(entry["reason"], "failed", "{entry}");
        assert_eq!(entry["reason_source"], "state_name", "{entry}");
        assert_eq!(entry["failure_mode"], "failed", "{entry}");
    }

    #[test]
    fn gate_skips_malformed_child_result_and_falls_back_to_parent_copy() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // Live child whose state-file carries a request_store.result LINE
        // with a malformed payload (missing the required `result` field).
        // Write it raw so deserialization of that event FAILS (it does
        // not route through the Unknown arm — the type string is
        // recognized).
        backend
            .init_state_file("parent", child_header_for("", "parent"), vec![])
            .unwrap();
        backend
            .append_event(
                "parent",
                &EventPayload::EvidenceSubmitted {
                    state: "converge".to_string(),
                    fields: HashMap::from([(
                        "tasks".to_string(),
                        serde_json::json!([{"name": "alpha", "waits_on": []}]),
                    )]),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        // The parent's fallback copy.
        backend
            .append_event(
                "parent",
                &EventPayload::ChildCompleted {
                    child_name: "parent.alpha".to_string(),
                    task_name: "alpha".to_string(),
                    outcome: TerminalOutcome::Success,
                    final_state: "done".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "parent fallback used".to_string(),
                        payload: None,
                    }),
                    failure_reason: None,
                    session_id: None,
                },
                "2026-01-01T00:00:02Z",
            )
            .unwrap();

        // Live child with a WorkflowInitialized event, then a malformed
        // request_store.result line appended directly to the state file.
        backend
            .init_state_file(
                "parent.alpha",
                child_header_for("parent", "parent.alpha"),
                vec![],
            )
            .unwrap();
        backend
            .append_event(
                "parent.alpha",
                &EventPayload::WorkflowInitialized {
                    template_path: "child.md".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
                "2026-01-01T00:00:03Z",
            )
            .unwrap();
        let child_path = tmp
            .path()
            .join("parent.alpha")
            .join(state_file_name("parent.alpha"));
        // `result` field omitted -> RequestStoreResultPayload
        // deserialization FAILS for this event. Because this is the LAST
        // line, `read_events` recovers it as a truncated final line and
        // returns the events before it; the converge read then finds no
        // RequestStoreResult and uses the parent fallback.
        let malformed = r#"{"seq":2,"timestamp":"2026-01-01T00:00:04Z","type":"request_store.result","payload":{"summary":"unparseable"}}"#;
        let mut existing = std::fs::read_to_string(&child_path).unwrap();
        existing.push_str(malformed);
        existing.push('\n');
        std::fs::write(&child_path, existing).unwrap();

        assert!(backend.exists("parent.alpha"));
        // Sanity: with the malformed line as the final line, `read_events`
        // recovers (truncated-final-line discipline) and returns only the
        // valid events before it, so no RequestStoreResult is present.
        let (_, child_events) = backend.read_events("parent.alpha").unwrap();
        assert!(
            child_events
                .iter()
                .all(|e| !matches!(e.payload, EventPayload::RequestStoreResult { .. })),
            "the malformed final line is dropped by read_events recovery, \
             so no RequestStoreResult event is returned"
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (_all_complete, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        let children = output["children"].as_array().expect("children array");
        let entry = children
            .iter()
            .find(|c| c["name"] == "parent.alpha")
            .expect("entry must still be produced; converge not aborted");
        assert_eq!(
            entry["result"]["summary"], "parent fallback used",
            "malformed live result is skipped; the parent's copy is used"
        );
    }

    /// AC4 (malformed-event skip, NON-final position): a malformed
    /// `request_store.result` line in the MIDDLE of the child log
    /// (followed by valid lines) is NOT the truncated-final-line case —
    /// `read_events` returns `Err(StateFileCorrupted)` for that child.
    /// The converge absorbs the corrupt-read error (the child becomes a
    /// non-terminal placeholder) and does NOT abort: the dual-source
    /// result merge still inlines the child's result from the parent's
    /// `ChildCompleted.result` copy, keyed by the entry's composed name.
    /// This locks in that a corrupt child log at any position keeps the
    /// converge producing the child entry from the parent copy.
    #[test]
    fn mid_log_malformed_child_result_still_falls_back_to_parent_copy() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        backend
            .init_state_file("parent", child_header_for("", "parent"), vec![])
            .unwrap();
        backend
            .append_event(
                "parent",
                &EventPayload::EvidenceSubmitted {
                    state: "converge".to_string(),
                    fields: HashMap::from([(
                        "tasks".to_string(),
                        serde_json::json!([{"name": "alpha", "waits_on": []}]),
                    )]),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
        // The parent's fallback copy.
        backend
            .append_event(
                "parent",
                &EventPayload::ChildCompleted {
                    child_name: "parent.alpha".to_string(),
                    task_name: "alpha".to_string(),
                    outcome: TerminalOutcome::Success,
                    final_state: "done".to_string(),
                    result: Some(WorkflowResult {
                        status: TerminalOutcome::Success,
                        summary: "parent fallback used".to_string(),
                        payload: None,
                    }),
                    failure_reason: None,
                    session_id: None,
                },
                "2026-01-01T00:00:02Z",
            )
            .unwrap();

        // Live child: a valid WorkflowInitialized, then a malformed
        // request_store.result line (missing the `result` field) that is
        // NOT the last line, followed by a valid transitioned event.
        backend
            .init_state_file(
                "parent.alpha",
                child_header_for("parent", "parent.alpha"),
                vec![],
            )
            .unwrap();
        backend
            .append_event(
                "parent.alpha",
                &EventPayload::WorkflowInitialized {
                    template_path: "child.md".to_string(),
                    variables: HashMap::new(),
                    spawn_entry: None,
                    machine: None,
                },
                "2026-01-01T00:00:03Z",
            )
            .unwrap();
        let child_path = tmp
            .path()
            .join("parent.alpha")
            .join(state_file_name("parent.alpha"));
        // Malformed at seq=2 (missing `result`), valid transitioned at
        // seq=3 AFTER it. Because the malformed line is not last,
        // `read_events` treats it as corruption and returns Err.
        let malformed = r#"{"seq":2,"timestamp":"2026-01-01T00:00:04Z","type":"request_store.result","payload":{"summary":"unparseable"}}"#;
        let valid_after = r#"{"seq":3,"timestamp":"2026-01-01T00:00:05Z","type":"transitioned","payload":{"from":"start","to":"done","condition_type":"manual"}}"#;
        let mut existing = std::fs::read_to_string(&child_path).unwrap();
        existing.push_str(malformed);
        existing.push('\n');
        existing.push_str(valid_after);
        existing.push('\n');
        std::fs::write(&child_path, existing).unwrap();

        assert!(backend.exists("parent.alpha"));
        // The corrupt mid-log line makes the child read fail entirely
        // (NOT the truncated-final-line recovery path).
        assert!(
            backend.read_events("parent.alpha").is_err(),
            "a malformed non-final line must make read_events return Err \
             (corruption), distinguishing it from the final-line case"
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (_all_complete, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        let children = output["children"].as_array().expect("children array");
        let entry = children
            .iter()
            .find(|c| c["name"] == "parent.alpha")
            .expect("entry must still be produced; converge not aborted");
        assert_eq!(
            entry["result"]["summary"], "parent fallback used",
            "with a corrupt child log, the converge falls back to the \
             parent's ChildCompleted.result copy"
        );
    }

    // --------- Issue 4: converge pass-predicate, outstanding set,
    //           recursion + concurrency ------------------------------

    /// Helper: initialise a converge parent on disk with a submitted task
    /// list `tasks` (composed `parent.<name>`), no on-disk children. The
    /// parent's `materialize_children` evidence enumerates the dispatched
    /// set, so `build_children_complete_output` reports exactly that set.
    #[cfg(test)]
    fn setup_converge_parent(
        backend: &crate::session::local::LocalBackend,
        parent: &str,
        task_names: &[&str],
    ) {
        backend
            .init_state_file(parent, child_header_for("", parent), vec![])
            .unwrap();
        let tasks_json: Vec<serde_json::Value> = task_names
            .iter()
            .map(|n| serde_json::json!({"name": n, "waits_on": []}))
            .collect();
        backend
            .append_event(
                parent,
                &EventPayload::EvidenceSubmitted {
                    state: "converge".to_string(),
                    fields: HashMap::from([(
                        "tasks".to_string(),
                        serde_json::Value::Array(tasks_json),
                    )]),
                    submitter_cwd: None,
                    source: None,
                    exported_fields: None,
                },
                "2026-01-01T00:00:01Z",
            )
            .unwrap();
    }

    /// Helper: append a `ChildCompleted` event to `parent` for a
    /// cleaned-up child, optionally carrying an auto-promoted result. When
    /// `with_result` is true the child's result rides the parent copy
    /// (`ChildCompleted.result`); when false the child is terminal but has
    /// NO result available from either source (simulating a result whose
    /// promotion has not yet landed).
    #[cfg(test)]
    fn append_child_completed(
        backend: &crate::session::local::LocalBackend,
        parent: &str,
        task_name: &str,
        outcome: TerminalOutcome,
        final_state: &str,
        with_result: bool,
        ts: &str,
    ) {
        let result = if with_result {
            Some(WorkflowResult {
                status: outcome,
                summary: format!("{} result", task_name),
                payload: None,
            })
        } else {
            None
        };
        backend
            .append_event(
                parent,
                &EventPayload::ChildCompleted {
                    child_name: format!("{}.{}", parent, task_name),
                    task_name: task_name.to_string(),
                    outcome,
                    final_state: final_state.to_string(),
                    result,
                    failure_reason: None,
                    session_id: None,
                },
                ts,
            )
            .unwrap();
    }

    /// AC1/AC2: the converge gate is NON-PASSING while a non-skipped child
    /// in the dispatched set has no dereferenceable result, and the
    /// outstanding set names exactly that child by its fan-out identity.
    /// The other child's result IS in, proving the predicate keys on the
    /// per-child dereferenced `entry.result`, not on terminal completion.
    #[test]
    fn converge_blocked_while_non_skipped_child_lacks_result() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_converge_parent(&backend, "parent", &["alpha", "beta"]);
        // alpha terminal WITH result; beta terminal but NO result.
        append_child_completed(
            &backend,
            "parent",
            "alpha",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:02Z",
        );
        append_child_completed(
            &backend,
            "parent",
            "beta",
            TerminalOutcome::Success,
            "done",
            false,
            "2026-01-01T00:00:03Z",
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (converge_passes, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        assert!(
            !converge_passes,
            "gate must be non-passing while beta has no result"
        );
        // Terminal completion IS satisfied (both children terminal) — only
        // the results-in conjunct is missing, proving the predicate keys on
        // dereferenced entry.result, not terminal completion alone.
        assert_eq!(output["all_complete"], true);
        assert_eq!(output["results_in"], false);
        assert_eq!(output["converge_blocked"], true);
        let outstanding = output["outstanding"].as_array().unwrap();
        assert_eq!(
            outstanding.len(),
            1,
            "exactly one child outstanding: {:?}",
            outstanding
        );
        assert_eq!(
            outstanding[0], "parent.beta",
            "outstanding names the child by composed fan-out identity"
        );
    }

    /// AC1 (deliberate `has_result`-flag deviation): the converge gate keys
    /// on the DEREFERENCED `entry.result`, NOT on the raw
    /// `TerminalIndexEntry.has_result` flag. A non-skipped, terminal child
    /// whose OWN child-log `request_store.result` append FAILED has
    /// `has_result == false` and yields NOTHING from the live source — yet
    /// its result is still readable from the parent's `ChildCompleted.result`
    /// copy. Such a child must NOT be outstanding and must NOT block the
    /// converge (keying on the raw flag would block it forever). Here the
    /// child is absent from disk (no live `request_store.result` source) but
    /// the parent copy is present, so `results_in == true` and the gate
    /// passes with the result inlined from the parent copy.
    #[test]
    fn child_with_only_parent_copy_result_does_not_block_converge() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_converge_parent(&backend, "parent", &["alpha"]);
        // alpha is a non-skipped, terminal child. It has NO live
        // `request_store.result` event of its own (the child-log append
        // failed: `has_result` would be false / the live dereference source
        // yields nothing). Modeled by leaving it absent from disk so the
        // ONLY result source is the parent's `ChildCompleted.result` copy.
        append_child_completed(
            &backend,
            "parent",
            "alpha",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:02Z",
        );

        // Confirm the live source genuinely yields nothing: the child is
        // not on disk, so the only place its result can come from is the
        // parent copy (`has_result == false` for the live source).
        assert!(
            !backend.exists("parent.alpha"),
            "child must be absent from disk so the live request_store.result \
             source yields nothing and only the parent copy is available"
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (converge_passes, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        // The child does NOT block: gate passes, results are in, and the
        // outstanding set is empty (keying on the raw has_result flag would
        // have left it outstanding forever).
        assert!(
            converge_passes,
            "a non-skipped child whose result is readable only from the \
             parent copy must not block the converge"
        );
        assert_eq!(output["all_complete"], true);
        assert_eq!(output["results_in"], true);
        assert_eq!(output["converge_blocked"], false);
        assert_eq!(
            output["outstanding"].as_array().unwrap().len(),
            0,
            "the child must NOT appear in the outstanding set"
        );
        // The result is inlined from the parent's ChildCompleted.result copy.
        let children = output["children"].as_array().unwrap();
        let entry = children
            .iter()
            .find(|c| c["name"] == "parent.alpha")
            .expect("entry for the child");
        assert_eq!(
            entry["result"]["summary"], "alpha result",
            "the child's result must be inlined from the parent copy"
        );
        assert_eq!(entry["result"]["status"], "success");
    }

    /// AC3: when the last result lands, the gate passes and every child's
    /// result is inlined into the cleared directive output.
    #[test]
    fn converge_passes_and_inlines_all_results_when_last_lands() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_converge_parent(&backend, "parent", &["alpha", "beta"]);
        append_child_completed(
            &backend,
            "parent",
            "alpha",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:02Z",
        );
        append_child_completed(
            &backend,
            "parent",
            "beta",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:03Z",
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (converge_passes, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        assert!(converge_passes, "gate passes once every result is in");
        assert_eq!(output["results_in"], true);
        assert_eq!(output["converge_blocked"], false);
        assert_eq!(output["outstanding"].as_array().unwrap().len(), 0);
        // Every child's result is inlined in the cleared output.
        let children = output["children"].as_array().unwrap();
        for name in ["parent.alpha", "parent.beta"] {
            let entry = children.iter().find(|c| c["name"] == name).unwrap();
            assert!(
                entry["result"].is_object(),
                "{} result must be inlined in the cleared directive",
                name
            );
        }
    }

    /// AC1: a `Skipped` child with no evidence carries a skipped-status
    /// default-summary result inline and does NOT keep the set outstanding.
    /// With the only other child resultful, the gate passes. The
    /// `summary.contains("skipped")` assertion below also subsumes the
    /// "gate never surfaces a summary-less result for a skipped child"
    /// property (it is strictly stronger than a non-empty check).
    #[test]
    fn skipped_child_carries_default_result_and_does_not_block() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_converge_parent(&backend, "parent", &["alpha", "skipme"]);
        append_child_completed(
            &backend,
            "parent",
            "alpha",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:02Z",
        );
        // skipme is terminal-skipped with NO result available from either
        // source — it must NOT block the converge.
        append_child_completed(
            &backend,
            "parent",
            "skipme",
            TerminalOutcome::Skipped,
            "skipped",
            false,
            "2026-01-01T00:00:03Z",
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (converge_passes, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        assert!(
            converge_passes,
            "a resultless skipped child must not keep the gate blocked"
        );
        assert_eq!(output["outstanding"].as_array().unwrap().len(), 0);
        let children = output["children"].as_array().unwrap();
        let skip_entry = children
            .iter()
            .find(|c| c["name"] == "parent.skipme")
            .unwrap();
        assert_eq!(
            skip_entry["result"]["status"], "skipped",
            "skipped child carries a synthesized skipped-status default result"
        );
        assert!(
            skip_entry["result"]["summary"]
                .as_str()
                .unwrap()
                .contains("skipped"),
            "skipped default summary present"
        );
    }

    /// AC4: the blocked/outstanding set equals exactly the children the
    /// parent dispatched (`parent_workflow == parent`). A child of a
    /// DIFFERENT parent that is resultless must not appear in this parent's
    /// outstanding set.
    #[test]
    fn outstanding_set_equals_dispatched_children_only() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        setup_converge_parent(&backend, "parent", &["alpha"]);
        // alpha is dispatched by `parent` and is resultless → outstanding.
        append_child_completed(
            &backend,
            "parent",
            "alpha",
            TerminalOutcome::Success,
            "done",
            false,
            "2026-01-01T00:00:02Z",
        );

        // A separate parent `other` with its own resultless child. This
        // child must never leak into `parent`'s converge set.
        setup_converge_parent(&backend, "other", &["gamma"]);
        append_child_completed(
            &backend,
            "other",
            "gamma",
            TerminalOutcome::Success,
            "done",
            false,
            "2026-01-01T00:00:02Z",
        );

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (_passes, output) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );

        let outstanding: Vec<&str> = output["outstanding"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            outstanding,
            vec!["parent.alpha"],
            "outstanding set is exactly the children parent dispatched"
        );
    }

    /// AC5: three-level recursion. A mid-level coordinator converges its
    /// own children through the SAME gate, then auto-promotes its own
    /// result up to the top-level parent identically — there is no
    /// depth-specific code path. We exercise the gate at the mid level
    /// (mid converges its leaves) and at the top level (top converges
    /// mid), asserting identical pass/inline behavior at both depths.
    #[test]
    fn three_level_recursion_converges_identically_at_each_depth() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        // Mid-level coordinator `top.mid` converging two leaves.
        setup_converge_parent(&backend, "top.mid", &["leaf1", "leaf2"]);
        append_child_completed(
            &backend,
            "top.mid",
            "leaf1",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:02Z",
        );
        append_child_completed(
            &backend,
            "top.mid",
            "leaf2",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:03Z",
        );

        // The mid-level gate converges its leaves through the same gate.
        let (_, mid_events) = backend.read_events("top.mid").unwrap();
        let mid_template = converge_template("top.mid");
        let (mid_passes, mid_out) = build_children_complete_output(
            &backend,
            "top.mid",
            &mid_events,
            &mid_template,
            "converge",
            None,
        );
        assert!(mid_passes, "mid-level coordinator converges its leaves");
        assert_eq!(mid_out["results_in"], true);

        // Top-level parent `top` converging `mid`. The mid coordinator
        // auto-promotes its own result up identically (carried on top's
        // ChildCompleted.result), so the top gate clears the same way.
        setup_converge_parent(&backend, "top", &["mid"]);
        append_child_completed(
            &backend,
            "top",
            "mid",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:04Z",
        );
        let (_, top_events) = backend.read_events("top").unwrap();
        let top_template = converge_template("top");
        let (top_passes, top_out) = build_children_complete_output(
            &backend,
            "top",
            &top_events,
            &top_template,
            "converge",
            None,
        );
        assert!(
            top_passes,
            "top-level parent converges the mid coordinator identically"
        );
        let top_children = top_out["children"].as_array().unwrap();
        let mid_entry = top_children
            .iter()
            .find(|c| c["name"] == "top.mid")
            .unwrap();
        assert!(
            mid_entry["result"].is_object(),
            "mid coordinator's own result is inlined at the top depth"
        );
    }

    /// AC6: N completions, each result fully-formed at converge. Each
    /// child's result is a single `ChildCompleted` event append and the
    /// converge read takes the latest such event per child under the
    /// `O_APPEND` discipline, so every inlined result is a complete typed
    /// envelope (never a partial or half-written one) and the gate clears
    /// exactly when the last of the N lands. We drive N=8 children,
    /// asserting that with N-1 results in the gate is still blocked with
    /// exactly one outstanding, and once the Nth lands the gate passes with
    /// every result inlined intact.
    ///
    /// Scope note: this validates per-completion result integrity under the
    /// sequential-append discipline (latest `ChildCompleted` wins). It does
    /// NOT spawn OS-level concurrent writers or exercise append
    /// interleaving; it appends the N completions in order. The atomicity of
    /// a single overlength-bounded append against true concurrent writers is
    /// owned by the terminal-index PIPE_BUF tests, not this one.
    #[test]
    fn n_completions_each_result_fully_formed_at_converge() {
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());

        let names: Vec<String> = (0..8).map(|i| format!("c{}", i)).collect();
        let name_refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        setup_converge_parent(&backend, "parent", &name_refs);

        // First N-1 land with results; the last is terminal but resultless.
        for (i, n) in names.iter().enumerate() {
            let with_result = i < names.len() - 1;
            append_child_completed(
                &backend,
                "parent",
                n,
                TerminalOutcome::Success,
                "done",
                with_result,
                &format!("2026-01-01T00:00:{:02}Z", 10 + i),
            );
        }

        let (_, parent_events) = backend.read_events("parent").unwrap();
        let template = converge_template("parent");
        let (passes_before, out_before) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );
        assert!(!passes_before, "blocked until the last result lands");
        let outstanding = out_before["outstanding"].as_array().unwrap();
        assert_eq!(
            outstanding.len(),
            1,
            "exactly one child outstanding with N-1 results in"
        );
        assert_eq!(outstanding[0], "parent.c7");

        // The Nth result lands as one more atomic append (latest
        // ChildCompleted per child wins).
        append_child_completed(
            &backend,
            "parent",
            "c7",
            TerminalOutcome::Success,
            "done",
            true,
            "2026-01-01T00:00:30Z",
        );
        let (_, parent_events) = backend.read_events("parent").unwrap();
        let (passes_after, out_after) = build_children_complete_output(
            &backend,
            "parent",
            &parent_events,
            &template,
            "converge",
            None,
        );
        assert!(passes_after, "gate clears when the last result lands");
        let children = out_after["children"].as_array().unwrap();
        assert_eq!(children.len(), 8, "every child present");
        for c in children {
            // No partial/interleaved result: each inlined result is a
            // complete typed envelope with a non-empty summary.
            let summary = c["result"]["summary"].as_str().unwrap();
            assert!(!summary.is_empty(), "each result observed fully-formed");
            assert_eq!(c["result"]["status"], "success");
        }
    }

    // NOTE: a separate `converge_surfaces_default_summary_when_no_accepts_summary_field`
    // test was removed as redundant. Its only assertion — the gate never
    // surfaces a summary-less result for a skipped child with no evidence —
    // is strictly subsumed by `skipped_child_carries_default_result_and_does_not_block`
    // above, which asserts the stronger `summary.contains("skipped")` on the
    // same skipped-with-no-evidence path. The final-state-derived default for
    // a missing `accepts` summary field is the promotion path's concern and
    // is covered directly by `synthesize_workflow_result_falls_back_to_final_state_default`
    // in `src/cli/mod.rs`.

    #[test]
    fn augment_snapshots_adds_synthetic_entries_for_cleaned_children() {
        // No on-disk snapshots; one ChildCompleted event. The
        // augmentation must synthesize a terminal-success snapshot.
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![child_completed_event(1, "a", "success", "done")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        let snap = snapshots.get("a").expect("synthetic snapshot inserted");
        assert!(snap.terminal);
        assert!(!snap.failure);
        assert!(!snap.skipped_marker);
        assert_eq!(snap.current_state, "done");
    }

    #[test]
    fn augment_snapshots_maps_failure_outcome() {
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![child_completed_event(1, "a", "failure", "failed")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        let snap = snapshots.get("a").unwrap();
        assert!(snap.terminal);
        assert!(snap.failure);
        assert!(!snap.skipped_marker);
    }

    #[test]
    fn augment_snapshots_maps_skipped_outcome() {
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![child_completed_event(1, "a", "skipped", "skipped")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        let snap = snapshots.get("a").unwrap();
        assert!(snap.terminal);
        assert!(!snap.failure);
        assert!(snap.skipped_marker);
    }

    #[test]
    fn augment_snapshots_skips_tasks_not_in_current_submission() {
        // A ChildCompleted event for a task that is no longer in the
        // current submission should be ignored so renamed/dropped
        // tasks don't poison the classification.
        let tasks = [task("b", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![child_completed_event(1, "a", "success", "done")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        assert!(snapshots.is_empty());
    }

    #[test]
    fn augment_snapshots_on_disk_wins_over_event() {
        // Issue #134 AC4: when a task has BOTH an on-disk snapshot and
        // a ChildCompleted event (e.g., a prior terminal visit that
        // was respawned by a retry), the on-disk snapshot is kept
        // unchanged. Without this precedence, a fresh respawn would
        // appear as the stale event's outcome and retry semantics
        // would be invisible to the gate.
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![child_completed_event(1, "a", "success", "done")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        // Fresh on-disk snapshot says the task is Running (not terminal).
        snapshots.insert("a".to_string(), snap("work", false, false, false));
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        let s = snapshots.get("a").unwrap();
        assert!(
            !s.terminal,
            "fresh on-disk Running snapshot must survive (not be overwritten by stale event)"
        );
        assert_eq!(s.current_state, "work");
    }

    #[test]
    fn augment_snapshots_latest_event_wins_when_task_cleaned_twice() {
        // Same task name observed in two ChildCompleted events (e.g.,
        // the child was retried, completed again, and auto-cleaned
        // again). With no on-disk snapshot, the later event's outcome
        // must be what the scheduler sees.
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        let events = vec![
            child_completed_event(1, "a", "failure", "failed"),
            child_completed_event(2, "a", "success", "done"),
        ];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(&mut snapshots, &events, &name_to_task, None);
        let s = snapshots.get("a").unwrap();
        assert_eq!(s.current_state, "done");
        assert!(!s.failure);
        assert!(s.terminal);
    }

    #[test]
    fn child_completed_event_round_trip() {
        // Sanity: the ChildCompleted event serializes and
        // deserializes to the same shape, the type discriminator is
        // the expected string, and the typed outcome enum serializes
        // as the snake_case wire form.
        let ev = Event {
            seq: 7,
            timestamp: "2026-04-15T00:00:00Z".to_string(),
            event_type: "child_completed".to_string(),
            payload: EventPayload::ChildCompleted {
                child_name: "parent.alpha".to_string(),
                task_name: "alpha".to_string(),
                outcome: TerminalOutcome::Success,
                final_state: "done".to_string(),
                result: None,
                failure_reason: None,
                session_id: None,
            },
            idempotency_hash: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "child_completed");
        assert_eq!(v["payload"]["task_name"], "alpha");
        assert_eq!(v["payload"]["outcome"], "success");
        assert_eq!(v["payload"]["final_state"], "done");
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ev);
    }

    #[test]
    fn augment_snapshots_skips_events_before_epoch_boundary() {
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        // ChildCompleted at seq=2, epoch boundary at seq=3.
        let events = vec![child_completed_event(2, "a", "success", "done")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(
            &mut snapshots,
            &events,
            &name_to_task,
            Some(3), // boundary > event seq, so event is skipped
        );
        assert!(
            snapshots.is_empty(),
            "ChildCompleted before boundary should be ignored"
        );
    }

    #[test]
    fn augment_snapshots_keeps_events_after_epoch_boundary() {
        let tasks = [task("a", &[])];
        let name_to_task: HashMap<&str, &TaskEntry> =
            tasks.iter().map(|t| (t.name.as_str(), t)).collect();
        // ChildCompleted at seq=5, epoch boundary at seq=3.
        let events = vec![child_completed_event(5, "a", "success", "done")];
        let mut snapshots: HashMap<String, ChildSnapshot> = HashMap::new();
        augment_snapshots_with_child_completed(
            &mut snapshots,
            &events,
            &name_to_task,
            Some(3), // boundary < event seq, so event is kept
        );
        assert!(
            snapshots.contains_key("a"),
            "ChildCompleted after boundary should be kept"
        );
    }

    #[test]
    fn decider_evidence_does_not_shadow_a_real_submitter_cwd() {
        // Decider-applied evidence carries no submitter_cwd. It must not
        // hide the cwd an agent's earlier submission recorded.
        let tmp = TempDir::new().unwrap();
        let backend = crate::session::local::LocalBackend::with_base_dir(tmp.path().to_path_buf());
        let ev = |seq: u64, cwd: Option<&str>, source: Option<&str>| Event {
            seq,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            event_type: "evidence_submitted".to_string(),
            payload: EventPayload::EvidenceSubmitted {
                state: "plan".to_string(),
                fields: HashMap::new(),
                submitter_cwd: cwd.map(PathBuf::from),
                source: source.map(str::to_string),
                exported_fields: None,
            },
            idempotency_hash: None,
        };
        let events = vec![
            ev(1, Some("/work/tree"), None),
            ev(2, None, Some("decider")),
            ev(3, None, None),
        ];
        let (_, cwd) = resolution_context(&backend, "parent", &events);
        assert_eq!(cwd, Some(PathBuf::from("/work/tree")));
    }
}
