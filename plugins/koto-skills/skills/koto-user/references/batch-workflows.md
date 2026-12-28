# Running batch workflows

Batch workflows have one coordinator (the parent) and many workers (the children). The coordinator submits a task list once, the scheduler spawns children, and workers drive each child's state machine independently. The coordinator re-ticks to observe progress and fire the terminal route.

This file covers the runner surface. For the template-author view, see the `koto-author` skill.

## Partition: coordinator drives parent, workers drive children

One agent (or one thread) holds responsibility for ticking the coordinator via `koto next <parent>`. Other agents (spawned workers) hold responsibility for ticking individual children via `koto next <child>`, where `<child>` is the name the gate or `koto workflows --children <parent>` reports (see "Child names" below). The two sides do not overlap:

- The coordinator never submits evidence on behalf of a child.
- Workers never re-tick the parent. They drive a child to a terminal state and exit.
- A parent tick is serialized via an advisory flock on the parent's state file. A concurrent `koto next <parent>` returns a `concurrent_tick` error envelope; back off and retry.

The coordinator's job on each tick is: read `scheduler.materialized_children`, figure out which children are new, dispatch workers against those children, and check `blocking_conditions[0].output` for completion. Once the children are terminal, the same gate output is also where the coordinator reads each child's result inline — see "Converging: reading child results" below.

**Do not manually initialize batch children.** The scheduler owns the child lifecycle: it registers each child in the parent's own log, under a session id it mints, before it creates the session, and the parent reads only the children it registered. A workflow initialized manually at `<parent>.<task>` is not that task's child even when the name matches: the scheduler skips the held name and spawns the task's child at `<parent>.<task>-2` instead, and the manually-driven work never counts toward the batch. One made with `koto init --parent <parent>` or `koto session start --parent <parent>` is registered too, as a child of the parent outside the batch, never as a task's child. Always let the coordinator spawn children through the `tasks` submission.

### Child names

A batch child's name is whatever the parent registered, and that is not always `<parent>.<task>`. When `<parent>.<task>` is already held by a session that isn't that task's child, the scheduler takes the first free name among `<parent>.<task>-2`, `-3` and so on; after a rewind, the new epoch's children are spawned the same way (see "Recovering from a bad task submission"). Read each child's name from `output.children[].name` and `outstanding` on the gate, from `scheduler.materialized_children`, or from `koto workflows --children <parent>`, and pass that name to the worker. Never build it by hand as `<parent>.<task>`.

### The parent collects its children

A child's terminal tick writes only the child's own log; it does not write to the parent. The parent collects instead: on each advance of a state with a `children-complete` gate it reads each registered child it hasn't collected yet, by name, and appends its own `child_completed` for each finished one. A child it already collected isn't read again. So a child that just finished shows in `outstanding` until the coordinator ticks the parent once more, and a parent whose log can't be written still lets its children finish.

`koto session cleanup` on a finished child the parent hasn't collected yet collects it into the parent first and then removes it, so the result survives the removal. When the parent can't be written, cleanup still removes the child, exits 0 and warns on stderr naming the parent; the gate then reports that task with `child_missing: true` and `result_lost: true`. A registered child whose session is gone or replaced shows `child_missing: true` and one that couldn't be read shows `unreadable: true`; error-handling.md, "A missing, lost or unreadable batch child", says what each means and what to do.

## Submitting the task list

The coordinator's first real tick lands on a state with `action: "evidence_required"` and `expects.fields.tasks.type: "tasks"`. Build the task list and submit it. The `@file` prefix is standard for batch submissions since the payload tends to be large:

```bash
koto next <parent> --with-data @tasks.json
```

