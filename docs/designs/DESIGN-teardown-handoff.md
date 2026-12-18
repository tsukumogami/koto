---
schema: design/v1
status: Draft
problem: |
  When a session is removed, its open questions and needs go with it or are
  left stranded. koto's removal check releases an unfinished run whatever it
  holds once its harness sessions have ended, and nothing hands the
  session's decision records to the session that dispatched it. The parent
  can't find what a removed child decided, or what it was still waiting on.
---

# DESIGN: Teardown hands a child's decisions to its parent

## Status

Draft

## Context and Problem Statement

A coordinator dispatches workers. Each worker records its decisions in its
own koto session: questions raised, settled, withdrawn, answered, mooted or
carried, and needs raised or met. When the worker's instance is removed,
`koto session needed` decides whether the removal goes ahead. Today it
releases an unfinished run with `--owner-ended`, whatever questions the run
still holds, and the run's store goes with the instance. Two things are lost:

- **Open items.** A dead worker's open question or need is removed, or it
  stays in a store no one reads. Nothing tells the coordinator it existed.
- **The record.** What the worker decided, and why, is gone with its store.
  A coordinator reviewing the work later can't read it.

The fix has four parts:

1. **A copy at record time.** When a session writes a decision record, koto
   writes a standalone copy into its parent's reserved area. The copy holds
   the record, the escalation packets, the child's own entries aimed at it,
   a header snapshot and the cited events, so it reads with the child gone.
2. **Import and dismiss.** The session responsible for a child's open item
   either imports it, as a new item of its own linked to the original, or
   dismisses it with a disposition and a reason. Nothing has a default
   disposition.
3. **A removal that waits.** `koto session needed` keeps a path while any
   session under it holds an open item, or owes a copy, with or without
   `--owner-ended`. Its kept line names the responsible session. The check
   stays read-only; a separate ensure command writes owed copies first.
4. **One exception to one-writer.** The decision-record design says nothing
   writes into another session. This adds one stated exception: koto,
   create-only, copy bundles only, into the reserved area only.

The niwa side, running the ensure command before the check in the removal
hook, is a dependency this design names but doesn't specify.

## Decision Drivers

- **Nothing dropped by default.** An open item leaves a session only by an
  import or a dismissal that someone recorded.
- **The parent is responsible.** The session that dispatched the child (or
  the nearest reachable one above it) handles its items, not a person.
- **Readable after the child is gone.** A copy needs nothing from the
  child's store.
- **The removal check stays read-only.** Two tests hash the store around
  it, and its contract is that it writes nothing.
- **Workers run in other workspace prefixes.** Each niwa-dispatched worker
  runs in its own instance, so its prefix differs from its coordinator's.
- **koto's checks are consistency checks.** Anyone with the bucket
  credentials can write any prefix; per-prefix permissions are the
  boundary.
- **No bulk rewrite of history.** Existing records aren't backfilled across
  the fleet.
- **No reachable session means kept, not handed to a person.** A session
  with no reachable parent, a top-level coordinator included, is kept like
  any other state that isn't safe to delete; a person's `--force` removes
  it.

## Considered Options

### Decision 1: How a child's copy is stored, written and accepted

Delegated to /decision.

Every decision record a child writes must also land, as a copy that stands alone, in its parent's
reserved area, usually in another workspace prefix of the same bucket. Some of this the
requirements already fix: the copy is create-only, a bundle over 64 KiB refuses the record, an
owed copy blocks further records, and the reader accepts a copy only when the receiving session's
own children pointer `ctx/koto/dispatched/<C-prefix>/<C>` exists and its `holder_session_id`
matches the copy's. What's left is the key layout, what the bundle holds, when it's written
relative to the record, and how the reader runs the membership check.

koto already has the pieces. The children pointer is a create-only PUT (`fleet_create_checked`:
the conditional-put probe, then `If-None-Match: *`, with a 412 read as already present). It's
written directly, outside the context store, so no manifest lists it and no push deletes it. A
failed write leaves an owed mark under `<koto root>/fleet/owed/`, which `fleet::ensure` repairs.
A decision record is written under the session's manifest lock (`store::write_area`): bucket
object first, then the local create-rename. Under the cloud backend that means the record itself
fails when the bucket is unreachable. Nothing in S3 or the local publish path writes two objects
atomically. Pointers are written only by anchors, and a held workflow sits at its anchor's
position (`route::position_of`), so the pointer the check reads belongs to the position anchor,
not always to the session that decided.

Key assumptions:
- "A reserved area is full" is counted per child subarea. One copy is written per record, so a
  direct child's subarea can't outgrow the child's own 100,000-record cap, which its allocator
  already enforces. Only carried and successor areas are counted when they're carried. If this is
  wrong, the writer has to list the parent's whole reserved area before each record.
- Under the local backend, a companion change writes the same children pointer into the parent's
  local `ctx/` when the dispatcher record is written. Today `write_pointer` returns
  `PointerWrite::NoBucket` there, so the membership rule would mark every local copy unlinked. If
  this is wrong, the local backend needs another membership source.

#### Chosen: Write-ahead spool with a pointer-shaped layout

*Layout.* A copy is one object at
`<P-prefix>/<P>/ctx/koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>`. P is the receiving
session. `<C-prefix>/<C>` is the child's position: the anchor whose children pointer sits under P,
or the deciding session itself when it's an anchor or an unheld workflow. Its segments are exactly
the pointer key's, so the membership check builds the pointer key from the copy key's own checked
parts. `<D-session-id>` is the deciding session's id (a workflow under the anchor, or the anchor),
and `<record-id>` is the child's decision id, which is unique across both of its areas. Like the
pointer, the object is written directly and never through a context store, so no manifest lists it
and no push deletes it. Under the local backend it goes into P's local `ctx/` through the decision
writer's create-rename primitive (`publish_create_only`). `koto/children/` joins
`is_write_once_key`, so `check_decision_key` refuses every context-store write or removal there,
whoever the writer is.

Carried areas and a successor's copy of its predecessor stay flat, so no key outgrows the bucket's
1024-byte limit at any depth. Each carried entry sits at
`<G>/ctx/koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D-session-id>/<record-id>`, and
successor copies sit under the predecessor's name in the same shape. A carried entry is an
envelope: the original bundle bytes unchanged, the `via` chain of sessions it passed through, and
the children pointer body it was accepted under at each level. The envelope is capped at 64 KiB
plus 8 KiB.

*Bundle.* The bundle is one JSON object. `v` is the format version; `koto_version` and
`written_at` follow. `position` holds the prefix, name and session id of the pointer's holder.
`decider` holds the prefix, name, session id, template, template hash, and the owner chain as
`{prefix,name,session_id}` entries. `record` holds the area key, the id and the body as the exact
stored bytes. `packets` holds the `koto/packets/` content of each escalation the record made.
`aimed` holds the child's own entries aimed at the record as they stand at write time. `events`
holds the events its evidence cites, inlined, including the alternatives. Entries aimed at the
record later arrive as copies of their own records, which is what closes an item. The 64 KiB cap
covers the whole serialized object.

*Timing.* All of this happens in one command, inside `write_area`'s critical section:

