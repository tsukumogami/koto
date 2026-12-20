---
schema: design/v1
status: Current
problem: |
  A koto batch parent finds its children by listing every session in the
  store and keeping the ones whose header names it, and it learns a child
  finished from an event the child's own tick appends to the parent's log.
  Both fail in ways that lose work. A child that finishes while its parent
  can't be written leaves no notice, and once the child is removed the
  parent reports it pending with no state and its result is gone. A session
  with a name that looks like a child's (`<parent>.<task>`) that isn't one
  takes the slot: the batch never spawns the task, reports it pending, and
  never completes. On a host without local copies the listing returns bucket-only
  sessions with no parent link, so the parent can't see children that
  exist. `rewind` works around name reuse by renaming every old child to
  `<parent>~<N>.<task>`, a rename that rewrites headers and bucket prefixes
  and has its own rollback and partial-failure states.
decision: |
  The parent's own log holds the list of its children: a new
  `ChildRegistered` event, appended by the parent before it creates the
  child, carries the child's session id (minted by the parent), its name,
  its task and its epoch. A parent advance reads exactly the registered,
  not-yet-collected children of the current epoch by name, checks each
  one's header session id against the registration, and appends its own
  `ChildCompleted` for each terminal one it reads. A child's terminal tick
  stops writing into the parent's log. A rewind opens a new epoch and moves
  nothing; the new epoch's children take the first free name. A removal
  command collects a finished child into its parent's log before it removes
  the child. A parent in the middle of a batch when the change ships
  registers the children it can prove are its own in one backfill, recorded
  with a marker so it never runs again.
rationale: |
  The parent's log is the one place that is already the parent's, already
  synced, already rewound by the epoch rule and already read at every
  advance, so a list there needs no new store, no new sync path and no
  second writer. Registering before creating, with a parent-minted id,
  makes a child's identity something the parent knows rather than
  something it infers from a name, so a lookalike can neither join the
  batch nor block it. Reading only uncollected children by exact name
  replaces an O(store) listing with O(open children) reads and stops
  re-reading a child once its result is in the parent's log. Removing the
  child's write into the parent removes the cases where a finishing child
  can't reach its parent, at the price of one rule: a child must be
  collected before it is made unreadable.
upstream: docs/briefs/BRIEF-parent-child-list.md
---

# DESIGN: A parent holds the list of its children

## Status

Current

## Context and Problem Statement

A batch parent (a state with `materialize_children`) creates one child
session per task, named `<parent>.<task>`, and its `children-complete` gate
reports each child's state and result. Three things about how it does that
today cause trouble. I label each by how I know it: **reproduced** means I
ran it against a build of `main` (`a94983af`, after the removal of unused
lineage commands in koto#1032) in a temporary `KOTO_SESSIONS_BASE` and
`HOME`, on the local backend, with no cloud setting in the environment;
**read** means seen in the code; **inferred** means concluded from those.

**How the parent finds its children.** `build_children_complete_output`
(`src/cli/batch.rs`), the scheduler's snapshot functions, rewind
(`rewind_relocate_children` in `src/cli/mod.rs`), `workflows --children`
and several others call `backend.list()` and keep the sessions whose header
`parent_workflow` equals the parent's name. Some of them also require the
name to start with `<parent>.` (read). There is no list on the parent. The
listing is O(every session in the store), and on the cloud backend a session
that exists only in the bucket comes back as a placeholder with no parent
link (`CloudBackend::list`, `src/session/cloud.rs`, read), so a parent on a
host without local copies of its children can't see them (inferred from the
read; not run, because it needs a bucket).

