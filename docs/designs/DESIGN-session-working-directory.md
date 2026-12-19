---
schema: design/v1
status: Planned
problem: |
  A session's working directory is meant to be a place commands run, but koto
  treats a change of it as a move of the session. `koto session rebind` bumps
  an epoch, retires the old directory, and from then on refuses writes from
  the old directory, including the rebind that would move the session back.
  For a session created before koto recorded its bucket prefix, the move also
  changes where the session lives in the bucket. A host that opens the session
  by name from the new directory is told `session_unlocated`. And once a
  session's recorded `PATH` loses an entry (koto#971), the only remedy koto
  names is to start a new session, because the command that used to re-record
  the environment (`rebind --whole`) is gone.
decision: |
  Replace `koto session rebind`, kept as a deprecated alias, with two options
  on the existing `koto session update`: `--execution-dir DIR` sets the working
  directory and `--refresh-environment` re-records the command environment.
  Neither changes
  identity, name or stored location. A session's bucket prefix is recorded at
  creation, and any session that lacks one has it recorded the first time it
  is updated, so no move ever changes it. The rebind fence (epoch, retired
  anchors, `session_rebound`) and the context carry are removed. A directory
  change writes a pointer under the new directory's prefix naming the
  session's home, so a second host running from the new directory finds the
  session by name and reads the same log. `--children` carries live children
  along; without it the command names the live children it left.
rationale: |
  The fence exists to stop a second history under the old directory's prefix,
  which only happens when the prefix follows the directory. Recording the
  prefix once removes that cause, so the fence and its refusals have nothing
  left to guard, and stopping a stale driver is the seal's job once replace
  exists, not a directory's. Putting the setting on `session update` reuses a
  verb that already edits session fields, avoids a new top-level name, and
  lets the environment refresh share the same audit event. A pointer in the new
  directory's prefix gives a by-name open without a bucket-wide name lookup,
  which this work leaves to its own owner.
upstream: docs/briefs/BRIEF-session-working-directory.md
---

# DESIGN: A session's working directory is a setting

## Status

Planned

## Context and Problem Statement

A koto session records an execution directory: the directory every tick runs
its gates and actions in. `koto next` refuses to run from outside it. When a
checkout moves, a person or a script runs `koto session rebind NAME --to DIR`.

This design belongs to an effort to make a session self-contained and to
leave exactly one way to hand a run to a new driver (replace). Changing the directory for the same driver has to stay, and has to
be unremarkable: after it the session has the same id, the same name and the
same place in the bucket, nothing is refused, and another host finds it the
way it did before.

Three scenarios test that:

1. Move a running batch child to another worktree and back. The id doesn't
   change, no write is refused, and a listing of the bucket shows the run once.
2. Delete the directory a run was started in, point the run at a new one, and
   continue from the state it was in.
3. On a second host, open the run by name after the move and read the same log.

Evidence labels: **reproduced** means run against koto at commit a94983af
(v0.57.0 line) with a throwaway `HOME` and the in-process S3-compatible test
endpoint (`tests/support/fake_s3.rs`), never the real bucket or koto home.
**Read** means seen in code. **Inferred** means concluded from those.

### What happens today

*Reproduced.* A session created under the cloud backend keeps its bucket copy
under the prefix of the directory it was created in. Moving it with `rebind`
leaves the bucket's keys where they were: a listing after the move showed the
same key counts under the original prefix and nothing under the new directory's
prefix. So for sessions that record their prefix, "the bucket shows the run
once" already holds.

*Reproduced.* The fence refuses things it shouldn't:

- After a child was rebound from directory A to B, `koto context add` run from
  A exits 3 with `session_rebound`, and so does `koto session rebind NAME --to
  A` run from A. Moving back works only if it is run from B. The rebind that
  would undo the move is itself refused (scenario 1 fails here).

*Reproduced.* Deleting the directory a run is bound to makes `koto next`
answer `execution_anchor_unresolvable`, while `koto status` still answers.
`koto session rebind NAME --to NEW`, run from NEW, succeeded and `koto next`
from NEW then ran the action there. So scenario 2 works for a session that
records its prefix; the work in this design is to keep it working once the
fence goes and to say what happens for the rest.

*Reproduced.* A second host with its own workspace directory gets
`session_unlocated` (`no_local_copy`) from `koto status` and `koto context get`
for a session another host created and moved, and for one never moved. The
message tells it to run from the directory the session was started in.
`koto --workspace <creation directory> status NAME` works, because the prefix
of that literal path is the home. `--workspace <new directory>` answers
`workspace_not_found`, since nothing is stored there. Scenario 3 fails here.