1. Repair, list, check the area cap, allocate the id, build the body and check the 16 KiB cap.
2. Resolve the receiving session through the route (the parent, or the responsible session when
   the parent isn't reachable), build the bundle and check the 64 KiB cap. A body or bundle over
   its cap refuses the record with an error naming the cap, before anything is written.
3. Spool the exact bundle bytes, with the target key, as the owed mark at
   `<koto root>/fleet/owed-copies/<D>/<record-id>`, then sync it. `<D>` is the deciding
   session's id, the same value as `<D-session-id>` in the copy key.
4. Run the commit step (the event append) as today.
5. Publish the record with `publish_both`.

The spool comes before the event append, so every committed event, and so every record that
repair can republish from one, already has its spool. A spool whose event never landed is
discarded on retry, since its record doesn't exist.

After the lock is released, koto puts the spooled bytes create-only. A 412 whose stored bytes
equal the spool counts as written, as `put_decision_object` does for records. A 412 whose stored
bytes differ means something else holds the key. The writer then puts the same bytes at
`<record-id>~<first 16 hex of the bundle's sha256>`, also create-only, and counts that as written.
The reader accepts a suffixed copy only when the suffix matches its bytes. When a plain copy and a
suffixed one both pass the membership check and differ, it shows both as conflicting and counts the
item as open. A squatted key never leaves the copy owed. Then it removes the spool.

A retry, whether in the child's next command, in the record writer before a new record, or in the
ensure step, takes the same lock and runs repair first, so a record that an embedded event will
republish isn't lost. It then checks that the record exists with the bytes the spool names. If it
does, the spooled bytes go out. If it doesn't, the write never committed and the spool is
discarded. A spool naming a receiving session that has since stopped being reachable is re-aimed
at the responsible session with the same bytes. Before writing a record that needs a copy, the
writer tries any spool the session holds, with a bounded wait (the pointer's 3 s probe per
object). If one is still owed, it refuses with an owed error naming the key. `koto session needed`
treats a non-empty `fleet/owed-copies/<D>/` as owed: one directory read per session, no write. A
session with no receiving session (no recorded dispatcher, no holder) spools nothing and writes no
copy.

*Acceptance.* The reader lists `ctx/koto/children/` under the receiving session, from the bucket
and this host's copy as the decision reads already merge them, and groups entries by
`<C-prefix>/<C>`. For each group it validates the segments with `is_workspace_prefix` and
`is_session_name` before building any key. It then reads the receiving session's own pointer
`ctx/koto/dispatched/<C-prefix>/<C>` once, with `fleet_get_within` at `MAX_POINTER_BYTES`, and
parses it with `parse_pointer_body`.

A copy is accepted when four things hold: the pointer exists; its `holder_session_id` equals the
bundle's `position.session_id`; the bundle's position, decider session id and record id match the
key path it was read from; and the bundle parses within its cap. A copy whose pointer is absent or
names another holder is unlinked. It's listed in the reader's unlinked group, never counted as an
item and never deleted. A copy whose pointer couldn't be read is reported as unread, never as
empty, matching the fleet walk's `unread` handling. A copy whose key and bundle disagree is
unreadable, mirroring `read.rs`'s integrity checks. Carried entries are accepted when the outer
group passes against the receiving session's pointer for the carried session, and each inner level
is vouched for by the pointer body the envelope carries. A family member reading an earlier
anchor's area checks it against that earlier anchor's own pointers. A person's answer read from
any copy shows as attested at most, never verified.

Nothing can write the record and its copy atomically, so the real question is which crash window
to leave and how it shows. Spooling first leaves no silent window. A process that dies after the
record and before the copy leaves a spool, so the copy is still owed: the next record is refused,
`koto session needed` keeps the path, and the ensure step writes it. That holds the requirement
that no record exists without its copy, or at least without a recorded debt to write one. The
spool holds the exact bytes, so a retry writes what passed the size check and what record time
saw, a retried copy is written once in total, and "a second write leaves the first
byte-identical" is trivially true. koto already uses this ordering: an anchor open writes its owed
mark before it creates the anchor and discards an orphan mark once the anchor is plainly absent.

Building the key from the pointer's own segments makes membership one pointer GET per child. The
accepted costs are a local spool write per record and a route resolution inside the lock; the put
stays outside it, so a slow cross-prefix put doesn't stretch the 6 s lock budget.

#### Alternatives Considered

**Record then copy, owed mark on failure only**: the children-pointer pattern verbatim, with a
retry rebuilding the bundle from the child's store. Rejected because a crash between the record and
the put leaves no mark: the next record goes ahead, `koto session needed` sees nothing owed, and
only an ensure run that lists the parent's area finds the gap. A rebuilt bundle can also differ
from the one that passed the size check.

**Copy first, then record**: the ordering `put_decision_object` uses for the aimed index. Rejected
because a record write that fails after the copy leaves a copy of a record that never existed,
which the parent can't tell apart once the child is gone. The allocator then reuses that id for a
different body, which collides with the copy under create-only. The aimed pointer gets away with
this ordering only because it's a hint that readers re-check against the holder's own area.

**Layout keyed by child session id only** (`koto/children/<child-sid>/<record-id>`): rejected
because the membership check needs the pointer's prefix and name, which would then live only
inside each bundle. That costs a bundle GET per copy before any pointer read, and the child-name
filter would read every bundle.

**Atomic record and copy**: rejected because no atomic multi-object write exists in the bucket or
in the local create-rename path, and a single object in the parent would leave the child with no
record of its own.

### Decision 2: How import and dismiss work

Delegated to /decision.

A child's open question or need has to leave it by an act someone recorded: the responsible
session either takes it on as its own item or dismisses it with a disposition and a reason. Both
acts write only in the session running them, so everything has to be built from what koto already
does inside one session: create-only writes under the session's manifest lock, lifecycle entries
aimed at a question in the writer's own `koto/aimed/<raiser's session id>/`, and a read rule
(`lifecycle_rule`, `resolve`) that judges every entry the same way wherever it's read.

Four facts in the code shape the answer. `koto decisions moot` is written first and judged on
read; a moot from a writer the rule doesn't allow is stored and read as an anomaly, so moot can't
refuse anything for responsibility or liveness. The read rule finds the raiser's place through the
live store, so with the child gone a non-raiser's moot would read as an anomaly unless it can be
judged from the copy. Ids are serialized by one session's lock and never across sessions, so a race
between two sessions can only be settled on read. And `resolve` lets a verified person answer
replace any session's closing whatever its time, which would undo an import. Two names are taken:
`adopt` (`koto session link --adopted-by`) and `import` (`koto session import`, and the
decision-record design's reserved `koto decisions import <session> <file>`).

Key assumptions:
- The copy carries the child's header snapshot with its owner chain and the original's history, and
  the importer reads it through its reserved area once the child is gone. If wrong, an import of a
  gone child's item has no history to freeze and no chain to judge the moot against.
- One responsible-session resolver (Decision 3) is shared by the kept line, the pending list and
  these commands. If wrong, the commands could name a different session than the kept line does.
- Two sessions each judging themselves responsible for one item at the same moment is rare: it
  needs a reachability change that two hosts see differently. If wrong, the loser's cleanup write
  becomes routine rather than exceptional.

#### Chosen: Two dedicated verbs, refused at write time, closing the original finally

What the requirements call import is the koto verb `inherit`, since `import` is taken. Both
commands take the question by identity, `<raiser's session id>/<decision id>`, the form
`koto decisions history` already takes, because the child's name may be gone or reused:

```
koto decisions inherit <identity> --in <session> [--owner-ended]
koto decisions dismiss <identity> --in <session> \
    --disposition <obsolete|duplicate|answered_elsewhere|invalid> --reason <text> [--owner-ended]
```

The original is read from the child's store while it exists, and from the copy in the recorder's
reserved area once it's gone (only a copy that passes the membership check). Both act on questions
and needs alike, since a need is a typed `escalate`.

*What inherit writes.* Under the recorder's manifest lock, two create-only bodies with consecutive
ids. First the new item: an `escalate` in the recorder's own `koto/decisions/`, so it gets its own
identity and the recorder is its raiser. Its subject copies the original's question, text, label,
need kind and options, and its recipient is the original's current addressee. When that addressee
is the child or anything under its path, the new item waits on the recorder itself, which as raiser
can settle or withdraw it with the existing verbs. It adds `adopted_from: <original identity>` and
`adopted_history: sha256:<hex>`, naming a write-once key `koto/adopted/<new id>` that holds the
original's history as `koto decisions history` printed it at that moment, capped at 64 KiB. Nothing
updates it afterwards. The original's question content is written into the recorder's
`koto/packets/<new id>` byte for byte, so a person is shown the same thing. The new item goes
through a raise's checks (the person limit, the person boundary); the original's attempt, carried
in the frozen history, stands as its tied attempt. Second, a `moot` aimed at the original with
`superseded_by: <new identity>`, `disposition: inherited`, a koto-written reason ("inherited into
<session> as <identity>"), and two audit fields: `responsible` (the session the check judged
responsible) and `released` (`terminal`, `cancelled`, `anchor-closed`, `owner-ended` or `gone`).

*What dismiss writes.* One `moot` aimed at the original with `disposition` and `reason` (both
required; a value outside the four is refused), plus `responsible` and `released`. The moot subject
shape gains optional `disposition`, `responsible` and `released`; the escalate shape gains optional
`adopted_from` and `adopted_history`. Only `inherit` writes `inherited`; `dismiss` refuses it.

*Order of checks.* Each command runs these in order, all before writing:

1. **Same act already done.** In the recorder's own store: for inherit, an item whose
   `adopted_from` is this identity; for dismiss, its own moot of the original with a disposition.
   When the earlier act matches (any inherit; a dismissal with the same disposition and reason), it
   prints the earlier result, the same JSON with the same ids, writes nothing and exits 0. An
   inherit whose item exists but whose moot doesn't (a run stopped between the two writes) writes
   only the moot and prints what the first run would have. This comes first so a repeat succeeds
   even if responsibility or liveness has changed since.
2. **Closed some other way.** When the original's in-effect entry is another act (a different
   dismissal, an inherit or dismissal by another session, an answer or settle), it refuses, naming
   the entry and its disposition or kind. A dismissal of an inherited item names the inherit and the
   new identity.
3. **Responsible session.** The shared resolver names the responsible session for the original's
   raiser. Unless the recorder is it or stands for it (a confirmed successor), the command refuses,
   naming it, or `no reachable session`.
4. **Not still deciding.** It reads the raiser and the newest member of its run. The act is allowed
   when that run is terminal or cancelled, when its anchor is closed, when `--owner-ended` is
   passed, or when the raiser is gone from this store and the bucket. It's refused when the raiser
   can't be read (a store or bucket error), as the removal check treats an unreadable session as
   keep, and otherwise refused with the raiser's state and a hint to pass `--owner-ended` once every
   harness session has ended. The signal is a flag, never read from the environment, as koto takes
   its other inputs.