**How the parent learns a child finished.** On the child's terminal tick,
`finish_terminal_tick` calls `append_child_completed_to_parent`
(`src/cli/mod.rs`), which appends a `ChildCompleted` event, carrying a copy
of the child's result, to the parent's log. If the append fails, the child
defers its own cleanup and warns (reproduced). If the child is later
removed without the parent having ticked, nothing carries its result. I
reproduced this: with the parent's state file made read-only, two children
finished (each warned `failed to notify parent of child completion` and was
kept); write permission was restored; I ran `koto session cleanup` on one of
them; the parent's next advance listed it as `outcome: pending`, `state: ""`,
and `outstanding` named it. The finished child's result was gone, and the
batch scheduler treats a task with no snapshot as not yet spawned (read, in
`augment_snapshots_with_child_completed`'s own comment), so it would spawn
the task again (inferred; I did not run a second tick past the gate).

The child's write into the parent also has the problems koto#409 names: on
the cloud backend it is a push into another session's prefix, a migrated
parent refuses it (`session_migrated`), and it breaks the rule that only a
session writes its own log.

**What a lookalike does.** I created `orch.task-b` as an ordinary session
with no `--parent`, then submitted a batch with a `task-b` task. The
scheduler didn't spawn `task-b` (the name was taken), the gate listed
`orch.task-b` as `pending` with `state: ""` forever, and after the other two
children finished the gate still reported `outstanding: ["orch.task-b"]`
(reproduced). The batch can't finish, and the cause is invisible to the
agent driving it.

**What rewind does about names.** Because children are found by name, a
rewound batch that reuses a task name needs the old child's name free.
`rewind_relocate_children` renames each old child to `<parent>~<N>.<task>`,
rewrites its `parent_workflow`, and under the cloud backend copies its
bucket objects and rolls back on failure (`DESIGN-batch-rewind.md`; read).
`tests/batch_rewind_test.rs` asserts the rename and that the old name is
free afterwards (read).

Related open issues this design settles or changes: koto#409 (the child's
terminal write), koto#951 (batch spawns and `session start --parent` don't
write the parent link, and the sweep's name check is a no-op), and koto#702
(a child created by a parent's tick takes the prefix of the directory the
tick ran in, splitting a family across two bucket prefixes). koto#705
(`session hierarchy` pulls unrelated trees in through a shared dispatcher
anchor) concerns the retention walk, which this design leaves alone; see
Consequences.

## Decision Drivers

- A parent must get every child's result even when the parent could not be
  reached as the child finished.
- A session that is not the parent's child must not affect the parent in
  any way, whatever it is named.
- A session writes only its own log.
- Cost per advance must be bounded by something the parent already knows,
  not by the size of the store.
- Batches running when the change ships must finish without operator work.
- The change must work on the local backend and under the cloud backend,
  where one host may not hold every child.
- koto commands are used only by this workspace, so there is no
  compatibility period. The one constraint is that a parent and its
  children may briefly run under different koto versions on different
  hosts.
- A later change will replace a session that has running children; the list
  has to be something that change can move or re-point.

## Considered Options

### Decision 1: Where the child list lives

**Chosen: events in the parent's own log.** A `ChildRegistered` event:

```json
{"type":"child_registered","payload":{
  "session_id":"<id the parent minted for the child>",
  "name":"orch.task-a",
  "task_name":"task-a",
  "epoch":0 }}
```

The parent appends it before creating the child, under the tick lock it
already holds on a batching state. `epoch` is the number of rewinds in the
parent's log at that moment that left a state with `materialize_children`;
a rewind out of any other state doesn't count (Decision 3). A registration with no child
behind it (a crash between the append and the create) is harmless: the next
tick finds the name free or occupied by a session whose id differs, and
treats the task as not spawned (see Decision 3).

Why this and not the others:

- **A context key on the parent** (`children/<task>`). Rejected: keys are
  not rewound by the epoch rule, so the list would need its own epoch
  handling, and a key write is a second kind of write to keep consistent with
  the log.
- **A field in the parent's header.** Rejected: the header is written once,
  and rewriting it for every spawn is the pattern the rewind rename already
  suffers from.
- **A list stored on each child only** (what `parent_workflow` and
  `parent_session_id` are today). That is the thing that fails: finding
  children means finding sessions.
- **A separate index file in the store.** Rejected: a new sync path, and an
  index of sessions that one host writes and another host needs.

The child's header already carries `parent_session_id`, filled from the
parent's header at creation (`child_lineage`, `src/cli/init_child.rs`;
read). The parent's id in the child and the child's id in the parent
cross-check each other; Decision 2 uses that.