Task entry shape (the response's `expects.fields.tasks.item_schema` spells it out):

```json
{
  "tasks": [
    {"name": "task-1", "vars": {"ISSUE_NUMBER": "101"}},
    {"name": "task-2", "vars": {"ISSUE_NUMBER": "102"}, "waits_on": ["task-1"]},
    {"name": "task-3", "vars": {"ISSUE_NUMBER": "103"}, "waits_on": ["task-1"]}
  ]
}
```

Short names only; the scheduler names the child workflow `<parent>.<name>`, or the first free `-<N>` variant when that name is held (see "Child names"). `template` per entry is optional (inherits `default_template` from the hook). `waits_on` is optional (defaults to `[]`).

## `materialized_children`: the dispatch ledger

Every response from a batch-scoped parent tick carries a `scheduler.materialized_children` array. This is the authoritative per-child ledger — derived fresh from disk on every tick:

```json
{
  "scheduler": {
    "spawned_this_tick": ["coord.task-1"],
    "materialized_children": [
      {"name": "coord.task-1", "task": "task-1", "outcome": "running", "state": "working", "waits_on": [], "ready_to_drive": true},
      {"name": "coord.task-2", "task": "task-2", "outcome": "blocked", "waits_on": ["task-1"], "ready_to_drive": false},
      {"name": "coord.task-3", "task": "task-3", "outcome": "blocked", "waits_on": ["task-1"], "ready_to_drive": false}
    ]
  }
}
```

**Key: dispatch on the ledger, not on `spawned_this_tick`.** `spawned_this_tick` is a per-tick observation — under concurrent ticks it can report the same child more than once, and on resume it silently drops children spawned in prior process lifetimes. `materialized_children` is recomputed from disk each tick, so it is safe to key idempotent dispatch on.

The canonical worker-dispatch filter:

> Dispatch a worker for every entry in `materialized_children` where `ready_to_drive == true AND outcome != "spawn_failed"`, excluding any child already dispatched this session.

`ready_to_drive: true` requires three conditions together: the child has no spawn error, its `outcome` is `running` (state file exists, non-terminal), and every `waits_on` entry has reached a terminal classification (`success`, `failure`, or `skipped` — any terminal counts). Children with `outcome` of `pending`, `blocked`, or any terminal outcome are never `ready_to_drive`. During retries the scheduler may respawn dependents before their ancestors re-run; those land with `ready_to_drive: false` until the next tick reclassifies them.

`TaskOutcome` values in `materialized_children[*].outcome`:

| Value | Meaning | `ready_to_drive` |
|---|---|---|
| `pending` | Task entry exists but no state file has been written yet (deps satisfied, scheduler is about to spawn or just spawned this tick). | always `false` — no child file for a worker to drive |
| `running` | Child state file exists and is non-terminal. | `true` once every `waits_on` entry is terminal; else `false` |
| `blocked` | No state file; at least one `waits_on` dependency is non-terminal. | always `false` |
| `success` | Child terminal; template does not flag `failure: true` or `skipped_marker: true`. | always `false` (terminal) |
| `failure` | Child terminal with `failure: true`. | always `false` (terminal) |
| `skipped` | Child terminal with `skipped_marker: true` (dependency failed). | always `false` (terminal) |
| `spawn_failed` | Scheduler couldn't create the state file (compile error, collision, I/O). | always `false` |

A `running` entry can carry a `kept` object. A task it waits on failed or was skipped, so the child would have been replaced with a skip marker, but it holds an open question, an answer or something koto can't read, and removing it would lose that:

```json
{"name": "coord.task-2", "task": "task-2", "outcome": "running", "state": "working", "waits_on": ["task-1"], "ready_to_drive": true,
 "kept": {"code": "holds_question", "message": "child 'coord.task-2' keeps running and wasn't replaced with a skip marker, ...", "questions": [{"question": "<session id>/000000000002", "held": "raised"}]}}
```

Read `kept.message`: it says what frees the child. An open question, raised or passed up by the child, frees it once it's withdrawn or the answer is recorded in another session. A person's answer recorded in the child itself keeps the child until it finishes: `--program` records it there for a question the child raised, `--in <child>` for one it passed up. So let the child's worker go on, and start one if it has none. Until then the tasks behind the child stay `blocked` and the parent's gate keeps waiting. If the child's work isn't needed any more, cancel it with `koto cancel <child>`, without `--cleanup`: it then counts as failed and the batch goes on (see "A cancelled child" below), and the question or the answer stays in the child. Every `koto next` of the parent checks again, and the entry has no `kept` once nothing holds the child. Don't remove the child with `koto session cleanup --force`: the question would be gone, and the person it was put to isn't told. A person's answer in the child would be lost too.

A `pending` or `blocked` child has no session yet, so `koto context add` against it exits 2 and stores nothing. To give a child input before it starts, put it in the task entry's `vars`, or store it on the parent and have the child read it with `koto context get <parent> <key>`. Once the child's `outcome` is `running`, `context add` works as it does for any session.

## `feedback.entries`: what happened to each submitted task

`scheduler.feedback.entries` is keyed by short task name and carries exactly one outcome per submitted entry:

```json
{
  "feedback": {
    "entries": {
      "task-1": {"outcome": "accepted"},
      "task-2": {"outcome": "blocked", "waits_on": ["task-1"]},
      "task-3": {"outcome": "already_terminal_success"}
    },
    "orphan_candidates": []
  }
}
```

Entry outcomes:

| Outcome | Meaning |
|---|---|
| `accepted` | Scheduler spawned (or had already spawned) a matching child. |
| `already_running` | Child state file exists on disk, current state is non-terminal. Not a liveness probe — only a disk assertion. |
| `already_terminal_success` | Child terminal in a success state. |
| `already_terminal_failure` | Child terminal in a state flagged `failure: true`, or cancelled. |
| `already_skipped` | Child terminal in a state flagged `skipped_marker: true`. |
| `blocked` | Deferred — one or more `waits_on` dependencies are non-terminal. Carries a `waits_on` list. |
| `errored` | Spawn failed. Carries a `kind` mirroring `TaskSpawnError.kind`. |
| `respawning` | Target child is mid-respawn this tick (retry path). R8 comparison is vacuous during this window. |

`orphan_candidates` lists children on disk whose short names are NOT in the current submission. Informational — acknowledging or cleaning them up is the agent's responsibility.

## Gate output: the batch aggregate view

`blocking_conditions[0].output` on a `children-complete` gate carries the batch aggregate. The booleans are the load-bearing route signals for the coordinator template:

| Boolean | True when | Use for |
|---|---|---|
| `all_complete` | `pending == 0 AND blocked == 0 AND spawn_failed == 0` | Gate pass signal only. Don't route on this alone — failures satisfy it too. |
| `all_success` | Every child in terminal-success | Clean-completion branch. |
| `needs_attention` | `any_failed OR any_skipped OR any_spawn_failed`, or any child reported `child_missing` or `unreadable` | Retry / analyze branch. |
| `any_failed` | ≥ 1 failure | Fine-grained routing. |
| `any_skipped` | ≥ 1 skipped | Fine-grained routing. |
| `any_spawn_failed` | ≥ 1 spawn failure | Fine-grained routing; folded into `needs_attention`. |

Per-child entries in `output.children[]` mirror the data in `materialized_children` but from the gate-observer's perspective. Failed children carry a `reason` string, `reason_source` saying where it came from, and `failure_mode`, the name of the failure state the child ended in. `reason` is the child's `failure_reason` context key when the child wrote one during its current run (`reason_source: "failure_reason"`), and the failure state's name otherwise (`reason_source: "state_name"`, and then `reason` equals `failure_mode`). koto takes it when the child reaches its failure state, so a later write doesn't change it, and a reason written before a `retry_failed` or `koto rewind` restarted the child doesn't count. koto puts the text on one line, replacing each run of whitespace and line breaks with one space, and cuts anything longer than 500 characters to 500, the last three being `...`. Read `reason`: `batch_final_view` and `koto status` use the same name and value, so one reader works on all three. (`reason_source` is `skipped` or `not_spawned` on skipped and spawn-failed children, which carry no `reason`.)

**A cancelled child** counts as failed. After `koto cancel <child>`, the parent's next `koto next` gives it `outcome: "failure"` with `reason` and `reason_source` both `cancelled`, and tasks that wait on it get what the batch's `failure_policy` gives tasks behind any failed child. `state` is the state it was cancelled in. There is no `failure_mode`, because it ended in no failure state, and its `result` is a failure with the summary `cancelled in state '<state>'`. Two cases differ. A child that had already finished keeps its own outcome. One whose session is removed before the batch has ended, with `koto cancel --cleanup` or `koto session cleanup`, is reported as `child_missing`, even if it was counted as failed before, and the parent waits for it. So keep its session until the batch has ended and no `retry_failed` will follow, since a retry of another task opens the batch again.

## Converging: reading child results

The aggregate above answers "did the children finish, and how did each one classify." Convergence answers a different question: "what did each child actually produce." Both ride the same `children-complete` gate — there is no separate converge command and no new response shape.

After the coordinator has dispatched its workers, the `children-complete` gate does not pass the moment the children reach terminal states. It holds until every non-skipped child's result is readable. Three converge fields on `blocking_conditions[0].output` carry this, alongside the aggregate booleans:

| Field | Meaning |
|---|---|
| `results_in` | `true` once every non-skipped child's result is available to read. |
| `converge_blocked` | `true` while the batch is terminal-complete but at least one non-skipped child's result is still missing. This is the converge-specific block — distinct from `all_complete: false`, which means children are still running. |
| `outstanding` | Children still missing a result, by their registered names (see "Child names"). Empty once `results_in` is `true`. |

While `outstanding` is non-empty the gate is `gate_blocked` in the `temporal` (retry-later) category: re-tick `koto next <parent>` after the named children finish: that tick of the parent is what collects their results. A `skipped` child never appears in `outstanding` — it carries a synthesized skipped-status default result and does not hold the gate.

When the last result lands, `results_in` flips to `true`, the gate passes, the parent advances, and each entry in `output.children[]` gains a `result` object:

```json
{
  "children": [
    {
      "name": "coord.task-1", "outcome": "success",
      "state": "done", "complete": true,
      "result": {
        "status": "success",
        "summary": "implemented and tested the parser change",
        "payload": {"files_changed": 3}
      }
    }
  ]
}
```

The coordinator reads each child's `status` / `summary` / optional `payload` straight from this array — it does not tick the child, run `koto status <child>`, or open the child's log to learn what the child produced. Field notes:

- `status` is `success` / `failure` / `skipped` (the same classification as the child's terminal `outcome`).
- `summary` is always present; a default is synthesized when the child's terminal state declared no summary.
- `payload` is omitted when the child recorded none.

This is reading results, distinct from the completion / outcome classification covered above: the aggregate routes the parent (advance vs. retry), the per-child `result` is what the parent reports or acts on. A child that is itself a coordinator converges its own children through this same gate and carries its own result up identically — the read is uniform at every depth.

## `reserved_actions`: the retry-discovery surface

When the aggregate shows `any_failed`, `any_skipped`, or `any_spawn_failed`, the response carries a top-level `reserved_actions` array, unless the only such tasks are cancelled children and those skipped because of one: a retry can't help them. Every entry is a ready-to-run retry plan.

Two kinds of state carry it:

- **The batching state** (the one declaring `materialize_children`), on every tick where the batch has retryable children.
- **A state reached after the batch that routes a retry**: a non-terminal state that accepts evidence and has a transition guarded on `evidence.retry_failed` leading back to the batching state, like the coordinator example's `analyze_failures`. There the list comes from the most recently recorded batch (`batch_final_view`), starting with the response that moved the parent there, whether it advanced on the completing tick or left with `koto next --to`. It appears on every tick in that state until a `retry_failed` or a rewind starts the batch over. It names only children that have a session: a dependent skipped because its upstream failed may have none yet, and retrying the upstream brings it back. A state without such a route, or a terminal state, never carries it, because a retry there has nowhere to go.

Each entry looks like this, with its `invocation` string left out (see the table):

```json
{
  "reserved_actions": [
    {
      "action": "retry_failed",
      "label": "Retry failed children",
      "description": "Re-run children whose outcome is failure, skipped, or spawn_failed.",
      "applies_to": ["task-2"],
      "evidence": {"retry_failed": {"children": ["task-2"]}}
    }
  ]
}
```

| Field | Meaning |
|---|---|
| `action` | Canonical action name (`retry_failed` in v1). |
| `label` | Short human-readable label. |
| `description` | One-line summary. |
| `applies_to` | Short task names to retry: children whose outcome is `failure`, `skipped`, or `spawn_failed`. Never a cancelled child, or one skipped because of a cancelled child. In a state reached after the batch, only those that have a session on disk. |
| `evidence` | The JSON object the retry submits, `{"retry_failed": {...}}`. Write it to a file and submit it, as below. |
| `invocation` | The same submission as a POSIX-safe shell command, `koto next <parent>` with `evidence` passed to `--with-data` as single-quoted inline JSON. Kept for callers that run it as is; don't take it apart, read `evidence` instead. |

The `retry_failed` key is reserved evidence: it isn't validated against the state's `accepts` fields and isn't part of `expects.fields`, although the state still has to accept evidence at all for `--with-data` to be taken. Read `reserved_actions` and submit the action's `evidence` whole and on its own: the object with the `retry_failed` key at the top, not just the value under it. Write it to a file and pass `--with-data @<file>`, as with any evidence (the skill's "Sub-case A" says why). It's the same JSON `invocation` would have sent, so the retry is the same. Don't try to cram `retry_failed` into a normal evidence submission alongside other keys.

```bash
EV=$(mktemp -d)
printf '%s\n' '{"retry_failed":{"children":["task-2"]}}' > "$EV/retry.json"
koto next coord --with-data @"$EV/retry.json"
rm -rf "$EV"
```

## `retry_failed` mechanics

The `retry_failed` payload shape:

```json
{"retry_failed": {"children": ["task-2", "task-5"], "include_skipped": true}}
```

| Field | Default | Meaning |
|---|---|---|
| `children` | required | Short task names to retry. Each must exist on disk and have outcome `failure`, `skipped`, or `spawn_failed`, and must not have been cancelled. |
| `include_skipped` | `true` | When `true`, propagates the retry to skipped dependents automatically. Set `false` to retry only the named children. |

What happens:

1. koto intercepts the submission before the advance loop runs.
2. R10 validates the payload (children exist, are eligible, not batch parents, no mixed evidence).
3. For each named failure, koto appends `Rewound` to the child's log so the next tick re-runs it from the initial state.
4. For each skipped dependent (if `include_skipped`), the scheduler deletes the skip-marker state file and respawns a fresh child against the current task entry.
5. The parent's advance loop resumes and follows the `evidence.retry_failed: present` transition back to the batched state.

Rejection precedence (R10): `UnknownChildren → ChildIsBatchParent → ChildCancelled → ChildNotEligible → MixedWithOtherEvidence`. `MixedWithOtherEvidence` fires when the submission includes any non-`retry_failed` keys — retry is its own evidence channel.

**Cross-level retry is rejected.** Naming a coordinator child (a child whose template declares a `materialize_children` hook) in `retry_failed.children` returns `InvalidRetryReason::ChildIsBatchParent`. Retry at the level where the failure occurred, then bubble up.

**A cancelled child can't be retried.** If any child named in `retry_failed.children` was cancelled, the whole call is refused with `InvalidRetryReason::ChildCancelled` and nothing is written, for the other children either. The reason's `children` lists the cancelled ones. Leave them out to retry the rest. To run a cancelled task again, submit the same tasks to a parent with a new name.

## `sync_status` under the cloud backend

`sync_status` and `machine_id` are **not** emitted on regular `koto next` batch responses. They appear only on `koto session resolve` output when the workflow uses the cloud backend:

```bash
koto session resolve <parent> --children=auto
```

```json
{
  "name": "<parent>",
  "sync_status": "fresh",
  "machine_id": "machine-abc123",
  "elapsed_ms": 412,
  "children": [ ... ]
}
```

`elapsed_ms` is how long the parent's resolution took.

`sync_status` values (as reported by `koto session resolve`):

| Value | Meaning | Action |
|---|---|---|
| `fresh` | Local and remote agree. | Proceed. |
| `stale` | Remote is ahead; local needs to pull before writing. | Pull or let koto resolve on the next call. |
| `local_only` | No remote version exists yet. | Proceed; the first write establishes remote. |
| `diverged` | Local and remote have independent writes since the last common ancestor. | Run `koto session resolve <parent> --children=auto` to reconcile. |

Under the local backend these fields are absent from `koto session resolve` output as well. `koto session resolve` reconciles both the parent log and the per-child state files in one call; run it when a batch is driven across multiple machines and you need to check or reconcile divergence.

## Skip-marker children: `synthetic: true`

When `failure_policy: skip_dependents` fires, the scheduler materializes the dependent child directly into a `skipped_marker: true` state — no worker runs. Calling `koto next <skip-marker-child>` or `koto status <skip-marker-child>` returns a response with `synthetic: true`:

```json
{
  "action": "done",
  "state": "skipped_due_to_dep_failure",
  "directive": "This task was skipped because dependency 'coord.task-1' did not succeed. No action required.",
  "is_terminal": true,
  "synthetic": true,
  "skipped_because": "coord.task-1",
  "skipped_because_chain": ["coord.task-1"]
}
```

`synthetic: true` is computed from the state's `skipped_marker: true` flag — no sidecar file, no template hash. The synthetic directive interpolates `{{skipped_because}}` as the direct upstream blocker; `skipped_because_chain[-1]` is the root cause when skips chain through multiple levels.

**Delete-and-respawn silently drops uncommitted work.** When a `retry_failed` propagates to a skipped dependent, the scheduler deletes the skip-marker state file and respawns the child from scratch. If a worker was mid-driving that child and had not yet committed its evidence, that work is lost without warning. In practice this is not a hazard for skip markers (they have no worker), but the same delete-and-respawn pattern under unusual race conditions can silently drop an in-flight child's uncommitted events. Avoid retrying children whose workers are still actively writing.

## `batch_final_view` on terminal responses

When the parent reaches a terminal state, the response carries `batch_final_view` with the full frozen snapshot. It has the shape of the `children-complete` gate output described above, the aggregate counts and booleans plus `children[]`, without the converge fields:

```json
{
  "action": "done",
  "state": "summarize",
  "batch_final_view": {
    "total": 2, "completed": 2, "pending": 0, "success": 1, "failed": 1,
    "skipped": 0, "blocked": 0, "spawn_failed": 0,
    "all_complete": true, "all_success": false, "any_failed": true,
    "any_skipped": false, "any_spawn_failed": false, "needs_attention": true,
    "children": [
      {"name": "coord.task-1", "state": "done", "complete": true, "outcome": "success",
       "result": {"status": "success", "summary": "completed at done"}},
      {"name": "coord.task-2", "state": "failed", "complete": true, "outcome": "failure",
       "reason": "failed", "failure_mode": "failed", "reason_source": "state_name",
       "result": {"status": "failure", "summary": "failed at failed"}}
    ]
  }
}
```

A failed child's `reason` reads the same here as in the gate output and in `koto status`. A view frozen by a koto older than the `reason` field has only `failure_mode`; the terminal response and `koto status` add `reason` when they read it, but the `batch_final_view` context key such a koto wrote does not have it.

The view is frozen on the tick the batch completes: the gate on the `materialize_children` state reported `all_complete: true`. Agents writing a summary directive read `batch_final_view` directly — no second `koto status` call.

The same view is written once per completed batch to the context key `batch_final_view`, so a non-terminal state after the batch reads it with `koto context get <parent> batch_final_view`. It is written on the tick that completes the batch whichever state that tick ends in: staying in the batching state, advancing out of it on a transition routed on `gates.<gate>.all_complete: true`, or leaving it with `koto next --to`. A batch that is left incomplete writes nothing. Each batch in the session is recorded as its own -- a second batching state, a retried batch that completes again, or a batching state visited again whose children or outcomes have changed -- and the key always holds the most recent one. A visit that finds the same children with the same outcomes, with no retry or rewind since, records nothing new. Until a new batch completes, the key still holds the previous batch's view, so check the `batch_finalized` event's `state` when more than one batch can have run.

## Canonical source per question

Multiple surfaces expose batch state. Use the right one for the question you're asking:

| Question | Canonical source |
|---|---|
| "Which children do I dispatch workers against?" | `scheduler.materialized_children` filtered by `ready_to_drive == true AND outcome != "spawn_failed"`. |
| "What happened to each submitted task this tick?" | `scheduler.feedback.entries` (keyed by short task name). |
| "Did this task's spawn fail, and why?" | `scheduler.errored[]` (typed per-task errors) and `materialized_children[*].outcome == "spawn_failed"`. |
| "Did the gate pass / should the parent advance?" | `blocking_conditions[0].output.all_complete` (and aggregate booleans for routing). |
| "Are every child's results in yet, and which children am I waiting on?" | `blocking_conditions[0].output.results_in` / `converge_blocked` / `outstanding`. |
| "What did each child produce (status / summary / payload)?" | `blocking_conditions[0].output.children[*].result` — read inline once `results_in` is `true`; never tick or query the child, and never poll `koto request get` for it. |
| "How is a bound leg going before it finishes?" | `koto request get <request-id>` — `legs[*].progress` and `legs[*].disposition`. This is the only place mid-flight progress exists. |
| "I restarted, or I'm not the session holding the gate — where's the result?" | `koto request get <request-id>` — `legs[*].result`. Same envelope the directive carried, promoted from the child's terminal tick. |
| "What reason should I render for a failed child?" | `children[*].reason` with `reason_source` as the provenance tag: in `blocking_conditions[0].output` while the parent waits in the batching state, and in `batch_final_view` (the terminal response, or `koto context get <parent> batch_final_view`) once the tick that completed the batch has moved the parent on. |
| "Which children are eligible for retry, and how do I invoke it?" | `reserved_actions[0].applies_to`, and `reserved_actions[0].evidence` submitted from a file (see "`reserved_actions`: the retry-discovery surface"). |
| "Is this the final batch outcome?" | `batch_final_view` on the terminal `done` response (its counts, booleans and `children[]`), or `koto context get <parent> batch_final_view` from a later non-terminal state. |
| "Are there children on disk I forgot about?" | `scheduler.feedback.orphan_candidates`. |
| "Is this child itself a sub-batch coordinator?" | `materialized_children[*].role == "coordinator"` with `subbatch_status` for inner-batch counts. |

`spawned_this_tick`, `already`, `blocked`, `skipped`, `errored` under `scheduler` are per-tick observations, useful for logging and diagnostics. Don't key dispatch or completion logic on them.

## Recovering from a bad task submission

If the coordinator submitted an incorrect task list (wrong names, wrong dependencies, wrong template), use `koto rewind <parent>` to go back to the state before the submission.

When the state you rewind out of has `materialize_children`, koto opens a new epoch and moves no child. A rewind out of any later state opens none: the same children and their results are still current when the parent returns to the batch. For example, if `parent` has children `parent.task-a` and `parent.task-b`:

```bash
koto rewind parent
# {"name":"parent","state":"gather","children":[...],"epoch":1}
```

After rewind:
- The old children stay at `parent.task-a` and `parent.task-b`, registered in epoch 0. They remain fully queryable.
- The next submission spawns each task's new child at the first free name: `parent.task-a-2` and `parent.task-b-2`. A second rewind's spawns skip both earlier names (`-3`).
- The gate and `koto workflows --children parent` count only the current epoch's children; a late completion from an old child doesn't count toward the new epoch.
- The rewind response's `epoch` field is the parent's epoch after the rewind (the number of its rewinds that left a `materialize_children` state). An older koto renamed the old children aside to `parent~<N>.<task>` and reported `superseded_branch` and `children_relocated`; this koto renames nothing and reports neither.

To inspect what happened in a prior attempt:

```bash
koto workflows --children parent --epoch 0  # that epoch's children, with their states
koto status parent.task-a                   # state, outcome, evidence
koto session dir parent.task-a              # the directory holding its full event log
```

The work done by those children (commits, test results, decisions) is still in the repo, and their koto context explains what decisions were made and why.

To clean up an earlier epoch's children when they're no longer needed:

```bash
koto session cleanup parent.task-a
koto session cleanup parent.task-b
```

A pinned child refuses cleanup (exit 2, code `pinned`). Read its pin's reason, and unpin it first with `koto session unpin <name>` only if the record can go.

## A parent made by an older koto

A parent whose batch was started by a koto that didn't keep a child list crosses over once, on its first advance (or rewind) under this koto: koto registers its existing children in its log and marks the crossover with a `child_list_begun` event. A `<parent>.<task>` session is registered under its task. Any other session whose header names the parent as its parent, such as one made with `koto init --parent`, is registered as a child outside the batch. A `<parent>~<N>.<task>` session left by an older koto's rewind is not registered, so the gate doesn't count it. After the crossover the parent reads its children exactly as a new one does.