*Judged on read.* Responsibility and liveness are write-time facts: reachability changes, and
whether the owner-ended signal was given can't be read back. So the read rule stays moot's: the
moot counts when its `written_by` stands at or above the raiser's place on its dispatcher chain.
When the raiser is gone, that chain is read from the copy's owner-chain snapshot instead of the live
tree, so the entry doesn't turn into an anomaly when the child is removed. The responsible session
is always on that chain, so the read rule never rejects what the write check let through.

*Races.* Two runs in one session serialize on its lock, and the second hits check 1 or 2. Two
sessions can't lock each other, so the read decides: `resolve` already takes the earliest counted
closing by time, session name and id, and the first written wins. After writing, each command
re-judges the original from the same bounded reads. A loser that dismissed exits with check 2's
refusal and leaves an inert moot. A loser that inherited also withdraws its own new item (it's the
raiser, so the existing withdrawal applies) with a reason naming the winner, then exits with the
refusal. Only one open item ever carries the original's `adopted_from`. An answer written before the
inherit but only now visible through the bucket wins the same way.

*Late answers.* An inherit or dismissal in effect closes the original finally. `resolve` changes in
one place: a closing entry ordered after an in-effect inherit or dismissal, a verified person
answer included, isn't counted, and the history prints it with `late: true` and, for an inherit,
`successor: <new identity>` (for a dismissal, the disposition). For an inherited original, `answer`
doesn't refuse an answer that would have counted had the question been open: it records it and
prints `late` with the successor. A dismissed original keeps today's write refusals. A late answer
is never copied into the new item, and the new item's stored history doesn't change; it stays open
until its new raiser closes it.

Moot can't carry write-time refusals, so two new verbs add them without changing `moot` for its
existing callers, and they reuse the moot kind, so every reader already knows how they close a
question. Identity is the only address that resolves once the child is gone. Responsibility is
checked only at write time because reachability then can't be reconstructed later, and the wider
read rule is safe because the responsible session is always on the chain. Making an inherit final
over a later answer keeps the original and the new item agreeing on where the question lives.

#### Alternatives Considered

**Extend `koto decisions moot` with `--import` and `--disposition`**: one verb for every closing of
this kind. Rejected because moot's contract is to write and judge on read, so adding write-time
refusals changes an existing verb for every caller, and moot addresses the question by the raiser's
session name, which can't resolve once the child is gone.

**A per-child teardown verb under `koto session`**: one command imports or dismisses a child's
items in bulk. Rejected because each act has to be per item and repeatable on its own, and a bulk
verb mixes session lifecycle with the decision record. A teardown can loop over the per-item verbs.

**Authority judged only on read**: the same verbs with no write-time checks, the read rule deciding
what counts. Rejected because responsibility depends on reachability, which changes and can't be
recomputed after the fact, the owner-ended signal leaves no trace to read, and the refusal has to
name the responsible session when the command runs.

**Keep today's precedence for late answers**: a verified person answer after an inherit replaces its
moot as the original's in-effect entry. Rejected because the original would then read answered
while the new item stays open, two records disagreeing on where the question lives, and a repeated
inherit could no longer print the earlier result.

### Decision 3: How the removal check and the ensure command work together

Delegated to /decision.

Today `koto session needed` (`src/session/needed.rs`) asks one thing: is a session anchored under
the path still running? It skips terminal and cancelled sessions and every session that isn't an
ordinary workflow, without reading anything else, and with `--owner-ended` it releases a readable
running session. It never looks at questions, needs or copies. This feature adds a second reason to
keep a path, open items and owed copies, with a line that names the responsible session. The check
must stay read-only (the store-hash tests in `tests/session_needed_test.rs`). A separate ensure
command, which the workspace's removal hook runs first, does every write the handoff needs.

Two facts from the code shape the answer. `route::live_owner` already skips ended dispatchers and
follows their successors, and it reads the current dispatcher record, corrections and adoption
included. But it stops at a gone session, because the gone session's own dispatcher can't be read.
And an item's closure can sit outside the path: inherit and dismiss write their moots in the
responsible session's own aimed area. So the check has to read a little beyond the path, and it
needs a way past a gone parent.

One case needs a settled answer: a child none of whose chain is reachable. That covers workers
dispatched by hand and top-level managers and directors, any session running without a reachable
parent, as well as a chain torn down whole. The owner has answered it. Such a session is kept, the
same way a session with unpushed worktrees or other state that isn't safe to delete is kept, and
nothing reaches the owner's pending list.

Key assumptions:
- "Reads each session under the path at most once" bounds reads of sessions under the path. The
  check may also read the chain above a child and the responsible session's aimed entries, once
  each per call. If wrong, the check couldn't name a responsible session or see an import, and
  would have to trust a verdict cached by the ensure step.
- A question raised on another host whose named recipient is a session under the path, where that
  session isn't the question's copy target, is caught only through the local path index's new
  `waits` row and the raiser's own kept path. If wrong, an extra copy to a named recipient would be
  needed, which the one-copy-per-record cost bound forbids.
- niwa retries a kept removal on every reap pass, so a redirect the ensure step makes later (after
  an adoption, say) reaches every kept child within one pass.

#### Chosen: A shared read-only resolver, items read inside the check, ensure as the only writer, one place for an unreached child

*One resolver for both commands.* A new read-only function, `responsible_for(child)`, starts where
`live_owner` does: `position_of`, then `owner_above`, the current dispatcher record, the held-by
links and successors of an ended dispatcher. At a gone session it doesn't stop. It goes on from the
next entry of the child's recorded owner chain, which koto keeps in the child's own store and
refreshes at each copy write; it's the same chain the bundle's header snapshot carries. It skips
every session that's gone or whose anchor is closed, honours `MAX_CLIMB` and `MAX_SUCCESSORS`, and
returns either `Reached(place)` or `Unreached { climbed }`. It never writes. Both `needed` and
ensure call it, so the session the line names is always the session ensure redirects to. Adoption
(`session link --adopted-by`) changes the current record, so the next call follows it.

*The keep rule in `koto session needed`.* After the existing enumeration (the path index, or the
exact scan), every session anchored under the path is read for items, whatever its kind and status,
terminal and cancelled included. Each such session is read once:

1. its own decision areas and its run's predecessors, for open questions and needs;
2. its owed-copy marks, `<koto root>/fleet/owed-copies/<session>/<record id>`, one directory
   listing;
3. its reserved area, for open copies it holds as the responsible session and for undecided copies
   whose child is gone. Only copies that pass the children-pointer membership check count.

For item closure the check also reads each distinct responsible session's aimed entries, once per
call, so an inherit or dismissal written there closes the item. The waiting-on clause is answered
from the copies in the reserved areas under the path, since default routing makes the recipient and
the copy target the same session, and from a new `waits` row in the path index. A raise naming a
session recipient writes that row, under the same best-effort `LineageGuard` the `continues` rows
use, and the exact scan is the fallback. `--owner-ended` still releases a running session, but
never an open item or an owed copy.

Verdict order mirrors today's rule that "needed beats undecided". Any open item or owed copy gives
exit 1 with the item line. If nothing does, the existing run reasons give exit 1 with their line.
If nothing keeps and anything the item rule needs couldn't be read, the answer is exit 2. The item
line comes before the run line because it's the reason `--owner-ended` can't lift and it names who
can act. The line is
`needed[ (<n> items)]: session <child> has undecided <question|need> <identity> for <responsible>`.
The first item in name-then-identity order is the one named, and `<n>` counts every open item and
owed copy. `<responsible>` comes from one resolver call for the named item's child, and reads
`no reachable session` when the resolver returns `Unreached`. The count goes ahead of the names, as
`count_note` does today, so truncating at `MAX_LINE_BYTES` (200) cuts names from the end and never
the count. A store read counter, a test-only hook in the store read path that doesn't exist yet,
lets a test assert that each session under the path is read once.

*The ensure command.* `koto session ensure <PATH> [--owner-ended]` enumerates the same sessions as
the check. Children go before the sessions that hold their reserved areas, so a level's copies land
before that level is carried up. It first runs the existing per-process owed-pointer repair
(`fleet::ensure`). Then, for each session:

1. **Owed copies:** each owed spool is retried and cleared on success.
2. **Missing copies:** it lists the target's reserved area for this child once (one LIST, not one
   HEAD per record), compares that with the session's own records, and writes only what's missing.
   This covers records from before the feature, and the session's first-copy time is recorded on
   its first copy.
3. **Redirects:** when `responsible_for` names a session other than the parent (gone or closed), it
   re-copies the open items and owed copies into that session's area under the child's id.
4. **Carry-up:** a session under the path that holds a reserved area has that area copied, entry by
   entry and create-only, into its own responsible session, nested under its id.
5. **Unreached:** a child whose resolver returns `Unreached` goes to one function,
   `on_unreached(child, climbed)`.

Every write is mark first, write, then clear. A run-wide deadline under niwa's 10 s hook budget
stops new writes. Whatever wasn't written by then is already marked owed, so the check that follows
keeps the path, and ensure exits non-zero. A copy the size caps refuse counts as failed. A second
run lists, finds everything present and writes nothing.