Children created outside a batch (`koto init --parent`, `koto session start
--parent`) register the same way: the creating command appends
`ChildRegistered` to the named parent's log, under the parent's lock, before
it creates the child, and refuses to create the child if that append fails.
That makes the creating command the writer of a parent's log for one event.
It is a write the parent's operator causes, once, at creation, and it is
what koto#951 asks for ("write the same parent link"); the alternative, an
unregistered child, is the lookalike problem again. Whether `session start
--parent` should instead refuse a parent that isn't running is left to that
command's own rules and is not changed here.

### Decision 2: What the parent reads on an advance, and its cost

**Chosen: the uncollected children of the current epoch, by exact name, and
nothing else.**

On each advance of a batching state the parent:

1. Replays its own log (it already does) to build the list: registered
   children of the current epoch, minus those with a `ChildCompleted` of its
   own for the current arrival (the collected ones).
2. For each uncollected child, reads that session by name: its header and
   the tail of its log. If the header's `session_id` isn't the registered
   id, the session at that name is not the child (it was removed and the
   name taken, or it never was). The parent records nothing and reports the
   task as `child_missing` (new gate field, see Solution Architecture).
3. If the child is terminal and its own log holds the `request_store.result`
   for its current arrival (the record the child already writes to its own
   log on every arrival; read), the parent appends `ChildCompleted`,
   carrying the result copy, to its own log. This is the collection. A
   result is read only from the child's log, never from a name listing.
4. A child that can't be read (other host, bucket error, unreadable log) is
   reported as pending with `unreadable: true`, not as missing, and is read
   again on the next advance.

Cost: no `backend.list()` call on the advance path, and reads equal to the
number of registered children not yet collected in the current epoch. A
child costs one read until it is collected and none after. For a batch of
`N` children that all finish between two advances, that advance does `N`
reads and appends `N` events; every later one does zero. The worst case is
therefore bounded by the batch size, which the parent holds, and it
shrinks as the batch finishes. I have not measured the read cost against a
bucket (koto#745 reports 28 minutes for a 3 MB, 2,500-file session; a child
read here touches the header and the log, not its context keys, so I
expect it to be far smaller, but that is inferred). The test plan includes a
counting-backend test for the call counts, which does not need a bucket;
the cloud read is the one claim that needs a fake bucket test (below).