*Read.* The home of a session is its header's `origin.store.prefix` when
present (`CloudBackend::home_prefix`, `src/session/cloud.rs`). A header without
one (a session older than koto#465) derives the home from the execution
directory, and from the sync stamp when the two disagree (`locate`). That is why
the move of such a session also moves its home, which is why `handle_rebind`
carries every context key to the new prefix afterwards
(`carry_context_after_rebind`), and why koto#702 saw a child land under a
different prefix than its parent. koto#536 lists gaps in that carry.

*Read.* The fence (`src/session/rebind_fence.rs`, written for koto#477) puts
`origin.anchor_epoch` and `origin.retired_anchors` in the header and checks
them before every write. Its stated reason is that a predecessor still working
from the old directory would push a second history under the old directory's
prefix. That can only happen when the prefix follows the directory. koto#1032
removed `rebind --whole`; `check_whole`, `whole_epoch`, `whole_parts_owed`,
`fence_state` and `pin_moved_home` are left behind with no writer (read).

*Read.* `koto session rebind` takes no lock a running tick holds: a tick takes
`tick.lock` shared for its whole run (`hold_tick_lock`); rebind only refuses
while a `background: true` run is in flight.

*Read, koto#971.* The recorded environment (`command_environment`: `PATH`,
`HOME`, `XDG_CONFIG_HOME`, a pass list) is written at creation or adoption and
never again. Its refusal text used to name `rebind --whole`; since #1032 the
remedy printed by `command_environment_note` is to start a new session. Nothing
refreshes it.

*Read, koto#698.* A rebind of a parent leaves live children bound to the old
directory and says nothing about them.

## Decision Drivers

- No refused write for a change of directory by the same driver; every
  refusal of a different driver belongs to replace, not here.
- Identity, name and stored location are fixed at creation, for every
  session, including those from before the prefix was recorded.
- A second host reaches the run by name from the new directory, without a
  bucket-wide name lookup (out of scope here).
- No compatibility with removed forms; the workspace must run on what is kept.
- Few moving parts: delete the fence rather than make it smarter.
- A recorded environment can be refreshed deliberately, not by accident.

## Considered Options

### Decision 1: the command

**A. Keep `koto session rebind --to DIR`.** Rejected. The name says the session
is bound to a place, and its records (epoch, retired anchors) are what makes
a change feel like a move. Its output and event keep carrying that model.

**B. `koto session update NAME --execution-dir DIR` (chosen).** `session update`
already edits a session's fields (`--intent`) by appending an event. The
flag mirrors `koto init --execution-dir`, so the same word names the setting at
creation and later. `--refresh-environment` lives beside it for the same reason.

**C. A new `koto session set`.** Rejected: a second verb that does what
`update` does.

### Decision 2: where a session lives in the bucket

**A. Derive from the directory, as legacy sessions do.** Rejected: it is the
cause of the move of the home, the carry, koto#702 and koto#536.

**B. Record at creation (already so) and record on first update for the rest
(chosen).** `session update` on a session whose header has no
`origin.store.prefix` first computes its present home with the existing rule
(`home_prefix`, before the change is applied), writes it into the header, and
only then applies the change. Sessions never updated keep the old derivation
until they are, and the derivation code stays for them. A later cleanup can
delete it once no host holds one (koto's `old-forms` record can show use).

**C. A migration command that backfills every session.** Rejected: it needs
every session reachable from one host, which isn't so for a bucket shared by
hosts; the first-update backfill reaches each session from a host that holds it.

### Decision 3: the fence

**A. Keep it, loosen it so a move back isn't refused.** Rejected: with the
prefix recorded, a write from any directory goes to the same home, so there is
no second history to prevent. A fence that guards nothing but still refuses is
the defect.

**B. Remove the epoch, the retired list and `session_rebound` (chosen).** A
command that read the header before an update and writes after it writes to the
same log and the same home; the log's own append protections (version records,
append lock, conditional puts) decide a real conflict. The leftover whole-move
code goes with it (`check_whole`, `fence_state`, `whole_epoch`,
`whole_parts_owed`, `pin_moved_home`).

What replaces the fence's protection against a stale *driver*? Nothing in this
design, on purpose. A different driver takes a run over by replace, whose seal
refuses the old one. Until replace exists, no verb hands a run to another
driver without `init --supersede`, which already seals.

An update waits for a running tick the way `koto next` waits for another
(inferred: it needs the tick lock taken exclusively with the same bound; the
implementation confirms the primitive exists, since #1032 removed the
exclusive form). Without it a tick that began in the old directory would
finish its commands there after the setting changed, which is harmless to
identity but surprising.

### Decision 4: finding the run from the new directory

**A. Name lookup across the bucket.** Out of scope; another effort owns it.

**B. Only the creation directory's prefix finds it.** What exists. Fails
scenario 3.

**C. A pointer under the new directory's prefix (chosen).** When an update
sets a directory whose prefix differs from the session's home, it writes an
empty-bodied record at `<newPrefix>/<name>/koto/home` holding the home prefix
and the session id. The existing own-prefix probe (`located_probe`) already
lists `<callerPrefix>/<name>/`; finding that record, it takes the named home,
confirms the copy there carries the same session id (as `locate` already does
for fallback candidates), and serves the read from it. Because the record
carries the id, a same-named but different session in the new directory's
prefix is not mistaken for it: if the id differs, the command refuses as it
does today.

`--workspace <new directory>` follows the same record. A second host in the
creation directory's prefix needs nothing. A third directory still gets
`session_unlocated`, as today.

Writes through a pointer: a host that opened the run this way may write to it
(it is the same session, same home), since writes already go to the home
whatever directory they run from.

Cost: one PUT per directory change, one extra object under the new prefix,
removed by `session cleanup` of the session (it lists the pointer under every
prefix named in the session's own record, so the update also appends the new
prefix to a list in the header, `origin.pointers`).

### Decision 5: the environment

**A. Leave it fixed.** Rejected: koto#971 shows one removed `PATH` entry
costs a session.

**B. `--refresh-environment` re-records from the invoking process (chosen).**
It runs the same recording as `koto init` (`record_from`: normalized `PATH`,
`HOME`, `XDG_CONFIG_HOME`, credential check, refused names) and appends an
`environment_refreshed` event listing the names that changed, never the
values other than dropped `PATH` entries, as `environment_adopted` does.
It refuses a legacy session (`--legacy-environment`: nothing is fixed) and
leaves the `pass` list alone. The session's commands keep the fixed-environment
guarantee: the values only change when a person or driver asks, in the
directory and shell they choose; a caller who can run this can already run
`koto next` and so the template's commands.

**C. Drop absent entries from `PATH` at each tick automatically.** Rejected:
it makes the record silently mutable, which is what the fixed environment
design exists to prevent. It also can't cover `HOME` changes. It can be added
as a separate decision if wanted.

The two options are independent: a directory change alone doesn't touch the
environment, and a refresh alone doesn't touch the directory. Together in one
call they apply as two events in one write.

### Decision 6: children (koto#698)

**A. Leave children alone and say nothing.** Today's behaviour; rejected.

**B. Name them, and offer `--children` (chosen).** Without the flag the output
lists live (non-terminal) children whose directory differs from the new one
(`left`). With `--children` each is updated the same way, each with its own
event, no cascade for terminal children. Children are found from the
hierarchy read; once a parent's list of children by id exists
(`docs/designs/current/DESIGN-parent-child-list.md`, koto#1034), that list is the source and the name-prefix walk goes.

## Decision Outcome

`koto session update NAME [--intent S] [--execution-dir DIR]
[--refresh-environment] [--children]`, at least one change required.

`koto session rebind NAME [--to DIR]` stays as a deprecated alias of `session
update NAME --execution-dir DIR` and is removed in a later release. It was first
removed outright; released callers turned out to run it, so it came back before
any release went out without it. It runs the update's own code, so it has the
same checks and writes, with none of the fence, epochs or context carry. What
its callers read stays as it was: `DIR` defaulting to the current directory, the
stdout object (`name`, `rebound`, `from`, `to`), the exit codes, its place in the
help, and the event. It logs `execution_anchor_rebound {from, to}` rather than
`execution_dir_changed`, one event per change, because callers find a session's
directory by the latest `execution_anchor_rebound` and would otherwise keep
using an earlier one. Readers take either event as the same change. Each run
prints a deprecation line on stderr and is recorded by `koto old-forms`, which
shows when nothing runs it any more.

The header drops the epoch and the retired list from new writes (older headers
carrying them still parse: no field denies unknown fields) and records
`origin.store.prefix` for every updated session. A directory change on the cloud backend writes the pointer.
The context carry (`carry_context_after_rebind`, koto#524's machinery) is
deleted since no home moves.

How the three scenarios are met:

| Scenario | How |
|---|---|
| Move a batch child away and back | Two updates; the first records the prefix if missing, neither moves a key, neither refuses; the bucket listing is unchanged. Test: parent plus child on the fake S3 endpoint, update child to B and back to A, then write from each directory; assert same session id in the header, no `session_rebound`, exit 0 everywhere, and the key set under the bucket's prefixes equal before and after (the run appears under one prefix). |
| Delete the creation directory, point at a new one | `update --execution-dir NEW` run from any directory, including one where the session's old directory is gone (no check that the old one exists); next tick runs in NEW. Test: remove the directory, update from NEW and from a third directory, `next` from NEW, assert marker file in NEW, same state. Also with a session whose header had its prefix stripped (the existing `drop_recorded_prefix` helper), asserting the prefix is recorded by the update and the bucket keys don't move. |
| Second host opens by name | The update writes the pointer under the new directory's prefix; a host running from that prefix reads the home through it. Test: two hosts on one fake bucket, an update on host 1 to directory D, then `status` and `context get` on host 2 from a directory with D's prefix (the multi-host tests already arrange same-path workspaces); and a same-named different session under D's prefix, which must still refuse. |

*Open questions settled here:* the name is `session update --execution-dir`
(Decision 1); the environment is refreshed by `--refresh-environment` on the
same verb (Decision 5), which closes the need in koto#971.

## Solution Architecture

- `src/cli/mod.rs`: `SessionCommand::Update` gains the flags; `Rebind` becomes
  an alias that calls the same handler; `rebind_guard` goes with it (it existed only for the unrecorded
  prefix, which is now recorded first).
- `src/cli/session.rs`: `handle_update` becomes the one writer: validate the
  directory (exists, is a directory, canonical), refuse during a background
  run as today, record the prefix if missing, append `execution_dir_changed`
  (new wire name; readers keep `execution_anchor_rebound` for old logs) and
  rewrite the header through the backend (a local rewrite alone is undone by
  the next pull, koto#310), then write the pointer, then children.
- `src/session/rebind_fence.rs`, `fence_state.rs`: deleted; the call sites in
  the cloud and local backends and in `next` (the `whole_epoch` branch) go.
- `src/session/cloud.rs`: `carry_context_after_rebind` and `pin_moved_home`
  deleted; `home_of_header`'s anchor derivation stays for headers that haven't
  been updated; `located_probe` learns the pointer.
- Events: `execution_dir_changed { from, to }`, `environment_refreshed {
  changed }`. `koto-session-reader` and the session-feed document list both.
- Header: `origin.anchor` stays as the creation directory (the identity check
  of `--attach-live` compares the invoking directory with `execution_dir`, so
  after an update an attach from the new directory is accepted, as after a
  rebind today).

## Implementation Approach

1. Record the prefix on update; delete the fence and the carry; behaviour of
   tests for rebind rewritten to update. One PR.
2. `--refresh-environment` with its event, and the corrected remedy text in
   `command_environment_note`. One PR.
3. The pointer and its read, the tests of scenario 3. One PR.
4. `--children` and the `left` list. One PR (shares code with the child list in
   `docs/designs/current/DESIGN-parent-child-list.md`; order after it if it lands first).

Each is a behaviour change in koto's engine paths; none changes a template.

## Security Considerations

The pointer is read from the bucket, so it is untrusted: its prefix is checked
with `is_workspace_prefix` before any key is built, and the copy it names is
served only when its `session_id` equals the one in the pointer and, if the
host has a local copy, the local header's. A forged pointer can therefore
point only at a copy that carries the right id. It can make a host read a
copy of the session another writer put there; the same holds for the bucket's
own copy today, and write integrity (conditional puts, version records)
applies unchanged.
`--refresh-environment` records what the invoking process has, through the
existing credential and refused-name filters; it never records a value of a
variable that looks like a credential. It writes no value to the event.
The fence's removal opens no new write path: any host that can write a
session's home could before.

## Consequences

Positive: a directory change is a field update; the refusal that defeated
the move-back is gone; the epoch, retired list and carry (about the largest
part of `rebind_fence.rs`, `fence_state.rs`, and the carry in `cloud.rs`)
are deleted; koto#698 and #971 are answered, koto#702 can't recur for updated
sessions, and #536's gaps in the carry disappear (its first and fourth gaps
concern other code and stay open).

Negative: a stale process in an old directory is no longer refused by the
directory (replace's seal covers it); `koto session rebind` callers (docs,
`execution_anchor_*` error messages, skills) must change to the new verb before
the alias goes, and until then a log can hold two event types for one kind of
change; sessions never updated keep the old derivation code alive; the pointer
adds one object per move.

Mitigations: the error messages that name `rebind` are rewritten in the same
PR; `koto old-forms` records each run of the alias.

Overlap noted: the parent's child list (`docs/designs/current/DESIGN-parent-child-list.md`, koto#702, #705) and the
authority lane's pending work touch `init_child` and `session cleanup`; the
pointer's removal on cleanup belongs with whoever changes cleanup first.
Nothing here edits koto#889's scope.

## What was reproduced and what wasn't

Reproduced: the fence refusals including the refused move-back; the
unchanged bucket after a move for a session with a recorded prefix; scenario 2
for such a session; `session_unlocated` on a second host and the `--workspace`
results. Verified by reading only: legacy header handling, tick lock use by
rebind, the fate of whole-move leftovers. Inferred, and since found wrong: that
nothing released still ran `rebind` (see the alias in Decision Outcome).
Inferred: that an exclusive tick lock can be taken for update
(the exclusive form was removed in #1032 and must be restored in a narrow
form); that the first-update backfill reaches legacy sessions in practice. The
legacy case (stripped prefix) and the pointer were not run, since the pointer
doesn't exist yet.