*No reachable session.* The child is kept. The check exits 1 with a line ending
`for no reachable session`, and `on_unreached` writes nothing: it only reports the child as
unreached on ensure's stderr. Nothing reaches the owner's pending list, and no marker or listing is
written. The way out is a person's `niwa --force`, which removes the session without inheriting or
dismissing its items. A live session may adopt the child through koto's existing adoption link
(`session link --adopted-by`) and so become its responsible session at the next resolver call,
after which ensure redirects there, but nothing requires it to.

This is the only option that meets every fixed constraint at once. The check writes nothing,
reads each session under the path once, and decides from its own reads, so it's right even when
ensure never ran. One resolver produces both the line and the redirect, so they can't disagree, and
marking before writing makes a cut-off ensure run fail safe. Cost stays bounded: three local reads
per session, one aimed-area listing per responsible session and one climb in the check, and one
LIST plus the missing PUTs per child per level in ensure, well inside 10 s on a store of 50 sessions
and 500 open items. A child with no reachable session is kept by the rule that keeps any other open
item, so it needs no branch of its own.

#### Alternatives Considered

**Fleet walk inside the check**: run the `decisions open --at` style walk from each session under
the path to find every item and every waiter fleet-wide. Rejected because it reads far beyond the
sessions under the path, pays bucket latency per level, and can't promise the 10 s bound or the
read-once count.

**Ensure precomputes a verdict the check trusts**: ensure writes each session's item count and
responsible session, and the check reads only that. Rejected because the verdict goes stale the
moment an inherit or dismissal lands, and the check's answer would depend on ensure having run,
against the rule that the check decides from its own reads.

**Last resort to the owner's pending list**: when no session in the chain is reachable, the child's
items also reach the owner's pending list, and the owner inherits or dismisses them. It needs an
`unreached` marker in the child's own store and a new bucket-wide listing of orphaned items, since
the owner's reads are scoped to a tree position or one host. Rejected by the owner's answer: such a
session is kept like any other session that isn't safe to delete, and nothing reaches the owner's
pending list.

**Keep the child and show the owner a count**: the same marker and scan, returning only the number
of such children. Rejected by the owner's answer for the same reason; the kept line already says
why each one is kept.

### Decision 4: How the reserved area survives retention along a coordinator line

Delegated to /decision.

The reserved area (`ctx/koto/children/`, laid out in Decision 1) is deleted with the session that
holds it: `deletable_keys` in `src/session/cloud.rs` removes everything under a session's home
except the migration marker and the `continued-by` back-references, and the move-aside carries the
rest. The requirements already say the area follows the coordinator's line, that a successor copies
its predecessor's area into its own at start, that late copies for the predecessor go to the
successor, that an orphaned undecided copy keeps its holder, and that nothing is exempt from
deletion. What's left is mechanism.

The code sets four limits. `koto init --continues` only runs with `--supersede`
(`init_supersede::run`): check, fence and the `koto/superseded-by` marker, create plus the
continues relation, carry, ring. Its carry copies manifest keys only and skips reserved keys, so
nothing copies an area today, and a crashed init is only finished by re-running it.
`live_successor` in `src/decisions/route.rs` only fires for a dispatcher that reads as ended (a
closed anchor or a cancelled workflow). A fenced but uncancelled run isn't ended, so today nothing
redirects a copy away from a superseded run, and nothing orders a cross-prefix copy put against the
fence. Retention's keepers (alive, open questions raised, verified answers held) are gated by cheap
`SessionFacts` flags and re-implemented in the judge, `tick_hold`, `sweep_hold` and cleanup's
`orphans`. Cleanup ignores the judge, and `--force` ignores everything but a pin. Finally, the facts
walk stops at `MAX_KOTO_DEPTH` (4) under `ctx/koto/` and records anything deeper as a problem, which
keeps the session forever. The copy layout is already past that depth.

Key assumptions:
- `--continues --supersede`, or whatever replaces those flags, stays the one way a successor run
  starts, and the replacement keeps the same fence-then-create order. If wrong, the start-copy step
  moves with it, but the owed-mark retry on the successor's tick still covers it.
- A child is gone when its state is absent locally and, under the cloud backend, at the prefix the
  copy's position records. If wrong, and gone were read from the holder's local store alone, every
  copy from a child in another prefix would read as orphaned and keep its coordinator.
- The bucket gives read-after-write consistency for a single key (S3 does), so a marker written
  before a listing is seen by any later GET. The writer's re-check depends on that.

#### Chosen: Start-copy at init with an owed mark, a writer re-check for late copies, one shared orphan-copy keeper, carry-up at stop points

*The successor's start-copy.* A new step in `init_supersede::run`, after the fence marker and the
create. It writes an owed mark `<koto root>/fleet/owed-start-copy/<S>` into the successor's own
root first. Then it lists the predecessor position's area (its anchor's, or its own when no anchor
holds it), along with every earlier member of that anchor's family (`family_members` in
`src/decisions/fleet.rs`). It writes each accepted entry create-only into the successor's position,
nested under the predecessor's name in Decision 1's flat shape. Last, it writes a create-only
completion marker `koto/children-start-complete/<P-session-id>` in the successor and clears the
owed mark. The copy is idempotent, as the carry is: a re-run lists both sides once and puts only
what's missing. It's bounded by the area's 100,000-entry cap, checked before the first put, and by
the ensure step's run deadline. When init can't finish (a crash, the bucket offline, no anchor
holding the successor yet), the owed mark stays. The successor's next tick retries it right after
`ensure_backref`, once `hold_from_env` has written the held-by link, and so does
`koto session ensure`. Both are writes the successor makes in itself, so they need no new
exception to the one-writer rule.

*Late copies.* Two changes, together with the fence's ordering, close the race without repeated
catch-up. First, in `route::live_owner`, a dispatcher counts as ended when it (or, for an anchor,
the run it holds) carries a `superseded-by` marker whose successor exists, so `live_successor`
fires for a fenced run and new copies go straight to the successor. Second, after a copy writer's
create-only put into a workflow position or an anchor holding one, it GETs that run's
`superseded-by` marker once. If the marker is there, it also puts the same spooled bytes into the
successor. That's a redirect koto makes for the child, which the stated exception already allows,
and it's create-only, so a copy the start-copy also took is a 412 with equal bytes. The fence
marker is written before the start-copy lists, so either the writer's re-check sees the marker, or
the put landed before the marker and the listing sees the copy. A failed re-check leaves the spool
owed, and the ensure step re-aims it.

*Keeping the predecessor's path until the start-copy lands.* `koto session needed`, still
read-only, keeps a path whose session is fenced by a successor whose completion marker is absent.
That's one GET, and an unreadable answer is exit 2. In practice retention keeps the predecessor
anyway while the successor has standing, through the continues relation. This covers niwa's removal
of the predecessor's instance.

*The keeper for an orphaned undecided copy.* The facts walk stops descending at `koto/children/`
and records only its presence as a new `holds_child_copies` flag, like `holds_decisions`, so the
area's depth never becomes a problem. One function, `decisions::children::orphaned_open(holder)`,
reads the holder's area only when the flag is set, at most once per command, cached the way
`answered_of` is. It returns the accepted copies whose item state is open and whose child is gone.
The judge adds it as a `Keeper` field. `tick_hold`, `sweep_hold`, cleanup's `orphans` and the
check's reserved-area read all call the same function, so every removal path agrees. Under the
cloud backend the local judge checks only children it can see locally. A child it doesn't hold is
judged in `bucket_keepers` before deletion, with one HEAD per distinct child of an open copy, and
the result is cached. The bucket's pre-delete `ctx/koto/` listing (`CtxListing`) already pages
through `koto/children/`, so it counts those keys at no extra request. An unreadable child keeps.
Plain `koto session cleanup` refuses a holder of an orphaned open copy. `--force` removes it, since
force is the one way out, and a pin still refuses.

*Carry-up on release.* The read-only check never writes. A session that holds an accepted area and
has a responsible session other than itself is carried up by three writers, all acting for the
parent being torn down: `koto session ensure`, the session's own terminal tick, and anchor close.
All three use the same create-only, mark-first routine. Each records its high-water mark in the
holder (`koto/children-carried`: target and entry count). A read-only carry-pending keeper holds the
session in the judge, the tick, the sweep and `needed` while the area's entry count is above that
mark and a responsible session is reachable. The keeper is read only for stopped holders with the
flag set. A top-level line has no responsible session, so it gets no carry and no keeper, and its
area ends with its last run. Cleanup without `--force` runs the carry first and refuses if it fails.
With `--force` it tries once and goes ahead, naming on stderr the entries it couldn't carry.

*Anchor families.* A family member reads earlier members' areas in place through `family_members`,
as `decisions open --at` already does. The families share one retention component through their
dispatched-by links, so nothing copies between them. The start-copy and the carry-up take the whole
family of the position they start from, each member nested under its own name.

*Deletion.* `deletable_keys` doesn't change: the area is deleted with its session, with no
exemption and no timer. What protects it is that it's copied out first, by start-copy, redirect and
carry-up, with keepers holding the session until those land.