How this meets koto#702: the parent no longer needs to enumerate under a
prefix to find its family, since it reads each child by name. The registration
also gives a place to record where the child lives. I decided to record
nothing about the prefix: reading a child by name already resolves its
recorded home (`home_prefix`, `src/session/cloud.rs`; read), so the family
being split across two prefixes stops affecting the parent's collection.
Whether the child should be created under the parent's prefix instead
(what koto#702 asks for) stays open and doesn't gate this design; it is
listed under "Left open" below.

Alternatives for the read:

- **Scan by link, as today.** O(store); the cloud placeholder gap. Rejected.
- **Read every registered child on every advance.** Simpler, but a long
  batch re-reads finished children each advance for no reason. Rejected
  for the cost; the collected set is already in the log.
- **Read only children a wake or notice names.** Needs a notice, which is the
  write this design removes. Rejected.
- **A per-advance cap on reads.** Not added. The set read is already
  bounded by the batch size and shrinks; a cap would add a partial-gate
  state (some children neither read nor reported) for a cost I have no
  timed run showing a problem. If a timed run on a bucket shows one, a cap
  is additive.

### Decision 3: What happens when the name is taken, and what rewind does

**Chosen: a child's name is a label, taken at spawn from the first free
one; a rewind out of the batching state opens a new epoch, and no rewind
moves anything.**

When the parent spawns a task it tries `<parent>.<task>`. If that name is
occupied by any session other than the child already registered for that
task and epoch (the lookalike, or an old epoch's child), it tries
`<parent>.<task>-2`, `-3`, and so on, registers the first free one, and
creates it. The gate and `workflows --children` report each child's actual
name. Because the parent reads by the registered name and checks the id,
the suffix carries no meaning and can't collide with another task: a task
literally named `task-b-2` goes through the same free-name search.

Only a rewind out of a state with `materialize_children` opens an epoch.
Any other rewind leaves the epoch, its registrations and its collected
results current, so a parent rewound toward its batch from a later state
finds the same children. The log doesn't carry the template, so the
`Rewound` event records which it was in `opens_epoch`. An event without the
field, from an older koto, opened an epoch when an earlier `SchedulerRan` or
`BatchFinalized` names the state it left.

Such a rewind appends `Rewound` (as it does) and then nothing else: the old
epoch's registrations stay in the log, the old children stay where they
are, with their names and `parent_workflow` untouched, and the gate and
scheduler read only the current epoch's registrations. The epoch filter on
`ChildCompleted` (`last_rewind_seq`) is replaced by the `epoch` on the
registration, which is the same boundary stated on the thing it filters.
`koto workflows --children <parent>` lists the current epoch;
`--epoch <N>` lists an earlier one, from the registrations. A child is
matched by its registered id, not its name: a same-name replace that moves
a finished parent aside renames its children and leaves its log as it was.
The `superseded_branch` and `children_relocated` fields of the `rewind`
response go away; it reports `epoch` (the new number) instead.

Rejected:

- **Keep the rename and only add the list.** The rename is the cost this
  change is meant to remove: header rewrites, bucket copy-then-delete, a
  rollback path, and a partial state `session resolve` has to repair
  (`DESIGN-batch-rewind.md`, read).
- **Fail the spawn when the name is taken.** It turns a lookalike into a
  batch that can't run, which is the problem. The task would show up under
  `spawn_failed` (reproduced as the behaviour of the equivalent silent
  skip), and the agent has no action that fixes it short of renaming or
  removing someone else's session.
- **Always name children by id** (`<parent>.<session id>`). Rejected: names
  are what people and scripts read in the gate output and
  `workflows --children`, and `<parent>.<task>` is right in every case but
  the collision.

Callers that build `<parent>.<task>` themselves rather than reading the
name from the gate output or `workflows --children` would break on a
collision. I searched shirabe and niwa for `superseded_branch`,
`children_relocated` and a hand-built composed name and found none, but the
search was a text search of two repos and is not proof (inferred). The
implementation's first step is to repeat that search across the workspace.

### Decision 4: What stops a child from being lost to its own removal

**Chosen: collect before removing.** A child's terminal tick no longer
writes to the parent, so a finished child's result lives in the child until
the parent collects it. Today the tick keeps any session with lineage
(read, `finish_terminal_tick`), so koto itself doesn't remove an
uncollected child. The command that does is `koto session cleanup <child>`,
and the parent's own removal of its terminal descendants.

- `koto session cleanup` on a session whose parent has registered it and
  not yet collected it, and which is terminal, first runs the parent's
  collection for that one child (steps 2 and 3 above) under the parent's
  lock, then removes the child. It follows the existing cleanup rule
  (a named removal goes ahead and reports what it broke): if the parent
  can't be written, cleanup still removes the child, prints a warning that
  the child's result was not collected, and the parent's next advance
  reports the task as `child_missing` with `result_lost: true` rather than
  pending.
- The parent removing its descendants (on its own removal or replacement)
  needs no collection: the batch is over.

This puts a parent-side write into a command that isn't the parent's tick.
I accept that because it is the parent's own collection, run on the
parent's behalf at the one moment the child is about to stop being
readable, and because the alternative (refuse to remove an uncollected
child) changes cleanup's refusal rules, which are settled elsewhere.

### Decision 5: How batches already running cross over

**Chosen: a one-time backfill by the parent, then the new rules; the old
notice stays readable.**

On the first advance of a batching state in which the current epoch has no
`ChildRegistered` and the log shows children were spawned (a
`SchedulerRan` with `spawned_count > 0` in this epoch, or a legacy
`ChildCompleted` for it), the parent does one store listing and registers
each session where all of these hold:

1. its header's `parent_workflow` is this parent;
2. its name is not `<parent>~<N>.<task>`, a branch an older koto's rewind
   moved aside. A session named `<parent>.<task>` is registered under that
   task; any other session is registered under the unbatched pseudo-task
   (`.<child name>`), so a `koto init --parent` child named outside the
   parent's prefix keeps its parent without taking a batch slot;
3. its header's `parent_session_id`, when present, equals this parent's
   `session_id`, or the id of an earlier session whose run this parent's log
   carries on: one `koto session replace` replaced without `--restart`, or
   one `koto session import` copied.

It then appends a `ChildListBegun { epoch, source: "backfill" }` marker. A
parent whose log holds the marker never lists again. The registrations
carry the child's actual session id, read from its header. Legacy
`ChildCompleted` events in the parent's log count as collected, by `child_name`.

On the cloud backend the listing shows only the name of a session this host
holds no copy of, so the backfill reads the header of each such session named
`<parent>.<something>` before it applies the conditions. It reads every child
before it registers the first. When the bucket can't be listed, or a header
can't be read, it fails with nothing written and the next advance tries again:
a marker written over a missing child would have the scheduler start that
child a second time, under the next free name. The same holds for the backfill
a rewind makes and the one a first `koto init --parent` makes. A child only the
bucket holds under a name outside `<parent>.` isn't found, since that would
take reading every session in the bucket; the header scan didn't find it
either.

Condition 3 is what rejects a lookalike created after the batch started
(its header has no parent, or another parent). It can't reject a lookalike
that was created with `--parent <this parent>` by hand before the change:
that session is already a child by every rule koto applied, and the backfill
keeps it as one. A child created before `parent_session_id` was recorded has
none; for those, condition 1 and 2 decide. I haven't checked which koto
release began filling `parent_session_id`, so I can't say how many
long-running batches are in that group (not checked).

Running mixed versions:

- **New parent, old child koto.** The old child still appends
  `ChildCompleted` to the parent. The new parent keeps reading
  `ChildCompleted` events regardless of who wrote them, so those
  collections count. That reader stays until no host runs a koto older than
  the version this ships in; koto#669 (open) is the missing floor that would
  let anyone say so, so removal of the reader is not scheduled here.
- **Old parent, new children.** An old parent finds children by header scan
  and reads `ChildCompleted` for cleaned-up ones. A new child doesn't write
  one and isn't cleaned up at its tick (lineage keeps it), so an old parent
  still sees it on disk. It would not see a child removed by `session
  cleanup` after collection, since the notice is now in the parent's log
  only when the new koto collected it; a parent running an old koto has no
  collection. That is a window, and it closes when the parent's host
  updates. I consider it acceptable because a parent and its children run
  on one host in this workspace's use (inferred; not checked against every caller).
- **Superseded branches from earlier rewinds** (`<parent>~<N>.<task>`)
  keep being listed by the existing header-based read, as a read only, for
  as long as a parent has such branches. No new ones are created.

## Decision Outcome

The five decisions compose into one model. The parent's log is the
authority for what its children are. The parent mints each child's id,
records it before creating the child, and from then on identifies the child
by that id, not by its name. A child writes only its own log, including its
result. The parent reads its uncollected children and writes its own record
of what it read. A rewind out of the batching state starts a new epoch in
the same list. A lookalike
has no registration, so no read, relocation or result belongs to it. A
running batch gets one backfill and then follows the same rules.

## Solution Architecture

### Overview

```
parent log:  ... ChildRegistered(task-a, id A, epoch 0)
                 ChildRegistered(task-b, id B, epoch 0)
                 ... SchedulerRan ...
child A log:  ... terminal, request_store.result       (child's own log only)
advance:      read A and B by name, check header id,
              append ChildCompleted(task-a, result copy)   (parent's own log)
```

### Components

- **`koto-session-reader` event types** (`koto-session-reader/src/engine/types.rs`):
  add `ChildRegistered` and `ChildListBegun`; add an optional `session_id`
  to `ChildCompleted` (additive, omitted when none). An older reader lands
  both new events in `Unknown` and keeps reading the log, as it does for
  every additive event (read, the comments on the other additive variants).
- **Child list reader** (new, in `src/cli/batch.rs` or a module beside it):
  `children_of(events) -> Vec<RegisteredChild>` for the current epoch, and
  `collected(events)`. All gate, scheduler, rewind, status and
  `workflows --children` code that today filters `backend.list()` by
  `parent_workflow` goes through it.
- **Collection** (`collect_child(backend, parent, child) -> Collected`):
  the read in Decision 2, steps 2 to 4. Called from the advance and from
  `session cleanup`.
- **Spawn** (`spawn_ready_task`, `spawn_skip_marker_task`, `init --parent`,
  `session start --parent`): free-name search, register, then create with the
  minted id (`init_child` already takes a caller-supplied `session_id`;
  read).
- **Child terminal tick**: `append_child_completed_to_parent`,
  `ChildCompletedAppend` and `parent_lacks_notice` are removed;
  `finish_terminal_tick`'s step 5 goes. The deferral of the child's cleanup
  on a failed parent append disappears with it.
- **Rewind**: `rewind_relocate_children` and its cloud rollback are removed;
  `handle_rewind` reports the epoch.
- **Backfill**: Decision 5, run once from the gate path.

### Key Interfaces

The `children-complete` gate's per-child entry keeps `name`, `state`,
`complete`, `outcome`, `result`. It gains:

| Field | Meaning |
|-------|---------|
| `child_missing` | the registered name holds no session, or one with a different id |
| `result_lost` | with `child_missing`: the child finished and was removed uncollected |
| `unreadable` | the child exists but couldn't be read this advance |

`child_missing` and `unreadable` count toward `needs_attention` and keep the
child in `outstanding`. A missing child is not respawned within the same
epoch; the agent resolves it with the existing `retry_failed` or by a
rewind.

`rewind` response: `epoch` replaces `superseded_branch` and
`children_relocated`. `workflows --children <parent> [--epoch N]`.

### Data Flow

Spawn: tick -> pick free name -> mint id -> append `ChildRegistered` ->
create child with that id. Finish: child tick -> writes its own log
(`request_store.result`) and nothing else. Advance: parent tick -> replay
log -> read uncollected children -> append `ChildCompleted` for each
terminal one -> evaluate the gate. Cleanup of a child: collect, then remove.

## Implementation Approach

1. Event types and the child list reader, with no behaviour change: tests
   that the list is derived correctly from a log, including epochs and the
   `Unknown` fallback on an older reader.
2. Spawn registers before it creates and picks a free name; `init --parent`
   and `session start --parent` register. The gate and scheduler read the
   list instead of `backend.list()`. The backfill goes in with this step,
   since the gate can't read a legacy batch without it.
3. Collection on the parent's advance; the child's terminal tick stops
   writing into the parent; the parent-append deferral is deleted.
4. `session cleanup` collects first.
5. Rewind stops relocating; the response and `workflows --children`
   change; `DESIGN-batch-rewind.md` gets a pointer to this design and its
   status updated to reflect what it still governs (the epoch rule).
6. koto#951's second half, the sweep's name check, is fixed in the same
   series because the sweep decides what a link names; with the list, it
   can compare against the registration instead of the name.
7. Workspace-wide search for hand-built composed names; update the skill
   reference text that describes `~N` branches.

Steps 1 and 2 are required before 3; 3 before 4.

## Test Plan

Each scenario below is an integration test in the `tests/batch_*_test.rs`
style (the harness in `tests/batch_rewind_test.rs` and
`tests/support/koto_command.rs`, which strips cloud settings from the
environment).

1. **Three children, two finish, one removed.** Start a batch of three,
   finish `a` and `b`, run `koto session cleanup` on `a`, advance the
   parent: the gate reports `a` and `b` with their results and `c` running.
   Today's code also passes this one because the notice was written at
   finish (reproduced); the test is kept because it must still pass once
   the notice is gone, and a second variant removes `a` with the parent
   unwritable (cleanup's warning path) and expects `child_missing` with
   `result_lost`, not `pending` with an empty state.
2. **Parent unwritable while a child finishes.** `chmod a-w` the parent's
   state file, finish a child, restore, advance: the child's tick exits 0
   with no warning and leaves the parent's file byte-identical; the
   advance reports the result. Today the same steps print the `failed to
   notify parent` warning and defer cleanup (reproduced).
3. **Lookalike.** Create `orch.task-b` with no parent, submit a batch with
   `task-b`: the scheduler spawns `orch.task-b-2`, the gate lists it under
   that name, the lookalike is never read or modified, and the batch
   completes. Today the batch never completes (reproduced). A second
   variant creates the other session with `koto init --parent orch`, which
   registers it as a child of `orch` in its own right (it is one), and
   expects the batch's `task-b` to take `orch.task-b-2` and the hand-made
   child to stay out of the batch's slots.
4. **Rewind keeps names.** Rewind a batch parent: no session is renamed
   (compare directory listings before and after), the old children keep
   their headers byte for byte, the new epoch's children take free names,
   and `workflows --children orch --epoch 0` lists the old ones.
5. **Crossover.** A parent log fixture written by the previous release
   (children spawned, one legacy `ChildCompleted`, no registrations): the
   first advance backfills once, appends the marker, reports the same
   results as before, and a second advance makes no listing call.
6. **Cost.** A counting `SessionBackend` wrapper over the local backend:
   an advance of a 200-child batch with 150 collected makes no `list()`
   call and exactly 50 child reads.
7. **Cloud read** (fake bucket, if the existing harness supports one; if
   not, left as a stated gap): a parent on a host with no local copy of a
   child reads it by name from the bucket and collects its result.
   Whether `read_events` on the cloud backend pulls a bucket-only session
   is read-only knowledge so far; this test is what settles it.
8. **Older reader.** The reader crate parses a log containing the new
   events as `Unknown` without error.

## Security Considerations

The list is data the parent trusts, so what could forge it matters. Only a
process that can write the parent's log can add a registration, which is
the same set that can already write `ChildCompleted` or evidence; no new
principal gains a write. A child's result is read from the child's own log,
and the header-id check stops a session that merely took a child's name
from supplying a result. Under the cloud backend the id check is also what
stops a bucket object at the child's name, put there by a different
session, from being collected. The collection that `session cleanup`
performs runs with the cleaning user's own rights on the parent; it doesn't
bypass the lock or the migrated-parent refusal. Names built by the free-name
search go through the existing session-name validation. No secret or
external input enters the new events beyond a task name, which the
scheduler already validates.

## Consequences

### Positive

- A parent's result for a child no longer depends on the parent being
  writable at the moment the child finishes.
- A lookalike session can't take a slot or be read as a child.
- Rewind loses its rename path and its cloud rollback; a rewind is one log
  append.
- An advance does O(open children) reads instead of listing the store, and
  on the cloud backend stops depending on placeholder listings.
- The parent's list is one thing a later change to replace a session with
  running children can move: it re-points registrations instead of
  searching for children by name.

### Negative

- `session cleanup` writes the parent's log in one case.
- A name on a post-rewind or collided child can differ from
  `<parent>.<task>`; callers that build the name themselves break.
- A parent running an older koto that is paired with a newer child koto
  has a window where a removed child's result isn't visible to it.
- The retention walk and `session hierarchy` still follow header links
  (koto#705 stays open). Where they and the list disagree, the list is
  right for collection and the links are right for retention; this design
  doesn't reconcile them.

### Mitigations

- The gate reports `child_missing`, `result_lost` and `unreadable`
  explicitly, so a lost child is a visible fault rather than a pending one.
- The `ChildCompleted` reader stays, so mixed-version batches still
  collect.
- The workspace search for hand-built names is the first step of the
  implementation, before any of the name behaviour changes.

## Left open

- **Child created under the parent's bucket prefix** (the other half of
  koto#702). Decided out of scope: collection no longer depends on it.
  What decides it: whether a feature that enumerates a prefix (a listing
  from a host with no local copies) needs a family on one prefix.
- **A per-advance read cap.** Decided not to add; a measured bucket read
  cost on a large batch decides it.
- **Removing the `ChildCompleted` reader for legacy writers.** Waits on a
  floor for koto versions (koto#669).
- **Overlap with other work.** The terminal tick (`finish_terminal_tick`),
  `session cleanup` and the sweep are shared with other open work in koto,
  including the pending-scope feature that owns koto#889 and work on the
  authority and test-stability lanes. This design touches none of their
  issues or pull requests; whoever lands second rebases on the terminal
  tick change.
