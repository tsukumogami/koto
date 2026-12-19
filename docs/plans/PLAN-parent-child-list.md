---
schema: plan/v2
status: Active
execution_mode: single-pr
tracking_level: none
upstream: docs/designs/DESIGN-parent-child-list.md
milestone: "A parent holds the list of its children"
step_count: 8
---

# PLAN: A parent holds the list of its children

## Status

Active

## Scope Summary

A batch parent records each child in its own log before it creates it
(`ChildRegistered`, with a parent-minted session id), reads only its
registered, uncollected children by name on each advance, and appends its
own `ChildCompleted` for each finished one. A child's terminal tick stops
writing to the parent. A lookalike name is skipped by a free-name search,
`session cleanup` collects a finished child before removing it, rewind opens
a new epoch instead of renaming children aside, and a parent already running
a batch crosses over through a one-time backfill marked by `ChildListBegun`.
The gate reports `child_missing`, `result_lost` and `unreadable`.

Left out, as the design leaves them open: creating a child under its
parent's bucket prefix (koto#702), a per-advance read cap, and removing the
reader for `ChildCompleted` events older children still write (koto#669).

## Decomposition Strategy

**Walking skeleton, one pull request.** The design's pieces only show their
value together: an event type with no writer, or a writer the gate doesn't
read, changes nothing anyone can observe. Step 1 therefore crosses the whole
path at once: the event types, the spawn that registers, the backfill for a
batch already running, and the scheduler and gate reading the list instead
of listing the store. Step 2 moves the result collection to the parent,
which is what the design is for. Later steps each add one behaviour on top:
the lookalike, cleanup, rewind, the sweep, the cost and cloud tests, and the
docs.

Before any name behaviour changed, the workspace's callers were searched for
`superseded_branch`, `children_relocated` and child names built by hand as
`<parent>.<task>`. None were found: the callers read child names from
`koto workflows --children` or the gate output, which keep reporting each
child's actual name.

The repository's delivery preference is the default, consolidated, and no
split branch fires: every step lands in one koto pull request.

## Steps

### Step 1: a batch parent finds its children from its own log

**Goal**: The batch scheduler registers each child in the parent's log
before creating it, and the scheduler and the `children-complete` gate read
the parent's children from those registrations rather than from a listing of
the store. A parent already running a batch with no registrations gets them
from a one-time backfill. Crosses spawn, the parent's log, the scheduler and
the gate, run on a three-task batch. A log holding any `ChildRegistered` or
`ChildListBegun` is read from its registrations; a log with neither (a parent
from before the change, or a parent whose children were all made with
`koto init --parent`) keeps today's header scan, so a parent that never ran a
batch doesn't lose children it already has. Within an epoch the latest
registration for a task wins, so a respawn (reclassification, or a retry of a
skipped or spawn-failed child) registers again with its new id, and a retry
that rewinds a failed child in place registers the same id again, which marks
it uncollected.

**Acceptance Criteria**:

- [ ] After `koto next` spawns a batch of three tasks, the parent's log holds
  three `child_registered` events, each before its child exists, each naming
  the child's session id, its name, its task and epoch 0, and each id equals
  the `session_id` in that child's header.
- [ ] The gate lists the three children with their states, and an advance of
  a batch whose children are all registered makes no `list()` call on the
  backend.
- [ ] A parent log written by the previous release (children spawned, one
  legacy `ChildCompleted`, no registrations) backfills on its first advance:
  it registers each session that names the parent in its header, whose name
  starts `<parent>.` and whose `parent_session_id` (when present) matches,
  appends one `child_list_begun` marker, and reports the same results as
  before. A second advance makes no listing call.
- [ ] A log holding the new events reads without error in the reader crate,
  and an older reader lands them in `Unknown`.

**Check**: `cargo test --test batch_child_list_test` passes its spawn,
registration and crossover cases, and `cargo test` passes in full.

**Dependencies**: None

**Files**: `koto-session-reader/src/engine/types.rs`, `src/cli/child_list.rs`, `src/cli/batch.rs`, `src/cli/init_child.rs`, `tests/batch_child_list_test.rs`

### Step 2: the parent collects its children's results itself

**Goal**: On each advance of a state with a `children-complete` gate, the
parent reads each registered, uncollected child of the current epoch by name
through `child_list::read_registered`, which already checks the header id and
answers `Child`, `Absent`, `OtherSession` or `Unreadable`. For each child that
is terminal and whose own log holds the `request_store.result` for its current
arrival, the parent appends its own `ChildCompleted` (with `session_id` set and
the result copied) to its own log. A batching state does this under the batch
lock `handle_next` already holds; a hookless gate state takes
`lock_state_file` only when it has something to append and skips the append
(reading the child's own log for that advance) when the lock is held. A child
counts as collected when the current epoch holds a `ChildCompleted` for its
registered id (`child_list::completion_is_current`). A child's terminal tick
writes only its own log: `append_child_completed_to_parent`,
`ChildCompletedAppend` and `parent_lacks_notice` in `src/cli/mod.rs` are
removed, `finish_terminal_tick`'s parent-append step goes, and the child's
cleanup is no longer deferred for a failed parent write. Logs with no
`ChildRegistered` or `ChildListBegun` keep today's header-scan read, which
still uses `ChildCompleted` events already in the log.

**Acceptance Criteria**:

- [ ] With the parent's state file made read-only, a child that finishes
  exits 0 with no warning and leaves the parent's file byte-identical; once
  write permission is back, the parent's next advance reports that child's
  result.
- [ ] A batch of three where two finish and one of those is removed with
  `koto session cleanup` after the parent collected it reports both results
  and the third child running.
- [ ] A registered child whose name now holds a session with a different id
  (`ChildRead::OtherSession`), or no session (`ChildRead::Absent`), is
  reported with `child_missing: true`, stays in `outstanding`, counts toward
  `needs_attention`, and is not respawned.
- [ ] A child that exists but can't be read (`ChildRead::Unreadable`) is
  reported pending with `unreadable: true`, and is read again on the next
  advance.
- [ ] Once collected, a child is not read again on later advances (checked
  with `tests/support/counting_backend.rs`: no `ReadEvents` for that child).

**Check**: `cargo test --test batch_child_list_test` passes its collection
cases (the read-only parent, the removed child, the missing and unreadable
children, no re-read once collected) alongside step 1's eight, and `cargo test`
passes in full (the `workflows_surface::materialize` tests race on HOME in
parallel and pass with `--test-threads=1`).

**Dependencies**: Step 1

**Files**: `src/cli/child_list.rs`, `src/cli/batch.rs`, `src/cli/mod.rs`, `tests/batch_child_list_test.rs`, `tests/support/counting_backend.rs`

### Step 3: a lookalike name can't take a batch slot

**Goal**: When the scheduler spawns a task it tries `<parent>.<task>`. If a
session already holds that name and it isn't the child registered for that
task in the current epoch (a lookalike made without `--parent`, or an
earlier epoch's child), the scheduler tries `<parent>.<task>-2`, `-3` and so
on. It registers the first free name through `child_list::mint_and_register`
and creates the child there. The search is the same for every task, so a task
literally named `task-b-2` goes through it too, and the suffix means nothing
to the parent, which reads by registered name and checks the id. The gate and
`koto workflows --children` report each child under its actual name. Children
made outside a batch register the same way: `koto init --parent` and
`koto session start --parent` append `ChildRegistered` to the named parent's
log, under the parent's lock, before they create the child, and refuse to
create the child when that append fails. The places in `src/cli/batch.rs`
that compose `format!("{}.{}", parent_name, task.name)` to find an existing
child read the registered name instead wherever the log has registrations,
and keep the composed name only on the legacy header-scan path. The plan-time
search of the workspace's callers found none that build `<parent>.<task>`
themselves, so no caller in another repository changes. A task reported
`child_missing` is not reported `ready_to_drive`, since there is no child at
its name to drive.

**Acceptance Criteria**:

- [ ] With `orch.task-b` created as an ordinary session (no `--parent`), a
  batch of `task-a`, `task-b` and `task-c` spawns `orch.task-b-2`, registers
  it under task `task-b`, and finishes once all three children finish.
  `outstanding` ends empty, and `orch.task-b` is untouched.
- [ ] A batch holding tasks `task-b` and `task-b-2`, with `orch.task-b`
  already taken by a lookalike, gives each task its own child. Neither
  task's child is read as the other's.
- [ ] `koto init <child> --parent <p>` and `koto session start <child>
  --parent <p>` each leave one `child_registered` event in `<p>`'s log,
  written before the child exists and naming the child's header
  `session_id`. When the parent's log can't be written, the command fails
  and no child session exists.
- [ ] A parent whose only children were made with `koto init --parent` reads
  them from its registrations, with no `list()` call.
- [ ] A task reported with `child_missing: true` shows `ready_to_drive: false`.

**Check**: `cargo test --test batch_child_list_test` passes the lookalike,
the suffix-named task, the `--parent` registration and the missing-child
`ready_to_drive` cases alongside steps 1 and 2. `cargo test` passes in full
(the `workflows_surface::materialize` tests race on HOME in parallel and pass
with `--test-threads=1`; `tests/pool_background.rs` has a timing test that
can fail once under full-suite load).

**Dependencies**: Step 2

**Files**: `src/cli/batch.rs`, `src/cli/child_list.rs`, `src/cli/init_child.rs`, `src/cli/session.rs`, `src/cli/mod.rs`, `tests/batch_child_list_test.rs`, `tests/cli_session_start.rs`

### Step 4: session cleanup collects a finished child before removing it

**Goal**: `koto session cleanup <child>` on a child its parent registered in
the current epoch, finished but not yet collected, records the child's
completion into the parent's log before it removes the child. It reads the
parent's registrations, takes the parent's lock (`lock_state_file`, the same
lock `child_list::register_unbatched` waits on), and appends the
`ChildCompleted` that `child_list::collect` would have written, so the
parent's next advance reports the child's result without opening a log that
no longer exists. A child the parent already collected, a child still
running, and a session no parent registered are removed as today. When the
parent's log can't be written, cleanup still removes the child (a named
removal goes ahead and reports what it broke), warns on stderr that the
child's result wasn't collected, and the parent's next gate reports the task
with `child_missing: true` and `result_lost: true` instead of `pending` with an
empty state. The step chooses where the fact that the child finished survives
its removal so the parent can tell `result_lost` from a child that never
finished, and says so in the commit. As the design's gate table says, a
`child_missing` task, `result_lost` or not, stays in `outstanding`, counts
toward `needs_attention`, and is not respawned within the epoch; the agent
resolves it with `retry_failed` or a rewind. A child registered outside a
batch (task `child_list::unbatched_task`, made by `koto init --parent` or
`koto session start --parent`) is collected the same way under its own
registration; `child_list::registered_names` and `task_of_name` keep leaving
it out of the task maps. The parent removing its own descendants (on its own
removal or replacement) collects nothing.

**Acceptance Criteria**:

- [ ] With a three-task batch where `parent.alpha` has reached `done` and
  the parent hasn't advanced since, `koto session cleanup parent.alpha`
  leaves one `child_completed` for `alpha` in the parent's log, naming
  alpha's registered `session_id`, appended before `parent.alpha` is
  removed. The parent's next gate reports alpha as `success` with its
  result, `beta` with its result once it finishes, and `gamma` running.
- [ ] Cleanup of a running child, of a child already collected, and of a
  session no parent registered writes nothing to any parent's log.
- [ ] With the parent's state file read-only, `koto session cleanup` on a
  finished, uncollected child still removes it, exits 0, and prints a
  warning naming the parent. Once the parent can be written again, its gate
  reports that task with `child_missing: true` and `result_lost: true`; the
  task stays in `outstanding`, counts toward `needs_attention`, and isn't
  respawned.
- [ ] A finished child made with `koto init --parent` and cleaned up is
  collected under its registration and doesn't appear as a batch task.

**Check**: `cargo test --test batch_child_cleanup_test` and
`cargo test --test batch_child_list_test` pass the new cleanup cases
alongside steps 1 to 3. `cargo test` passes in full (the
`workflows_surface::materialize` tests race on HOME in parallel and pass
with `--test-threads=1`; `tests/pool_background.rs` and
`session_pin_test::pinning_changes_no_hierarchy` have timing tests that can
fail once under full-suite load).

**Dependencies**: Step 3

**Files**: `src/cli/session.rs`, `src/cli/child_list.rs`, `src/cli/batch.rs`, `tests/batch_child_cleanup_test.rs`, `tests/batch_child_list_test.rs`

### Step 5: rewind opens a new epoch and renames nothing

**Goal**: `koto rewind` on a batch parent appends `Rewound` and moves no
child. `rewind_relocate_children` in `src/cli/mod.rs` and its rename to
`<parent>~<N>.<task>` go, with the header rewrite, bucket copy-then-delete
and rollback that serve it. The old epoch's registrations stay in the
parent's log and its children stay at their names with `parent_workflow`
untouched; `child_list::registered_children`, `uncollected_children` and
the gate already read only the current epoch, so the new epoch's spawn
finds the old child at `<parent>.<task>` and takes the first free name
through `child_list::free_name` (`<parent>.<task>-2`). The rewind response
drops `superseded_branch` and `children_relocated` and reports `epoch`, the
new epoch number. `koto workflows --children <parent>` lists the current
epoch's registered children, and `--epoch <N>` lists an earlier epoch's from
its registrations. The `ChildCompleted` epoch filter on `last_rewind_seq`
gives way to the registration's epoch wherever the log uses the child list;
the header-scan path for a log with no registrations keeps today's filter.
`derive_superseded_branches` and the `superseded_branches` field of
`workflows --children` are checked against the new rule: with no rename
there is no `~<N>` branch to report for a child-list parent. An uncollected
record (`src/session/uncollected.rs`, written by step 4's cleanup) from an
earlier epoch is matched on the registered id, so it never marks a new
epoch's child `result_lost`.

**Acceptance Criteria**:

- [ ] A three-task batch where two children finished, rewound to the
  batching state and resubmitted, renames no session (the sessions
  directory listing before the rewind is a subset of the one after), leaves
  all three old children at `parent.<task>` with byte-identical state files and spawns
  `parent.<task>-2` for each task, registered with epoch 1.
- [ ] The `rewind` response carries `epoch: 1` and has no
  `superseded_branch` or `children_relocated` field.
- [ ] The gate after the resubmit lists only the epoch-1 children, all
  pending; a `child_completed` from epoch 0 doesn't count toward epoch 1.
- [ ] `koto workflows --children parent` lists the three epoch-1 children,
  and `koto workflows --children parent --epoch 0` lists the three epoch-0
  children with their states.
- [ ] A second rewind gives `epoch: 2` and spawns names that skip both
  earlier epochs' (`-3`).

**Check**: `cargo test --test batch_rewind_test` and
`cargo test --test batch_child_list_test` pass their epoch cases alongside
steps 1 to 4, and `cargo test` passes in full (the
`workflows_surface::materialize` tests race on HOME in parallel and pass
with `--test-threads=1`; `tests/pool_background.rs`,
`session_pin_test::pinning_changes_no_hierarchy` and
`decisions_wake_test::the_wake_file_stays_bounded_across_two_thousand_answers`
have timing tests that can fail once under full-suite load).

**Dependencies**: Step 4

**Files**: `src/cli/mod.rs`, `src/cli/child_list.rs`, `src/cli/batch.rs`, `src/cli/workspace.rs`, `tests/batch_rewind_test.rs`, `tests/batch_child_list_test.rs`

### Step 6: the sweep compares a child against the parent's registration

**Goal**: `children_linked_to` in `src/cli/workspace.rs`, the walk that decides which sessions outside the walked set are a walked session's children, stops comparing a parent link with itself. Today it calls `link.names(&link.session, &id)`, so the name half of `ParentLink::names` always passes and only the id half does anything; a link written with no parent id (`session_id: None`) matches whatever session later takes that name (the second half of koto#951). The check moves to the walked session: a session is a child of walked session `w` when its link names `w` by name and, when both sides recorded one, by `w`'s header id. When `w` registers its children (`child_list::uses_child_list` on its log), the child must also be one of `w`'s registrations in any epoch (step 5 keeps earlier epochs' registrations in the log and their children at their names), matched on the child's name and header id through `child_list::registered_children_in` and `holds_registered`; a session that took a registered child's name under another id is not `w`'s child, whatever its link says. A parent off the child list keeps the name-and-id rule alone. The orphan list a spawning tick reports (`build_orphan_candidates` in `src/cli/batch.rs`) already reads registrations on the child list since step 2; this step pins that a suffixed child (`parent.<task>-2`, spawned after a rewind) is not listed as an orphan on the tick that spawns it, and that an earlier epoch's children are not listed either. The backfill is checked against the design's condition 2 so that children an older koto relocated on rewind (`<parent>~<N>.<task>`) don't join the current epoch.

**Acceptance Criteria**:

- [ ] A child whose parent link has no `session_id`, naming a parent that was cleaned up and whose name a new, unrelated session then took, is not swept or kept as the new session's child; a test covers it, and the same test with the link's id matching the new session's header counts it.
- [ ] For a parent on the child list, a session at a registered child's name whose header id differs from the registration's is not counted as the parent's child by the sweep, and a registered child from an earlier epoch is.
- [ ] After a rewind and resubmit, the spawning tick's `orphan_candidates` names neither the `-2` children nor the epoch-0 children.
- [ ] The backfill registers only sessions named `<parent>.<something>`, as the design's condition 2 says: on a parent an older koto rewound, a leftover `<parent>~<N>.<task>` session is not registered in the current epoch and is not counted by the gate.
- [ ] A parent with no registrations (`init --parent` children made by an older koto, no `child_list_begun`) is swept as before: the existing sweep and `kept_children` tests pass unchanged.

**Check**: the new cases in `tests/batch_child_list_test.rs` (and the sweep's tests in `src/cli/workspace.rs`) pass alongside steps 1 to 5, and `cargo test` passes in full (the `workflows_surface::materialize` tests race on HOME in parallel and pass with `--test-threads=1`; `tests/pool_background.rs`, `session_pin_test::pinning_changes_no_hierarchy` and `decisions_wake_test::the_wake_file_stays_bounded_across_two_thousand_answers` have timing tests that can fail once under full-suite load).

**Dependencies**: Step 5

**Files**: `src/cli/workspace.rs`, `src/session/parent_link.rs`, `src/cli/child_list.rs`, `src/cli/batch.rs`, `tests/batch_child_list_test.rs`

### Step 7: an advance's reads are counted, a bucket-only child is read, and older children keep their parent

**Goal**: Pin what one advance of a batch parent on the child list costs, and settle whether the cloud backend reads a child that exists only in the bucket (design Test Plan items 6 and 7). Steps 1 to 6 already route the gate, the scheduler and the collection through the parent's registrations, read by exact name (`child_list::uncollected_children`, `read_registered`), so this step adds tests and changes code only if a test shows a listing or an extra read. Over `tests/support/counting_backend.rs` (`CountingBackend`, `list_count`, `calls`), an advance of a 200-child batch with 150 already collected (the parent's own `child_completed` for each) makes no `list()` call and reads exactly the 50 uncollected children, once each. The cloud case uses the fake bucket in `tests/support/fake_s3.rs`, as `tests/cloud_context_batch_test.rs` does. A parent whose host has no local copy of a registered child reads that child by name from the bucket and appends its `child_completed`. If the cloud backend's `read_events` doesn't pull a bucket-only session, the test records the gap (the gate reports the child `unreadable`, pending, and it is read again) and the step says so instead of changing the backend. Step 6 narrowed the backfill to `<parent>.<task>` names, which drops a legacy parent's children made with `koto init --parent` under any other name from that parent's list the first time a new `--parent` child registers it. This step restores them: the backfill registers a `<parent>.<task>` session under its task, keeps leaving out `<parent>~<N>.<task>` sessions an older koto's rewind relocated, and registers any other session whose header names this parent (and whose `parent_session_id`, when present, matches) under `child_list::unbatched_task`, as step 1 did. Finally the step confirms that every scenario in the design's Test Plan has a test, naming each test in its summary.

**Acceptance Criteria**:

- [ ] A counting-backend test advances a 200-child batch with 150 collected: `list_count()` is 0, and the calls hold exactly 50 child reads, none of a collected child and none twice.
- [ ] The same advance with the 50 uncollected children finished appends 50 `child_completed` events with each child's registered session id, and a second advance reads no child.
- [ ] A fake-bucket test: with a registered child present only in the bucket, the parent's advance collects its result. If the backend can't read it, the test asserts `unreadable: true` and pending instead, and the step's summary names the gap.
- [ ] A legacy parent with a child `side-job` made by `koto init side-job --parent <p>` before this change, and no registrations, keeps `side-job` in `koto workflows --children <p>` after a new `koto init <p>.extra --parent <p>` registers it; a `<p>~1.task-a` session from an older rewind is still not registered.
- [ ] Each of the design's Test Plan scenarios (three children with one removed, both variants; parent unwritable while a child finishes; lookalike; rewind keeps names; crossover; cost; cloud read; older reader) maps to a named test that passes, and the step's summary lists the mapping.
- [ ] No listing is reintroduced: a parent off the child list (no registrations, no `child_list_begun`) still lists as before, and the existing `batch_child_list_test` and cloud batch tests pass unchanged.

**Check**: the new cases pass alongside `cargo test --test batch_child_list_test` (29 cases after step 6) and the cloud batch tests, and `cargo test` passes in full. The `workflows_surface::materialize` tests race on HOME in parallel and pass with `--test-threads=1`. `tests/pool_background.rs`, `session_pin_test::pinning_changes_no_hierarchy` and `decisions_wake_test::the_wake_file_stays_bounded_across_two_thousand_answers` have timing tests that can fail once under full-suite load.

**Dependencies**: Step 6

**Files**: `src/cli/child_list.rs` (the backfill), `tests/batch_child_list_test.rs` (or a new `tests/batch_child_cost_test.rs`), `tests/support/counting_backend.rs`, `tests/support/fake_s3.rs`, a cloud batch test beside `tests/cloud_context_batch_test.rs`, and `src/cli/child_list.rs` or `src/cli/batch.rs` only if a count shows an extra read.

### Step 8: docs and skills describe the child list

**Goal**: The user-facing docs and the three koto-skills describe how a batch parent now holds its children, so an agent reading them meets what koto does. Steps 1 to 7 changed behaviour and left the text to this step: the `children-complete` gate's per-child `child_missing`, `result_lost` and `unreadable` fields (steps 2 and 4); a batch child's name may carry a `-2`, `-3` suffix when `<parent>.<task>` is held by a session that isn't that task's child, or after a rewind (steps 3 and 5), so a child is named by what the gate and `koto workflows --children` report, never composed as `<parent>.<task>`; `koto init --parent` and `koto session start --parent` register the child in the parent's log first and fail with nothing created when that write fails (step 3); `koto session cleanup` collects a finished, uncollected child before removing it, and warns when the parent can't be written (step 4); rewind opens a new epoch, renames nothing, reports `epoch`, and `koto workflows --children <parent> --epoch <N>` lists an earlier epoch (step 5, whose command-reference and batch-workflows text this step completes); a child's terminal tick no longer writes to its parent, the parent collects on its own advance (step 2); and a legacy parent crosses over once, keeping `<parent>.<task>` children under their task and other `--parent` children as unbatched children, while `<parent>~<N>.<task>` branches stay out (steps 6 and 7). `DESIGN-batch-rewind.md` points to `DESIGN-parent-child-list.md` for what replaced the rename, and the latter's Decision 5 condition 2 text is brought in line with the backfill step 7 shipped.

**Acceptance Criteria**:

- [ ] `plugins/koto-skills/skills/koto-user/references/response-shapes.md` and `error-handling.md` document `child_missing`, `result_lost` and `unreadable` on a gate child entry: what each means, that a missing child stays outstanding, counts toward `needs_attention` and isn't respawned, and that an unreadable child is pending and read again.
- [ ] `batch-workflows.md` (koto-user) and `batch-authoring.md` (koto-author) say a batch child's name is the one the gate reports, may carry a `-<N>` suffix, and is never built by hand as `<parent>.<task>`; no remaining text in the three skills or `docs/guides/` says children are always named `<parent>.<task>`.
- [ ] The koto-user skill says the parent collects its children's results on its own advance, that `koto init --parent` and `koto session start --parent` register the child first (and create nothing when that fails), and that `koto session cleanup` collects a finished child before removing it.
- [ ] The rewind text in `command-reference.md` and `batch-workflows.md` describes the epoch, the `-2` children, the `epoch` field and `--epoch`, and names `superseded_branch` and `children_relocated` only as what an older koto reported.
- [ ] The koto-adhoc `SKILL.md` matches the above wherever it describes batches, children or rewind.
- [ ] `docs/designs/current/DESIGN-batch-rewind.md` carries a pointer to `DESIGN-parent-child-list.md`, and that design's condition 2 says what the backfill registers: `<parent>.<task>` under its task, any other session whose header names the parent under the unbatched pseudo-task, and no `<parent>~<N>.<task>`.
- [ ] `cargo test --test doc_names` passes with no new allow-list entry, and `scripts/run-evals.sh` is run for each changed skill with results recorded for the PR description.

**Check**: `cargo test --test doc_names` passes; `grep -rn '<parent>\.<task>' plugins/koto-skills docs/guides` shows no text claiming that name is always a child's; `scripts/run-evals.sh koto-user`, `koto-author` and `koto-adhoc` (each skill changed) report every eval graded, with results in the eval table format CLAUDE.md gives; `cargo test` passes in full (the `workflows_surface::materialize` tests race on HOME in parallel and pass with `--test-threads=1`).

**Dependencies**: Step 7

**Files**: `plugins/koto-skills/skills/koto-user/references/batch-workflows.md`, `plugins/koto-skills/skills/koto-user/references/command-reference.md`, `plugins/koto-skills/skills/koto-user/references/response-shapes.md`, `plugins/koto-skills/skills/koto-user/references/error-handling.md`, `plugins/koto-skills/skills/koto-user/SKILL.md`, `plugins/koto-skills/skills/koto-author/references/batch-authoring.md`, `plugins/koto-skills/skills/koto-adhoc/SKILL.md`, the skills' `evals/` where a new behaviour needs an eval, `docs/guides/cli-usage.md`, `docs/designs/current/DESIGN-batch-rewind.md`, `docs/designs/DESIGN-parent-child-list.md`