Init is the one moment the predecessor is proven readable and fenced, so the copy there is cheap
and certain, and the owed-mark retry (the pattern `continued_by::ensure` already uses) covers what
init can't finish. The writer's re-check turns the fence's order into a proof that no late copy is
stranded, for one GET per copy. One shared keeper avoids a fifth copy of the open-question logic,
and keeping it out of `standing::Index` keeps copies out of `koto decisions open`. Carry-up at stop
points, with a keeper behind it, means no deletion site and no read-only path ever writes.

#### Alternatives Considered

**Lazy start-copy on the successor's ticks, keeper through the decisions index**: no init change;
catch-up by repeating the copy while the predecessor exists, and orphaned copies loaded into
`standing::Index` so every keeper site counts them. Rejected because a copy landing after the last
catch-up is stranded unless the successor keeps ticking, and an idle or finished successor doesn't
tick. Putting copies into the index also makes them visible to `koto decisions open` and its gate
unless every reader filters them, and it grows the full-store scan the unscoped judge already does.

**Ensure step as the only writer, bucket-side keeper only**: start-copy, catch-up and carry-up all
in `koto session ensure`. Rejected because ensure runs only in niwa's removal path, so a successor
started by hand, or released by koto's own retention, never gets its start-copy. The orphan keeper
would also be missing from the local terminal tick, the sweep and cleanup, so a local-backend holder
would be released with an orphaned undecided copy.

**Carry-up inside every release site**: each removal copies the area up before deleting. Rejected
because there are six deletion sites, which often run on a host that doesn't hold the responsible
session, and each gains a failure mode. `cleanup --force` would bypass it anyway, and the judge,
which the read-only `koto session hierarchy` also uses, would be one step from a write.

**Read through the line, no start-copy**: rely on retention keeping predecessors and read their
areas in place. Rejected because the requirements settle on a start-copy, and because niwa can
still remove the predecessor's instance once a later member is anchored elsewhere, which takes the
area with it.

## Decision Outcome

**Chosen:** a write-ahead spool with a pointer-shaped layout; `inherit` and `dismiss` as two
dedicated verbs refused at write time; a shared read-only resolver behind a read-only check, with
`koto session ensure` as the writer; and a start-copy at init with a writer re-check, one shared
orphan-copy keeper and carry-up at stop points.

### Summary

When a session writes a decision record, koto builds a copy bundle inside the same critical section
that writes the record. The bundle is one JSON object holding the record's exact bytes, the
escalation packets, the child's own aimed entries, a header snapshot with the owner chain, and the
cited events. It's checked against its 64 KiB cap before anything is written, then spooled to
`<koto root>/fleet/owed-copies/<D>/<record-id>` before the record is published. After the lock is
released, koto puts the spooled bytes create-only at
`<P-prefix>/<P>/ctx/koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` in the receiving
session and removes the spool. The key's `<C-prefix>/<C>` segments are the children pointer's own,
so a reader accepts a copy with one pointer GET per child: the pointer must exist under the
receiving session and its `holder_session_id` must match the bundle's. A spool that's still there
is a recorded debt. It refuses the child's next record that needs a copy, keeps the path in the
removal check, and is retried with the same bytes by the child's next command and by the ensure
step. Carried and successor areas stay one level deep, as envelopes around the original bytes, so
no key grows with nesting.

Every part that needs to know who answers for a child calls one function, `responsible_for(child)`.
It climbs the route the way `live_owner` does, but it continues past a gone session along the owner
chain recorded in the child's own store, and returns either `Reached(place)` or
`Unreached { climbed }`. The record writer uses it to aim a copy, `koto session ensure` to redirect
copies when a parent is gone, `koto session needed` to name the session in its kept line, and
`koto decisions inherit` and `koto decisions dismiss` to refuse a session that isn't responsible.
Since they share it, the line, the redirect and the refusal always name the same session. `inherit`
is koto's verb for what the requirements call import, since `koto session import` and
`koto decisions import` already exist. It writes a new item in the recorder's own decision areas
with `adopted_from`, and a moot of the original naming it. `dismiss` writes one moot with a
disposition and a reason. Neither writes into the child.

`koto session ensure` is the only writer outside record time. It retries owed spools, writes
copies that are missing, redirects past gone parents, and carries a torn-down parent's area up to
its own responsible session. It marks before it writes, so a run cut off by niwa's 10 s budget
leaves debts the check can see. `koto session needed` stays read-only. It reads each session under
the path once (items, owed spools, reserved area), plus the responsible sessions' aimed entries for
closures, and keeps the path with exit 1 while anything is open or owed, whatever `--owner-ended`
says. When no session in a child's chain is reachable, `on_unreached` writes nothing. The child is
kept, the line ends `for no reachable session`, and a person's `niwa --force` or a live session
adopting the child are the ways out. Retention keeps a holder while it has an orphaned undecided
copy or an area it hasn't carried up yet. A successor run copies its predecessor's area at
`koto init --continues --supersede`, and copy writers re-check the fence so a late copy lands at the
successor. All of this rests on one stated exception to the one-writer rule: koto alone may write
copy bundles and carried envelopes, create-only, into another session's `koto/children/`.

### Rationale

The four decisions lean on each other at three points. The spool is what makes the check's job
simple: an owed copy is a local file, so "owed" is one directory read and the check never has to
compare the child's records with the parent's area. The pointer-shaped key is what makes
membership cheap enough to run on every read, which the check, the pending list, the keepers and
`inherit` all do. And the single resolver is what lets responsibility be a write-time check in
`inherit` and `dismiss` while the read rule stays moot's wider chain rule. The responsible session
is always on that chain, so nothing the write check allows is later read as an anomaly.

The trade accepted throughout is extra local work at record time and a few bounded reads beyond the
path, in exchange for read-only checks and no silent windows. Every write is mark-first, so a crash
or a timeout leaves something the next check sees and keeps for. Nothing in a read-only path ever
writes, which is why carry-up runs at stop points behind a keeper instead of at deletion. A child
with no reachable session is kept by the same rule that keeps any other open item, so it needs no
special case beyond the one function that reports it.

## Solution Architecture

### Overview

The handoff adds a reserved area, `ctx/koto/children/`, to every session that dispatches others.
koto writes into it, for the child, at record time and at teardown. Nothing else writes there. The
receiving session reads it to list, search and act on a child's items. The removal check reads it,
along with each child's own store and spool, to decide whether a path may go. Retention reads it to
decide whether the holder may go. Only koto, acting for a child or for a parent being torn down,
puts objects into another session's area, and only create-only.

### Components

`src/decisions/children.rs` (new) owns the reserved area. It builds and parses bundles and
envelopes, builds keys from validated segments, runs the membership check, and holds
`orphaned_open(holder)`, the one function every keeper site calls.

`src/decisions/children/spool.rs` (new) owns the owed-copy spool under
`<koto root>/fleet/owed-copies/<D>/<record-id>`: write and sync, retry under the session's lock,
discard of a spool whose record never committed, and re-aim of a spool whose receiving session
stopped being reachable.

`src/decisions/store.rs` changes in `write_area`. The bundle build, its cap check and the spool go
between the commit step and `publish_both`. The put and spool removal go after the lock is
released. Before a record that needs a copy, the writer retries the session's spools and refuses
with an owed error if one is still owed.

`src/decisions/route.rs` gains `responsible_for(child) -> Reached(place) | Unreached { climbed }`,
the shared resolver. `live_owner` also gains one rule: a dispatcher carrying a `superseded-by`
marker whose successor exists counts as ended, so `live_successor` fires for a fenced run.

`src/session/fleet.rs` gains the local-backend children pointer. `write_pointer` writes the pointer
into the parent's local `ctx/` instead of returning `PointerWrite::NoBucket`, so local copies pass
the membership check.

`src/session/needed.rs` gains the item rule. It reads every session under the path for open items,
owed spools and reserved-area copies, reads each responsible session's aimed entries for closures,
and puts the item line ahead of the existing run line.

`src/session/ensure.rs` (new) is `koto session ensure`: owed copies, missing copies, redirects,
carry-up, the start-copy retry, and `on_unreached`.

`src/cli/decisions_lifecycle.rs` gains `inherit` and `dismiss`. The reader crate's `resolve` gains
the late-entry rule, and `lifecycle_rule` reads the owner chain from a copy when the raiser is gone.

`koto-session-reader/src/decisions/mod.rs` adds `koto/children/` and `koto/adopted/` to
`is_write_once_key`, so `check_decision_key` refuses a context-store write or removal there at every
entry point. koto and the reader crate release together, so this ships in one version.

`src/cli/init_supersede.rs` gains the start-copy step. `src/session/hierarchy/facts.rs` stops the
facts walk at `koto/children/` and records `holds_child_copies`. `src/session/hierarchy/judge.rs`
gains the orphaned-copy and carry-pending keepers, and `bucket_keepers` judges cross-prefix children
before a bucket delete.

`src/session/path_index.rs` gains a `waits` row, written best-effort when a raise names a session
recipient, so the check can find a waiter without a fleet walk.

### Key Interfaces

**Keys.** All under the receiving session's `ctx/`:

| Key | Holds | Written by |
|---|---|---|
| `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` | a direct child's bundle | koto, for the child |
| `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D-session-id>/<record-id>` | a carried envelope | koto, for the parent being torn down |
| `koto/children/<pred-prefix>/<pred>/<pred-session-id>/carried/<D-session-id>/<record-id>` | a successor's start-copy | the successor, in itself |
| `koto/children-start-complete/<P-session-id>` | start-copy completion marker | the successor, in itself |
| `koto/children-carried` | carry-up high-water mark: target and entry count | the holder, in itself |
| `koto/adopted/<new id>` | the original's history, frozen at inherit | the inheriting session, in itself |

Local files under `<koto root>/fleet/`: `owed-copies/<D>/<record-id>` (spooled bundle bytes and
target key) and `owed-start-copy/<S>` (a successor's unfinished start-copy). Each child's own store
keeps its recorded owner chain, refreshed at each copy write, and its first-copy time, written once.

**Bundle.** One JSON object, at most 64 KiB serialized:

```json
{
  "v": 1,
  "koto_version": "0.58.0",
  "written_at": "2026-12-18T10:00:00Z",
  "first_copy_at": "2026-12-18T09:12:00Z",
  "position": {"prefix": "ws-a", "name": "anchor-7", "session_id": "..."},
  "decider": {"prefix": "ws-a", "name": "work-7", "session_id": "...",
              "template": "...", "template_hash": "sha256:...",
              "owner_chain": [{"prefix": "ws-root", "name": "anchor-1", "session_id": "..."}]},
  "record": {"area": "koto/decisions", "id": "000000000012", "body": "<exact stored bytes>"},
  "packets": {"000000000012": "<koto/packets content>"},
  "aimed": [],
  "events": []
}
```

A carried envelope holds `bundle` (the original bytes unchanged), `via` (the sessions it passed
through) and `pointers` (the children pointer body it was accepted under at each level), at most
72 KiB.

**Commands.**

```
koto session ensure <PATH> [--owner-ended]
koto session needed <PATH> [--owner-ended]          (existing; gains the item rule)
koto decisions inherit <identity> --in <session> [--owner-ended]
koto decisions dismiss <identity> --in <session> \
    --disposition <obsolete|duplicate|answered_elsewhere|invalid> --reason <text> [--owner-ended]
koto decisions copies --in <session> [--child <name|id>] [--decision <name>] [--grep <text>]
    [--since <time>] [--until <time>] [--decider <name|id>] [--open] [--show <key>] [--json]
koto decisions backfill-copies <session>
```

`<identity>` is `<raiser's session id>/<decision id>`. `koto decisions copies` is the reader: it
lists and searches the area, prints a copy in full with `--show`, shows the child's original in
place of the copy while the child exists, and lists unlinked and unread groups separately. It shows
each copy's `koto_version`, prints "records before <time> may be missing" for a child whose
first-copy time is later than its earliest copied record, and shows a person's answer as attested at
most. `--open --json` is what `/shirabe:pending` reads for its group of blocked items, with the
`inherit` and `dismiss` command for each. `backfill-copies` runs ensure's missing-copy step for one
named session through the same create-only path, so a second run writes nothing.

**Kept line.**
`needed[ (<n> items)]: session <child> has undecided <question|need> <identity> for <responsible>`,
at most 200 bytes, with names truncated from the end and never the count. `<responsible>` is the
resolver's answer, or `no reachable session`.

**Errors.** A body over 16 KiB, a bundle over 64 KiB, or a full reserved area refuses the record,
naming the cap, before anything is written. An owed spool refuses the next record that needs a copy
with an owed error naming the key. `inherit` and `dismiss` refuse a non-responsible session (naming
the responsible one), a live raiser (naming its state), an unreadable raiser, and an item closed
some other way (naming the closing entry).

### Data Flow

**At record time.** The child's command takes the manifest lock, allocates the id and builds the
body. It resolves the receiving session with `responsible_for`, builds and size-checks the bundle,
appends the event, spools the bundle with its target key, and publishes the record with
`publish_both`. With the lock released, it puts the spooled bytes create-only into the receiving
session's `koto/children/`. If the receiving run is a workflow position or an anchor holding one, it
GETs that run's `superseded-by` marker, and if it's there, puts the same bytes into the successor
too. On success it removes the spool. On failure the spool stays, and the copy is owed. A session
with no receiving session spools nothing.

**At teardown.** The workspace's removal hook runs `koto session ensure <PATH>` and then
`koto session needed <PATH>`, passing the owner-ended signal to both. That hook belongs to niwa and
the workspace configuration; this design names it as a dependency and doesn't specify it. Ensure
walks the sessions under the path, children first. For each one it retries owed spools, lists the
target's area once and writes the missing copies, redirects open items and owed copies when the
resolver names a session other than the parent, and carries a holder's area up to its own
responsible session. It hands an unreached child to `on_unreached`. Then `needed` reads each session
under the path once and the responsible sessions' aimed entries, and decides. Any open item or owed
copy gives exit 1 with the item line. Otherwise the run reasons apply as today. Anything it needed
but couldn't read, with nothing keeping, gives exit 2. niwa quotes the line unchanged in its
`held: reason from before_remove: "<line>"` form.

**At inherit and dismiss.** The responsible session runs the verb with the item's identity. koto
reads the original from the child's store, or from the accepted copy once the child is gone, and
runs four checks in order: same act already done, closed some other way, responsible session, not
still deciding. Inherit then writes, under the recorder's lock, the new `escalate` with
`adopted_from` and `adopted_history`, its frozen history at `koto/adopted/<new id>`, its packet,
and a `moot` aimed at the original with `disposition: inherited` and `superseded_by`. Dismiss writes
one `moot` with the disposition and reason. Each re-judges the original afterwards, and a loser of a
cross-session race withdraws its own new item. The next `needed` reads the moot in the responsible
session's aimed area and counts the item closed.

**At a successor start.** `koto init <S> --continues <P> --supersede` fences P and writes its
`superseded-by` marker, creates S, and then runs the start-copy. It writes the owed mark
`fleet/owed-start-copy/<S>`, lists P's position area and those of every earlier member of its
family, writes each accepted entry create-only into S nested under P's name, writes
`koto/children-start-complete/<P-session-id>`, and clears the mark. A copy a worker writes for P
after the fence goes to S, either because `live_owner` now treats P as ended or because the writer's
re-check saw the marker. Until the completion marker exists, `needed` keeps P's path. An unfinished
start-copy is retried on S's next tick and by `koto session ensure`.

**At release.** The facts walk records `holds_child_copies` without descending into the area. For a
holder with the flag set, the judge, `tick_hold`, `sweep_hold`, cleanup's `orphans` and `needed` all
call `orphaned_open`, and keep the holder while an accepted undecided copy's child is gone. Under the
cloud backend, `bucket_keepers` judges a child in another prefix with one HEAD before the delete. A
stopped holder whose area holds entries past its `koto/children-carried` mark, with a reachable
responsible session, is kept by the carry-pending keeper until ensure, its own terminal tick or
anchor close carries it up. `cleanup` without `--force` carries first and refuses if that fails.
`--force` tries once and names what it couldn't carry. `deletable_keys` is unchanged, so the area
goes with its session once nothing keeps it. A top-level line has no responsible session, so its
area ends with its last run.

### No reachable session

When `responsible_for` returns `Unreached` for a child, nothing in the child's chain can take its
items. That happens for any session running without a reachable parent: workers dispatched by hand,
top-level managers and directors, and a child whose whole chain was torn down. Such a session is
kept, the same way a session with unpushed worktrees or other state that isn't safe to delete is
kept. `koto session needed` exits 1, and the kept line ends `for no reachable session`.

`on_unreached(child, climbed)` writes nothing. It reports the child as unreached on ensure's stderr,
naming the sessions it climbed through. Nothing reaches the owner's pending list, and there's no
marker and no owner-scoped listing.

There are two ways out. A person's `niwa --force` removes the session without inheriting or
dismissing its items. Copies already written stay wherever they landed, and an undecided copy whose
child is gone keeps its holder, as any orphaned copy does. Or a live session adopts the child
through koto's existing adoption link (`koto session link --adopted-by`). The next resolver call
follows the changed dispatcher record, the adopter becomes the responsible session, ensure redirects
the child's open items and owed copies to it, and the kept line names it. Nothing requires a session
to adopt.

### The exception to the one-writer rule

The decision-record design's driver says: "Nothing may write a reversal, a read marker or an index
into another session." This design adds one stated exception, in four parts:

- **Who:** koto only, acting for a child session (or for a parent being torn down, when it carries
  that parent's area up), writing into the child's parent or into its responsible session. No
  agent, skill or user command writes there.
- **What:** copy bundles and carried envelopes. Nothing else.
- **Where:** only under the receiving session's `koto/children/`, from any workspace prefix, subject
  to the membership check on read. Never into its decision areas, its log or any other key.
- **How:** create-only. A write never replaces an existing entry, never appends to the receiving
  session's log, and never changes anything that session wrote. A user context write into
  `koto/children/` is refused, as it is for the decision areas.

`inherit`, `dismiss` and the successor's start-copy need no exception, since each writes only in the
session running it.

`docs/designs/DESIGN-decision-record.md` needs these changes to match. The "One writer per session"
driver gains the exception above, stated in full. The write sequence in Decision 1 and the data
flow gain the bundle build, the bundle cap check and the spool between the commit and the publish,
and the put after the lock. The command table (Decision 4) gains `inherit`, `dismiss`, `copies` and
`backfill-copies`, and notes that `inherit` is the verb for importing a child's item, distinct from
the reserved `koto decisions import <session> <file>`. The lifecycle rules gain the moot fields
`disposition`, `responsible` and `released`, the escalate fields `adopted_from` and
`adopted_history`, the late-entry rule after an in-effect inherit or dismissal, and the narrowing of
person-outranks-session for that case. The list of write-once keys gains `koto/children/` and
`koto/adopted/`.

### External dependency

The workspace's removal hook has to run `koto session ensure <PATH>` before
`koto session needed <PATH>`, passing the owner-ended signal to both, and niwa has to quote koto's
kept line unchanged. That hook lives in niwa and the workspace configuration, outside koto. This
design depends on it and doesn't specify it. Without it, `needed` still keeps every path with an
open item or an owed copy, since it decides from its own reads, but redirects and carry-ups happen
only at a session's own stop points.

## Implementation Approach

Each phase below is sized for one pull request. Phases 1 to 3 give a working copy path with no
change to removal. Phases 4 to 6 change removal. Phases 7 to 10 make the area outlive its holder.

### Phase 1: The local-backend children pointer

`write_pointer` writes the children pointer into the parent's local `ctx/` under the local backend,
instead of returning `PointerWrite::NoBucket`. It comes first because the membership check rejects
every local copy without it.

Deliverables:
- `src/session/fleet.rs`: the local pointer write, create-only, with the existing owed mark.
- Tests: a local dispatch leaves a pointer the cloud reader's parser accepts.

### Phase 2: The reserved key and the copy writer

The bundle, its cap, the spool and the create-only put, written from `write_area`. Also the
write-once key in the reader crate, the owed refusal, and the spool retry on the next command.
Receiving sessions come from `live_owner` for now. Phase 4 swaps in the resolver.

Deliverables:
- `src/decisions/children.rs`: bundle build and parse, key build, put.
- `src/decisions/children/spool.rs`: spool write, retry under lock, discard, owed error.
- `src/decisions/store.rs`: the write sequence change.
- `koto-session-reader/src/decisions/mod.rs`: `koto/children/` in `is_write_once_key`.
- Tests: a copy for each record kind with all five parts; a second write leaves the first
  byte-identical; an unreachable bucket marks the copy owed and refuses the next raise; a bundle over
  64 KiB refuses the record and leaves neither it nor a partial copy; a session with no dispatcher
  writes no copy; a user `koto context add` under `koto/children/` is refused; a bundle holding
  secret-shaped text refuses the record; the spool file is mode 0600 and isn't followed through a
  symlink.

### Phase 3: The reader and the membership check

`koto decisions copies` with its filters, the unlinked and unread groups, the original-in-place rule
while the child exists, version and first-copy display, and the attested cap on a person's answer.
Depends on phases 1 and 2.

Deliverables:
- `src/decisions/children.rs`: acceptance, grouping, membership check.
- `src/cli/decisions.rs`: the `copies` subcommand and `--open --json`.
- Tests: each filter; a copy with no pointer, or with a pointer naming another holder, reads as
  unlinked; a cross-prefix copy lists before and after the child is removed; a verified answer reads
  as attested; the coordinator's `koto decisions open` and gate counts don't change.

### Phase 4: The resolver

`responsible_for` with the recorded owner chain in each child's own store, refreshed at each copy
write. The record writer and the spool re-aim switch to it. Depends on phase 2 for the chain write.

Deliverables:
- `src/decisions/route.rs`: `responsible_for`, `Reached` and `Unreached`.
- The owner-chain record in the child's store.
- Tests: a closed parent anchor sends the copy to the next reachable session; a three-level chain
  with the middle gone resolves to the top; adoption changes the answer; every session gone returns
  `Unreached`.

### Phase 5: The item rule in the check

`koto session needed` reads every session under the path for items, owed spools and reserved-area
copies, reads responsible sessions' aimed entries for closures, and puts the item line ahead of the
run line. Also the `waits` row and the store read counter. Depends on phases 3 and 4.

Deliverables:
- `src/session/needed.rs`, `src/session/path_index.rs`.
- Tests: a sibling of the owner-ended release test with an open question expects exit 1; a waited-on
  session keeps; an owed copy keeps; the line's form, length and truncation; store hash unchanged in
  every case; a corrupt state file gives exit 2; each session read once; `for no reachable session`.

### Phase 6: The ensure command

`koto session ensure` with owed copies, missing copies, redirects, the run deadline and
`on_unreached`, plus `koto decisions backfill-copies` and the first-copy time. Carry-up comes in
phase 10. Depends on phase 5 for the shared enumeration.

Deliverables:
- `src/session/ensure.rs`, the CLI entries.
- Tests: ensure writes an owed copy and an uncopied record, a second run writes nothing, an
  unreachable store exits non-zero and the check then keeps; pre-feature records copy and backfill
  runs once; the cost test with 50 sessions and 500 open items, check and ensure each under 10 s.

### Phase 7: Inherit and dismiss

The two verbs, the new subject fields, `koto/adopted/`, the late-entry change to `resolve`, and the
read rule's use of the copy's owner chain when the raiser is gone. Depends on phases 3 and 4.

Deliverables:
- `src/cli/decisions_lifecycle.rs`, the reader crate's `questions.rs`, `koto/adopted/` in
  `is_write_once_key`.
- Tests: inherit writes the new item and the moot and nothing in the child; dismiss needs both
  fields and one of four dispositions; a live raiser refuses; each of the three release cases
  succeeds; a non-responsible session is refused by name; two racing inherits yield one item;
  repeats print the earlier result; a late answer shows `late: true` and leaves the new item open;
  `tests/questions_cost.rs` and `tests/needs_cost.rs` still pass.

### Phase 8: Retention keeper for orphaned copies

The facts walk stops at `koto/children/` and records `holds_child_copies`. `orphaned_open` is
called from the judge, `tick_hold`, `sweep_hold`, cleanup's `orphans` and `needed`, and
`bucket_keepers` judges cross-prefix children. Depends on phase 3.

Deliverables:
- `src/session/hierarchy/facts.rs`, `judge.rs`, `src/decisions/questions.rs`,
  `src/session/continues_bucket.rs`.
- Tests: a force-removed worker's undecided copy keeps the coordinator until it's inherited or
  dismissed; the judge, tick, sweep, cleanup and `needed` agree on one store.

### Phase 9: Successor start-copy and late copies

The start-copy step in `init_supersede::run` with its owed mark, completion marker and tick retry.
Also the fenced-run rule in `live_owner`, the writer's re-check, and `needed` keeping a predecessor
until the start-copy lands. Depends on phases 2 and 6.

Deliverables:
- `src/cli/init_supersede.rs`, `src/decisions/route.rs`, `src/decisions/children.rs`.
- Tests: a `-s3` coordinator lists copies from `-s1` and `-s2`; a `--continues` successor lists its
  predecessor's copies after that anchor is removed; a copy written after the start lands at the
  successor; a crashed start-copy finishes on the next tick.

### Phase 10: Carry-up

Carry-up in ensure, the terminal tick and anchor close, with the `koto/children-carried` high-water
mark, the carry-pending keeper, and cleanup's carry-first rule. Depends on phases 6 and 8.

Deliverables:
- `src/session/ensure.rs`, the tick and anchor-close paths, `judge.rs`.
- Tests: with a worker under a sub-coordinator under a coordinator, tearing down the sub-coordinator
  leaves the worker's records nested under it at the coordinator; a top-level line gets no carry.

### Phase 11: Docs

The exception and the matching changes in `docs/designs/DESIGN-decision-record.md`, command
reference for the new verbs and flags, and a guide section on reading a removed child's decisions.
It can land alongside phase 7, but it has to land before the feature is released.

Deliverables:
- `docs/designs/DESIGN-decision-record.md`: the four-part exception, write sequence, command table,
  lifecycle rules, write-once keys.
- Command docs for `ensure`, `needed`'s item rule, `inherit`, `dismiss`, `copies`,
  `backfill-copies`.

## Security Considerations

This design moves decision content between sessions, often across workspace prefixes in one
bucket, and it lets a write in one place change whether another session may be removed. Each risk
below names what limits it. One assumption runs through all of them, and the requirements state and
accept it: everything that links a child to its parent is written by the child, and anyone holding
the bucket's credentials can write any prefix. koto's checks here are consistency checks, the same
strength as the fleet tree's today. They aren't a security boundary; per-prefix bucket permissions
are. A deployment that needs to keep fleet members apart has to scope bucket permissions per prefix,
and under that scoping a worker's copy into its coordinator's prefix stays owed until a person
grants the write or forces the removal.

**Cross-prefix writes into another session.** koto now writes into a session it isn't running, from
a different workspace prefix. The write is limited to one key family, `koto/children/`. It's
create-only (`If-None-Match: *`, or the local create-rename), so it can't replace or remove what's
there, and it never touches the receiving session's decision areas or log. Every segment of the key
is checked with `is_workspace_prefix` and `is_session_name` before the key is built, at first write
and again when a spool is retried, along with the bundle's `position`, so a spool edited on disk
can't aim elsewhere. A user `koto context add` or `remove` there is refused at every store entry
point, because the area is a write-once key in the reader crate. An older koto binary doesn't know
that rule, but it can only add objects, never remove them (a push deletes only keys its own manifest
listed), and anything it adds goes through the same acceptance check as any other object.

**Stray, forged or squatted objects.** A writer with bucket access can put any object under another
session's `koto/children/`. The reader accepts a copy only when the receiving session's own children
pointer for that child exists, its `holder_session_id` matches the bundle's position, and the key
path agrees with the bundle. A copy failing the check is listed as unlinked: never counted as an
item, never shown as the child's, never deleted. Unlinked objects don't count toward the area's
fullness, which counts accepted copies only, so stray objects can't make the child's records refuse.
A stray object at the key a copy needs doesn't block it: the writer moves to the hash-suffixed key
described in Decision 1, and the copy is never left owed by a squat. A carried envelope's inner
levels are the carrier's claim. The reader checks the outer level against its own pointer and shows
the inner levels as vouched for by the carrier, never as checked by the reader. A person's answer
read from any copy shows as attested at most, never as verified.

**Forged pointers, markers and moots.** A writer that can forge a children pointer, a
`superseded-by` marker or a `moot` in a session's own store can change what the removal check
decides, in either direction: it can make a session look held, or make a live raiser look released
or an item look closed, which could let a path be removed while it still holds an open item. These
objects live in the sessions' own stores, which koto already trusts on the assumption above. The
design adds no new kind of trust there, but it does make removal depend on them, so the assumption
now protects removal too. That's accepted at the requirements level, with per-prefix permissions as
the control.

**Child-authored text in the parent.** The reader shows a child's question text, options and cited
events to the parent's agent, and `inherit` re-records them as the parent's own item. That text was
written by the child's agent and is data, not instructions. The reader prints each copy with its
decider and the line `child-authored`, and an inherited item carries `adopted_from`, which the
history and the question render show, so its origin is never lost. A person shown an inherited
question sees the same packet the child would have shown.

**The owner-ended signal.** `--owner-ended` lets `inherit`, `dismiss`, `needed` and `ensure` treat a
still-running raiser as released. Any caller can type it; it isn't read from the environment, so a
child can't set it for its parent by exporting a variable. It doesn't widen who may inherit or
dismiss: the responsible-session check still runs, and the moot is judged on read against the owner
chain like any other. Misused, it closes a live child's item early. The child still exists, reads
the moot, and its next record goes on with the item closed, which is visible in its history.

**Filling the area and slow reads.** Each record is capped at 16 KiB and each bundle at 64 KiB, and
a direct child's accepted copies can't outnumber the child's own 100,000-record cap. Carried
envelopes are capped at 72 KiB. A full area refuses the child's next record instead of overwriting
anything. Reads are bounded per object (the pointer's 3 s probe) and ensure runs under a deadline
below 10 s, so a large or slow area makes the removal check come back undecided (exit 2), which
keeps the path. It never comes back as "not needed".

**Local spool files.** The spool under `<koto root>/fleet/owed-copies/` holds the bundle, the same
content the child's own store holds. It's written with mode 0600 and `O_NOFOLLOW`, as koto's other
local decision files are. A spool whose record never committed is discarded rather than sent.

**Data exposure.** A child's decision content, packets and cited events now exist in the child's
prefix and in the receiving session's. Where one set of credentials reads the whole bucket, nobody
gains anything. Where read access is scoped per prefix, the copy reaches whoever can read the
parent's prefix, which may be more people than can read the child's. That's the point of the
feature, since the parent has to be able to read it, but a deployment with per-prefix read scoping
should know that a dispatch widens a child's readers to its parent's. A copy outlives the child only
as long as its holder's retention allows. A bundle holds only what the child's store holds, so a
secret that reached a record would now sit in two places. koto checks for secret-shaped text only in
a person's typed answers today (`typed::holds_secret`). The copy writer runs the same check over the
bundle before it spools it and refuses the record when it matches, naming the check and the field.
There's no override: a record holding a secret is already a defect, and the refusal keeps it from
spreading. That's a change for a child that could write such a record before, listed under
Consequences.

**External inputs.** Bundles are parsed as untrusted data, within their cap and with the integrity
checks `read.rs` applies to decision files. Nothing in a bundle is executed, and nothing in it
chooses a key: keys come from the reader's own listing and validated segments.

**Residual risk.** The trust assumption above isn't closed by this design, and it now covers
removal safety as well as content. That's accepted in the requirements, with per-prefix bucket
permissions as the control. A session with no reachable parent leaves only by a person's `--force`,
which drops its open items. To keep that a deliberate act, the kept line names the item and the
reason, `for no reachable session`, so the person sees what they're dropping, and the copies
already written stay as the record.

## Consequences

### Positive

- A child's decisions outlive it. Each record lands in the parent as a bundle that reads with the
  child's store gone, alternatives and cited events included.
- Nothing is dropped by default. An open item leaves a session only by an `inherit` or a `dismiss`
  that someone recorded, and the removal check keeps the path until one happens, whatever
  `--owner-ended` says.
- No silent crash window. Every write is mark-first, so a process that dies or times out leaves an
  owed spool or mark that the next record, the check and ensure all see.
- The check stays read-only and decides from its own reads, so it's right even when ensure never
  ran, and the store-hash tests still hold.
- One resolver means the kept line, the redirect, the pending list and the `inherit` and `dismiss`
  refusals always name the same session.
- Membership costs one pointer GET per child, and the child-name filter reads no bundle.
- Keys stay flat at any nesting depth, so carried areas never hit the bucket's key limit or the
  facts walk's depth rule.
- A restarted or superseded coordinator keeps everything its earlier runs held, without any write
  in a read-only path.
- A session with no reachable parent is handled by the rule that keeps any unsafe-to-delete
  session, with no new listing and no new owner-facing surface.

### Negative

- Every decision write gains a local spool write and removal, a route resolution inside the lock,
  and after a copy into a workflow position, one more GET for the fence marker.
- A child that can't reach its parent's prefix (an offline bucket, or permissions scoped per
  prefix) can't write further records that need a copy, and is kept at removal until the copy lands
  or someone forces it.
- `--owner-ended` no longer releases a path with an open item, and `needed` now reads terminal,
  cancelled and anchor sessions under the path, plus a little beyond it.
- A person's answer can no longer override an inherited or dismissed question, which narrows koto's
  person-outranks-session rule for this one case.
- A cross-session race over one item leaves a withdrawn item or an inert moot in the loser's store.
- The `waits` row is best-effort, so a cross-host named recipient that isn't the copy target is
  caught only through the raiser's own kept path.
- A session with no reachable session in its chain stays until a person forces it or a live session
  adopts it. `--force` removes its items without a recorded disposition.
- A successor's area is bounded by the 100,000-entry cap across its whole line, so a very long line
  can hit it, and then the start-copy is refused.
- Every keeper site must call the new orphaned-copy function, or one removal path will release a
  holder the others keep.
- Records written before the feature by a session that's already removed are gone, and a forced
  removal of a child whose copy was still owed loses that copy.
- The membership check stops a mis-aimed copy, not a holder of the bucket credentials, who could
  also write a child's state directly.

### Mitigations

- The spool is small and local, the route's reads are bounded at 3 s each, and the put runs outside
  the lock, so the 6 s lock budget isn't stretched. The cost tests hold the write path to its
  existing budgets.
- The kept line names the blocked child and its responsible session, so an unreachable prefix shows
  up at removal rather than as a silent gap. `niwa --force` stays the way out.
- The item line comes before the run line and names who can act, and the pending list shows the
  `inherit` and `dismiss` commands for each item. Every extra read in the check is bounded, and an
  unreadable one answers exit 2, which keeps.
- The late answer is still recorded, shown with `late: true`, and names the new item, so nothing a
  person said is lost.
- The loser's leftover entries are counted nowhere and stay visible in history, and the race needs a
  reachability change two hosts see differently.
- The exact scan is the fallback when the `waits` row is missing, and the raiser's own path is kept
  while its item is open.
- A live session can adopt an unreached child through the existing adoption link, and ensure's
  stderr names each unreached child so a person can see why it's kept.
- The cap is checked before the first put, and the refusal names it.
- A test asserts that the judge, tick, sweep, cleanup and `needed` agree on one store.
- `koto decisions copies` shows each child's first-copy time and says when earlier records may be
  missing, and `backfill-copies` copies what a session's own store still holds.
- Per-prefix permissions remain the boundary against a hostile writer. The check is a consistency
  check, as koto's other checks are.
