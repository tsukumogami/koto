---
schema: design/v1
status: Planned
problem: |
  When a session is removed, its open questions and needs go with it or are
  left stranded. koto's removal check releases an unfinished run whatever it
  holds once its harness sessions have ended, and nothing hands the
  session's decision records to the session that dispatched it. The parent
  can't find what a removed child decided, or what it was still waiting on.
decision: |
  Every decision record a child writes is also written, create-only, as a
  self-contained copy into a reserved area, koto/children/, in its parent
  or in the nearest reachable session up its chain. The copy is spooled
  locally before the record commits, so a failed put leaves it owed and
  blocks the next record rather than going missing. A reader accepts a
  copy only when the parent's own children pointer, or a delivery link
  koto wrote there for the child, names its holder. The
  removal check keeps a path while any session under it holds an open
  item or an owed copy, and names the responsible session in its line; a
  new koto session ensure command writes owed and missing copies before
  that check runs. The responsible session takes an item on with koto
  decisions inherit or closes it with koto decisions dismiss, both refused
  for anyone else or while the child is still deciding. The reserved area
  follows the coordinator across restarts and outlives a child holding
  undecided copies. A session with no reachable parent is kept until a
  person forces its removal.
rationale: |
  No storage in the bucket can write a record and its copy atomically, so
  the design picks the crash window that is never silent: spooling first
  turns every failure into a recorded debt that the next record, the
  removal check and ensure all see. Keying copies by the children
  pointer's own segments makes the membership check one read per child.
  Two new verbs, rather than new flags on moot, put the responsibility
  and liveness refusals at write time without changing moot for its
  existing callers. One shared resolver gives the removal check, the
  pending list and the verbs the same answer about who decides. Teardown
  snapshots, owner-facing fallbacks and bulk verbs were rejected because a
  forced removal or crash would leave nothing, or because each item has to
  be disposed of on its own, by the session that dispatched the work.
---

# DESIGN: Teardown hands a child's decisions to its parent

## Status

Planned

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

- **D1. Nothing dropped by default.** An open item leaves a session only by an
  import or a dismissal that someone recorded.
- **D2. The parent is responsible.** The session that dispatched the child (or
  the nearest reachable one above it) handles its items, not a person.
- **D3. Readable after the child is gone.** A copy needs nothing from the
  child's store.
- **D4. The removal check stays read-only.** Two tests hash the store around
  it, and its contract is that it writes nothing.
- **D5. Workers run in other workspace prefixes.** Each niwa-dispatched worker
  runs in its own instance, so its prefix differs from its coordinator's.
- **D6. koto's checks are consistency checks.** Anyone with the bucket
  credentials can write any prefix; per-prefix permissions are the
  boundary.
- **D7. No bulk rewrite of history.** Existing records aren't backfilled across
  the fleet.
- **D8. No reachable session means kept, not handed to a person.** A session
  with no reachable parent, a top-level coordinator included, is kept like
  any other state that isn't safe to delete; a person's `--force` removes
  it.

## Considered Options

### Decision 1: How a child's copy is stored, written and accepted

Delegated to /decision.

Every decision record a child writes must also land, as a copy that stands alone, in its parent's
reserved area, usually in another workspace prefix (D3, D5). The requirements already fix that the
copy is create-only, that a bundle over 64 KiB refuses the record, that an owed copy blocks further
records, and that the reader accepts a copy only when the receiving session's own children pointer
`ctx/koto/dispatched/<C-prefix>/<C>` exists and its `holder_session_id` matches the copy's. What's
left is the key layout, what the bundle holds, when it's written relative to the record, and how the
reader runs the membership check.

koto already has the pieces. The children pointer is a create-only PUT (`fleet_create_checked`: the
conditional-put probe, then `If-None-Match: *`, with a 412 read as already present), written outside
the context store, so no manifest lists it and no push deletes it. A failed write leaves an owed mark
under `<koto root>/fleet/owed/`. A decision record is written under the session's manifest lock
(`store::write_area`): bucket object first, then the local create-rename. Nothing in S3 or the local
publish path writes two objects atomically. Pointers are written only by anchors, and a held
workflow sits at its anchor's position (`route::position_of`), so the pointer the check reads
belongs to the position anchor, not always to the session that decided.

Key assumptions:
- "A reserved area is full" is counted per child subarea. A direct child's subarea can't outgrow
  the child's own 100,000-record cap, which its allocator already enforces; only carried and
  successor areas are counted when they're carried. If wrong, the writer has to list the parent's
  whole area before each record.
- Under the local backend, a companion change writes the children pointer into the parent's local
  `ctx/`. Today `write_pointer` returns `PointerWrite::NoBucket` there, so every local copy would
  read as unlinked. If wrong, the local backend needs another membership source.

#### Chosen: Write-ahead spool with a pointer-shaped layout

*Layout.* A copy is one object at
`<P-prefix>/<P>/ctx/koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>`, written directly and
never through a context store. P is the receiving session, `<C-prefix>/<C>` is the child's position
(the segments of the pointer key, so the check builds the pointer key from the copy key's own
checked parts), `<D-session-id>` is the deciding session's id, and `<record-id>` is its decision id.
Under the local backend it goes through `publish_create_only`. `koto/children/` joins
`is_write_once_key`, so every context-store write or removal there is refused. Carried areas and a
successor's start-copy stay one level deep under the carried session's segments, each entry an
envelope holding the original bundle bytes unchanged, a `via` chain of the sessions it passed
through, and the pointer body it was accepted under at each level, capped at 72 KiB. A start-copy
uses the same envelope, with `via` naming the predecessor. Solution Architecture lists every key.

*Bundle.* One JSON object, capped at 64 KiB serialized: `v`, `koto_version`, `written_at`,
`first_copy_at` (the decider's first-copy time), `position` (the pointer holder's prefix, name and
session id), `decider` (prefix, name, session id, template and hash, and the owner chain),
`record` (area key, id, exact stored body), `packets` (each escalation's `koto/packets/` content),
`aimed` (the child's own entries aimed at the record at write time) and `events` (the cited
events, inlined, alternatives included). Later aimed entries arrive as copies of their own records,
which is what closes an item.

*Timing.* Inside `write_area`'s critical section: (1) repair, check the area cap, allocate the id,
build the body and check its 16 KiB cap; (2) resolve the receiving session, build the bundle and
check its cap, refusing the record before anything is written if either is over; (3) spool the exact
bundle bytes and target key to `<koto root>/fleet/owed-copies/<D>/<record-id>` and sync, where `<D>`
is the same value as `<D-session-id>`; (4) run the commit step (the event append); (5) publish the
record with `publish_both`. After the lock is released, koto puts the spooled bytes create-only. A
412 with equal bytes counts as written. A 412 with different bytes means something else holds the
key, so the writer puts the same bytes at `<record-id>~<first 16 hex of the bundle's sha256>`, also
create-only. The reader accepts a suffixed copy only when the suffix matches its bytes, and shows a
plain and a suffixed copy that differ as conflicting, counting the item open. Then the spool goes.

A retry (the child's next command, the writer before a new record, or ensure) takes the same lock,
runs repair, and checks that the record exists with the spool's bytes: if so it sends them, and if
not the write never committed and the spool is discarded. A spool whose receiving session stopped
being reachable is re-aimed with the same bytes. A record that needs a copy is refused with an owed
error while a spool is still owed, and `koto session needed` treats a non-empty
`fleet/owed-copies/<D>/` as owed. A session with no receiving session spools nothing.

*Delivery links.* The children pointer alone doesn't cover every child that sends a copy. It's
written once, by an anchor, under the dispatcher it opened with, so the receiving session holds none
for a child redirected to it past a gone parent or for a child no anchor holds, and a stale one for
a child under a reopened anchor. For those the writer first leaves a *delivery link* at
`koto/child-links/<C-prefix>/<C>/<session-id>`, create-only, with the pointer's own body. There is
one object per child session, so a name used again adds a link and changes nothing. The writer links
only its own current position, never one read from a spool, and only under the session
`responsible_for` has just returned. For any other target it checks and writes nothing.

*Delivered means accepted.* A copy is delivered once the receiving session's own rule, below,
accepts it. When the pointer or the link can't be read or written, the copy stays owed. When the
answer is no, the spool goes and the child is marked `.copies-unchecked`: sending the same bytes
again changes nothing, and a spool left in place would refuse the child's next record. A carried
envelope is never spooled: the carrier's own records can't rebuild it, and its entry in the
holder's area is already the bytes. One the target refuses, or that can't be put, stays in that
area above the holder's `koto/children-carried` mark, so the carry-pending keeper keeps the holder
until a later carry puts it, and the carrier still records meanwhile.

*Acceptance.* The reader lists `ctx/koto/children/` from the bucket and this host, groups by
`<C-prefix>/<C>`, validates the segments with `is_workspace_prefix` and `is_session_name`, and
reads the receiving session's own pointer once per group (`fleet_get_within` at
`MAX_POINTER_BYTES`, `parse_pointer_body`). A copy is accepted when the pointer's
`holder_session_id` equals the bundle's `position.session_id`, or a delivery link for exactly that
id exists and its body names the id too; and the bundle's position, decider and
record id match its key, and it parses within its cap. A copy neither vouches for is unlinked (listed,
never counted, never deleted); one whose pointer or link can't be read is unread, never empty; a key and bundle
that disagree make it unreadable. A carried entry's outer level is checked against the receiving
session's pointer, and its inner levels are vouched for by the envelope. A person's answer from any
copy shows as attested at most.

Nothing can write the record and its copy atomically, so the question is which crash window to leave
and how it shows. Spooling before the event append leaves none. A process that dies after the spool
and before the event leaves a spool with no record, which the retry discards. One that dies after
the event and before the publish leaves a record that repair republishes, and its spool is already
there. One that dies after the publish and before the put leaves a spool, so the copy is owed: the
next record is refused, the check keeps the path, and ensure writes it (D1). The spool holds the
exact bytes, so a retry writes what passed the size check, once. The pointer-shaped key makes
membership one pointer GET per child. The accepted costs are a local spool write per record and a
route resolution inside the lock; the put stays outside it.

#### Alternatives Considered

**Record then copy, owed mark on failure only**: the children-pointer pattern verbatim, with a
retry rebuilding the bundle. Rejected because a crash between the record and the put leaves no mark,
so the next record goes ahead and the check sees nothing owed (D1), and a rebuilt bundle can differ
from the one that passed the size check.

**Copy first, then record**: the ordering `put_decision_object` uses for the aimed index. Rejected
because a record write that fails after the copy leaves a copy of a record that never existed, which
the parent can't tell apart once the child is gone (D3), and the reused id then collides with it.

**Layout keyed by child session id only** (`koto/children/<child-sid>/<record-id>`): rejected
because the pointer's prefix and name would live only inside each bundle, costing a bundle GET per
copy before any membership check (D5) and a read of every bundle for the child-name filter.

**Atomic record and copy**: rejected because no atomic multi-object write exists in the bucket or the
local create-rename path, and one object in the parent would leave the child no record of its own.

**A snapshot taken only at teardown**: copy a child's records into the parent when its removal runs.
Rejected because a forced removal or a crash before teardown leaves nothing at the parent (D1, D3).

### Decision 2: How import and dismiss work

Delegated to /decision.

A child's open question or need has to leave it by an act someone recorded (D1): the responsible
session takes it on as its own item or dismisses it with a disposition and a reason. Both acts write
only in the session running them, using what koto already does inside one session: create-only
writes under the manifest lock, entries aimed at a question in the writer's own
`koto/aimed/<raiser's session id>/`, and a read rule (`lifecycle_rule`, `resolve`) that judges every
entry the same way wherever it's read.

Four facts shape the answer. `koto decisions moot` is written first and judged on read, so it can't
refuse anything for responsibility or liveness. The read rule finds the raiser's place through the
live store, so with the child gone a non-raiser's moot would read as an anomaly unless it's judged
from the copy. Ids are serialized by one session's lock, so a race between sessions can only be
settled on read. And `resolve` lets a verified person answer replace any session's closing whatever
its time, which would undo an import. Two names are taken: `adopt` (`koto session link
--adopted-by`) and `import` (`koto session import`, and the reserved `koto decisions import
<session> <file>`).

Key assumptions:
- The copy carries the child's owner chain and the original's history, readable once the child is
  gone. If wrong, an import of a gone child's item has nothing to freeze or judge against.
- One responsible-session resolver (Decision 3) is shared by the kept line, the pending list and
  these commands. If wrong, they could name different sessions.
- Two sessions each judging themselves responsible for one item at once is rare. If wrong, the
  loser's cleanup write becomes routine.

#### Chosen: Two dedicated verbs, refused at write time, closing the original against later session writes

What the requirements call import is the koto verb `inherit`, since `import` is taken. Both commands
take the question by identity, `<raiser's session id>/<decision id>`, because the child's name may
be gone or reused:

```
koto decisions inherit <identity> --in <session> [--owner-ended]
koto decisions dismiss <identity> --in <session> \
    --disposition <obsolete|duplicate|answered_elsewhere|invalid> --reason <text> [--owner-ended]
```

The original is read from the child's store while it exists and from an accepted copy once it's
gone. Both act on questions and needs, since a need is a typed `escalate`.

*What inherit writes.* Under the recorder's lock, two create-only bodies with consecutive ids.
First a new `escalate` in the recorder's own `koto/decisions/`, so the recorder is its raiser. It
copies the original's question, text, label, need kind and options, and waits on the original's
current addressee, or on the recorder itself when that addressee is the child or under its path. It
adds `adopted_from: <original identity>` and `adopted_history: sha256:<hex>`, naming a write-once
`koto/adopted/<new id>` that holds the original's history as printed at that moment (capped at
64 KiB, never updated). The original's question content goes to `koto/packets/<new id>` byte for
byte. The new item passes a raise's checks. Second, a `moot` aimed at the original with
`superseded_by`, `disposition: inherited`, a koto-written reason, and the audit fields `responsible`
and `released` (`terminal`, `cancelled`, `anchor-closed`, `owner-ended` or `gone`).

*What dismiss writes.* One `moot` with `disposition` and `reason` (both required, the disposition one
of the four), plus `responsible` and `released`. `inherited` is written only by `inherit`.

*Order of checks*, all before writing:

1. **Same act already done**, in the recorder's own store. A matching earlier act prints the earlier
   result, writes nothing and exits 0. An inherit whose item exists but whose moot doesn't writes
   only the moot.
2. **Closed some other way.** Refuse, naming the closing entry and its disposition or kind.
3. **Responsible session.** Unless the recorder is the resolver's answer or a confirmed successor of
   it, refuse, naming it or `no reachable session`. One exception, for a raiser that is gone: a
   recorder holding an accepted copy passes when the responsible session holds none, or none is
   reachable. `koto init --replace-terminal` makes such a holder, since the session it moves aside
   keeps the copy and the new one is responsible. When the responsible session holds a copy too it
   decides, and a copy of its that can't be read refuses.
4. **Not still deciding.** Allowed when the raiser's run is terminal or cancelled, its anchor is
   closed, `--owner-ended` is passed, or the raiser is gone. Refused when it can't be read, and
   otherwise refused with its state. The signal is a flag, never read from the environment. Gone is
   judged by session id, never by name: this host's store doesn't hold the id and, under the cloud
   backend, the bucket answered that it doesn't either. A raiser only the bucket holds is judged by
   its pushed log, and a bucket that can't be read refuses even with the flag.

*Judged on read.* Responsibility and liveness are write-time facts, so the read rule stays moot's:
the moot counts when its `written_by` stands at or above the raiser's place on its dispatcher chain,
read from the copy's owner chain when the raiser is gone. The responsible session is always on that
chain, and the session an accepted copy is read in counts as above its raiser whatever it is called
now, so the read rule never rejects what the write check allowed. An accepted copy is also closed by
the settlement of the session responsible for its raiser, read there and never written into the
holder; once that session is gone the copy reads as open again.

*Races.* Within a session, the lock serializes runs. Across sessions, `resolve`'s existing
first-written order decides; each command re-judges after writing, a losing dismiss leaves an inert
moot, and a losing inherit withdraws its own new item.

*Late answers.* A verified person answer to the original that is on record always counts, wherever it
falls in order. koto refuses to record one once a person has answered the item that replaced it, or
when that item was withdrawn or reversed, was closed by a session's `answered` or `settled` answer
and would refuse the person's answer itself, doesn't ask the same thing, or can't be read. koto
learns of that item from the session that made it. When that session isn't on this machine, koto
can't tell that the original was replaced.
When an inherit, a dismissal or a plain moot closed the original first, `resolve` puts the person's
answer in effect, and history shows the session's close as `overtaken` by it. A late session-made
close never beats a verified answer. An adopted item reads closed through its `adopted_from` link
once its original, or one further back along those links that asks the same thing, holds such an
answer, and history shows that as `through_original`. The read lives in the reader library, so the
removal check's keep rule and every other reader get it, with one exception. A read that lists
open questions from only some of the sessions doesn't search for a session under another name than
the one on record. When an older question's session is no longer in the store under that name, such
a read can list the newest question as open where koto's read of every session finds the answer.
Against everything else a session writes, an inherit or dismissal in effect is final: `resolve`
stops counting a session-made closing entry ordered after it, and history shows that entry with
`late: true` and the successor or disposition. The answer is never moved into the new item. The
reason: an owner who answers a child's question from the prompt they already had mustn't have that
answer ignored and be asked the same thing again in the parent.

Two new verbs put refusals at write time without changing `moot` for its callers, and reuse the
moot kind so every reader already knows how they close a question. Identity is the only address that
survives the child (D3). Making an inherit final against later session writes, and reading the new
item through its original, keeps the original and the new item agreeing on where the question lives.

#### Alternatives Considered

**Extend `koto decisions moot` with `--import` and `--disposition`**: rejected because adding
write-time refusals changes an existing verb for every caller, and moot addresses the raiser by
name, which doesn't resolve once the child is gone (D3).

**A per-child teardown verb under `koto session`**: rejected because each act has to be per item and
repeatable on its own (D1), and a bulk verb mixes session lifecycle with the decision record. A
teardown can loop over the per-item verbs.

**Authority judged only on read**: rejected because reachability changes and can't be recomputed
afterwards, the owner-ended signal leaves no trace, and the refusal has to name the responsible
session when the command runs (D2).

**Make an inherit or dismissal final against a late person answer too**: rejected because the
owner's answer to the prompt they already had would be recorded and ignored, and they would be asked
the same question again in the parent. Reading the adopted item through its original keeps the two
agreeing without throwing the owner's word away.

### Decision 3: How the removal check and the ensure command work together

Delegated to /decision.

Today `koto session needed` (`src/session/needed.rs`) asks whether a session anchored under the
path is still running. It skips terminal and cancelled sessions and every session that isn't an
ordinary workflow, and with `--owner-ended` it releases a running one. It never looks at questions,
needs or copies. This feature adds a second reason to keep a path, open items and owed copies, with
a line naming the responsible session, while the check stays read-only (D4). A separate ensure
command, which the removal hook runs first, does the writes the removal path needs.

`route::live_owner` already skips ended dispatchers and follows their successors, but it stops at a
gone session, because that session's own dispatcher can't be read. And an item's closure can sit
outside the path, in the responsible session's aimed area. So the check has to read a little beyond
the path, and it needs a way past a gone parent.

A child none of whose chain is reachable (a worker dispatched by hand, a top-level manager or
director, a chain torn down whole) has a settled answer: it's kept like any other state that isn't
safe to delete, and nothing reaches the owner's pending list (D8).

Key assumptions:
- "Reads each session under the path at most once" bounds reads of sessions under the path; the
  check may also read the chain above a child and the responsible session's aimed entries, once
  each per call. If wrong, it would have to trust a verdict cached by ensure.
- A cross-host question whose named recipient is under the path but isn't the copy target is caught
  through a new `waits` row in the path index and the raiser's own kept path. If wrong, an extra copy
  would be needed, which the one-copy cost bound forbids.
- niwa retries a kept removal on every reap pass, so a later redirect reaches every kept child
  within one pass.

#### Chosen: A shared read-only resolver, items read inside the check, ensure as the removal path's writer, one place for an unreached child

*One resolver.* `responsible_for(child)` starts where `live_owner` does and follows the same
records, but at a gone session it continues along the child's recorded owner chain, kept in the
child's own store and refreshed at each copy write. It skips sessions that are gone or whose anchor
is closed, honours `MAX_CLIMB` and `MAX_SUCCESSORS`, returns `Reached(place)` or
`Unreached { climbed }`, and never writes. The check, ensure, the record writer and the two verbs all
call it, so they always name the same session. An adoption changes the current record, so the next
call follows it.

*The keep rule.* After the existing enumeration, every session anchored under the path, whatever its
kind or status, is read once: its decision areas and its run's predecessors for open items, its
`fleet/owed-copies/` directory, and its reserved area for accepted open copies it holds and
undecided copies whose child is gone. Each distinct responsible session's aimed entries are read
once per call, so an inherit or dismissal there closes the item. Waiters come from the copies and
the `waits` row, with the exact scan as fallback. Any open item or owed copy gives exit 1 with
`needed[ (<n> items)]: session <child> has undecided <question|need> <identity> for <responsible>`,
ahead of the run reasons and whatever `--owner-ended` says. Otherwise the run reasons apply, and a
read the item rule needed but couldn't make gives exit 2. The count goes ahead of the names, so
truncating at `MAX_LINE_BYTES` (200) never cuts it. A test-only store read counter proves the
read-once bound.

*Copies only the bucket holds.* Under the cloud backend a copy goes to the bucket alone, so the read
above can't see one. An earlier version of this design had the check make no new bucket request; that
let a path go while a removed child's question was undecided (#1106). Now, when nothing else keeps
the path, the check also lists each session's reserved area in the bucket. It skips a session whose
bucket walk in the same call already listed it and found no copy. It reads the copies it finds, with
the pointers and links that vouch for them, and applies the same open-copy rule, so both backends
give the same answer, whichever host wrote the copy. At most 64 requests run at once, and every
bucket read of the call, the walks included, shares one limit of 3.5 s. A failed read is asked once
more. What still can't be read, a throttled request included, gives exit 2 with a line of its own:
`can't decide: <n> of <m> sessions' bucket copies weren't checked[ (the 3500 ms limit was reached)];
session <name>: <why>`. An open copy that was read keeps the path by name even when others weren't
checked. A copy the session responsible for its child has settled keeps nothing, as under the local
backend, even when its holder was moved aside. A copy dismissed on another host keeps the path here
until this host has the dismissal.

The limit bounds how many sessions a path can hold and still be released. On 2026-12-19, with a
listing at 174 ms, a path of 316 sessions took 2.0 s. If listings took twice as long, a path that
size would use up the limit on every call and never be released; the count in the line is what shows
it. One listing of a shared prefix, in place of one per session, is the change to compare then.

*Ensure.* `koto session ensure <PATH> [--owner-ended]` walks the same sessions, children first. It
runs `fleet::ensure`, then for each session retries owed spools, writes missing copies after one
LIST of the target's area (which also covers records from before the feature, D7), redirects open
items and owed copies when the resolver names a session other than the parent, carries a holder's
area up, and hands an unreached child to `on_unreached(child, climbed)`. Every write is mark first,
write, then clear, under a run deadline below niwa's 10 s budget; what wasn't written stays owed,
the check keeps, and ensure exits non-zero. A missing copy can't be marked before the LIST that finds
it missing, so ensure first leaves `.copies-unchecked` in the directory of each session that holds a
decision, with local reads only, and removes it once that session's copies are in place or spooled.
The check keeps the path while the mark is there. A mark an earlier run left stays when no session up
the chain can be reached any more. A path that also holds another store's session is refused with
exit 3: ensure marks this store's sessions first, puts nothing, and leaves the other store's
sessions alone. A second run puts nothing and leaves the store as it was.

The deadline covers the bucket's answers too, not only the writes: a request still waiting when it
passes is cut off, the client's own retry included, and none is started after it. The sessions whose
copies ensure hadn't finished checking by then are listed under `unread` in its summary and counted
on stderr, and the run exits 1, so a session that couldn't be read never looks like one with nothing
to copy. A put cut off that way may still land. It was marked first and is create-only, so the next
run finds it in place and clears it.

One run has to check every session before ensure exits 0, so what a run can check inside its
deadline bounds the paths ensure can finish. Sessions at one depth are therefore checked side by
side, 16 at once, and the depth above starts once they are all done. Every run checks every session
itself; none relies on what an earlier run found. On 2026-12-20, against a stand-in bucket taking
300 ms a request, with every copy missing, one run finished 16 dispatched children with a parent
each, 24 took four runs, and 48 weren't finished after five. The sessions in `unread` that were
already marked before the run began are also listed under `stuck` and named on stderr, with a line
saying another run may not finish them either unless the bucket answers faster.

*No reachable session.* The check exits 1 with a line ending `for no reachable session`, and
`on_unreached` writes nothing beyond a note on stderr. The way out is a person's `niwa --force`. A
live session may adopt the child and become responsible, but nothing requires it to.

This is the only option that meets every fixed constraint at once. The check writes nothing and
decides from its own reads, so it's right even when ensure never ran (D4). One resolver makes the
line and the redirect agree, and marking first makes a cut-off ensure fail safe. Cost stays
bounded: three local reads per session, one aimed listing per responsible session and one climb in
the check, plus one LIST per session under the cloud backend when nothing else keeps the path, and one
LIST plus the missing PUTs per child per level in ensure, inside 10 s on 50 sessions and 500 open
items.

#### Alternatives Considered

**Fleet walk inside the check**: rejected because it reads far beyond the sessions under the path,
pays bucket latency per level, and can't promise the 10 s bound or the read-once count.

**Ensure precomputes a verdict the check trusts**: rejected because the verdict goes stale as soon as
an inherit or dismissal lands, and the check's answer would depend on ensure having run (D4).

**Last resort to the owner's pending list**: unreached children's items also reach the owner, through
an `unreached` marker and a new bucket-wide listing. Rejected by the owner's answer: such a session
is kept like any other that isn't safe to delete, and nothing reaches the owner's pending list (D8).

**Keep the child and show the owner a count**: the same marker and scan, returning only a number.
Rejected by the owner's answer for the same reason (D8); the kept line already says why.

### Decision 4: How the reserved area survives retention along a coordinator line

Delegated to /decision.

The reserved area is deleted with the session that holds it: `deletable_keys` in
`src/session/cloud.rs` removes everything under a session's home except the migration marker and the
`continued-by` back-references. The requirements say the area follows the coordinator's line, that a
successor copies its predecessor's area at start, that late copies go to the successor, that an
orphaned undecided copy keeps its holder, and that nothing is exempt from deletion. What's left is
mechanism.

The code sets four limits. `koto init --continues` only runs with `--supersede`
(`init_supersede::run`: check, fence and `koto/superseded-by`, create, carry, ring), its carry skips
reserved keys, and a crashed init is finished only by re-running it. `live_successor` only fires for
a dispatcher that reads as ended, and a fenced but uncancelled run doesn't, so nothing redirects a
copy away from a superseded run. Retention's keepers are re-implemented in the judge, `tick_hold`,
`sweep_hold` and cleanup's `orphans`, and `--force` ignores everything but a pin. And the facts walk
stops at `MAX_KOTO_DEPTH` (4) under `ctx/koto/` and records anything deeper as a problem that keeps
the session forever; the copy layout is already past that depth.

Key assumptions:
- `--continues --supersede`, or its replacement, stays the one way a successor starts, with the same
  fence-then-create order. If wrong, the start-copy moves with it, and the tick retry still covers it.
- A child is gone when its state is absent locally and, under the cloud backend, at the prefix its
  copy records. If wrong, every cross-prefix copy would read as orphaned (D5).
- The bucket gives read-after-write consistency for a single key, which the writer's re-check needs.

#### Chosen: Start-copy at init with an owed mark, a writer re-check for late copies, one shared orphan-copy keeper, carry-up at stop points

*Start-copy.* `init_supersede::run` first writes the owed record `koto/start-copy-owed` in the
predecessor, naming the successor by name and session id, after the fence and before the
`superseded-by` marker (write-once, never removed, superseded by the completion marker; under the
cloud backend it's PUT beside the predecessor's state object with `If-None-Match: *`, as the marker
is). The order rule: the owed record lands no later than the marker, so nothing can see the
predecessor superseded without also seeing that its copies are owed. A record that can't be written
refuses `persistence_error` (exit 3) before the marker and the create, and a re-run writes it. A
re-run over a marker with no record beside it (a run stopped between the two, or made by a koto
that wrote no record) writes the record unless the successor already holds the completion marker.
The record is its own key rather than a field of the marker because koto 0.58 and 0.59 parse the
marker with `deny_unknown_fields`: an added field would make every older reader treat the
predecessor as unreadable.

A new step after the create then queues the copy: it writes the owed signal
`koto/children-start-owed/<P-session-id>` in the successor (write-once, never removed, superseded
by the completion marker), then the owed mark `<koto root>/fleet/owed-start-copy/<S>` on this host.
The mark is what the successor's tick and `koto session ensure` act on, so if the copy then doesn't
finish and the mark couldn't be written, whether or not the signal was, init refuses
`start_copy_unrecorded` (exit 1) rather than report the copy owed with nothing to finish it;
running the same command again finishes it.

The successor then waits, owed, with nothing listed and no completion marker, while its
predecessor P still owes its own start-copy: P holds an owed signal with no completion marker
beside it, or P's owed mark is on this host. Once P's copy is done, S lists only P's area and
writes each accepted entry create-only into itself as an envelope whose `via` names P, writes
`koto/children-start-complete/<P-session-id>`, and clears the mark. P's area alone is enough
because P's finished area holds the whole line: P waited for its own predecessor in turn. It is
also the only way to reach those entries, since an entry from an earlier run belongs in S under
P's segments, and only P's delivery link for that run vouches for it; P's own start-copy writes
that link, and S writes only in itself. A re-run puts only what's missing. An unfinished
start-copy is retried on the successor's next tick, after `ensure_backref`, and by
`koto session ensure`, which finishes a line oldest first, in rounds: a successor left waiting runs
again once its predecessor's copy lands, up to `MAX_SUPERSEDE_HOPS` rounds. Ensure finishes only
the sessions it is given, so a waiting successor whose predecessor isn't among them stays
unfinished until the predecessor's own copy finishes on its host.

A known gap follows from waiting only on a recorded owed copy. A run made by a koto that had no
start-copy writes no owed signal, so when such a run sits in the middle of a line, its successor
doesn't wait and lists only that run's area: entries still sitting in an earlier run's area aren't
copied. Only a line that crossed a koto version without the start-copy is affected.

*Late copies.* `route::live_owner` treats a dispatcher carrying a `superseded-by` marker whose
successor exists as ended, so new copies go straight to the successor. After a put into a workflow
position, the writer reads that run's `superseded-by` marker (in the bucket, a listing of the
marker's exact key, then a GET only when it is listed) and, if it's there, puts the same copy into
the successor too, as the start-copy would: the same envelope at the same carried key. The
successor may itself be fenced already, so the re-check walks on hop by hop, one marker read each,
until a run with no marker, at most `MAX_SUPERSEDE_HOPS` hops; past that bound, or on any failed
read or put, the copy stays owed and its retry puts every hop again, create-only. The fence is
written before the start-copy lists, so either the re-check sees the marker or the listing sees the
copy. `koto session needed` keeps the predecessor's path while the predecessor holds the owed record
and the successor it names has no completion marker, whatever the successor's owed signal says and
whether or not the successor exists yet; the record is read locally, else from the bucket. A
predecessor with no record (one superseded by an older koto) is kept while the successor holds the
owed signal without its completion marker, and a plain `--continues`, with neither, clears as
before. A predecessor whose log holds a supersede fence with neither the record nor the marker is
told apart by whether the successor the fence names exists. This koto creates the successor only
after the marker, so a run stopped between the fence and the record (a crash, or its
`persistence_error` refusal of a record it couldn't write) never made it: that predecessor is
undecided, and the line names the same `koto init <S> --continues <P> --supersede` to run again.
A koto from before the marker (2026-10-27 to 2026-11-23) created the successor right after the
fence, under the session id the fence names, and owed no copy, so its predecessor clears. The
successor exists when this host holds it under that id or, under the cloud backend, when the
bucket lists its state at the prefix its `continued-by` back-reference names; with no
back-reference no create ran, so it doesn't, and a read that fails is undecided. A fence a replace
wrote, and no fence, clear.

Under the cloud backend this host's copy of the predecessor can predate its fence: the fence, the
record and the marker went into the bucket from the host that ran `init --supersede`. So `needed`
asks the bucket for the owed record of every session under the path whose log here shows no
fence, not only of fenced ones: one listing of the record's exact key per session, a GET only of a
record the listing shows, all of them together inside the call's shared read limit. A session the
bucket couldn't answer for is undecided, answered only once nothing else, the open copies
included, keeps the path or is undecided. Such a host still doesn't see a fence with no record
behind it, nor an older koto's marker with no record: only the bucket's copy of the predecessor's
log shows the first, and reading every session's log costs far more than the one listing.

A host that never pulled the successor still asks:
under the cloud backend it finds the successor's prefix from its `continued-by` back-reference
beside the predecessor (the one pointer whose body names the session id the record or marker
records) and reads the completion marker, and with no record the owed signal, there, inside the
call's bucket read limit. An ambiguous or unreadable back-reference leaves the answer undecided,
never clear. A missing one keeps the path when the record is there, since the create writes the
back-reference and the successor may not exist yet, and is undecided when it isn't. Under the
local backend an unheld successor keeps the path only on the record: a local store can't hold
copies made elsewhere, but with the record the copy hasn't been seen to land.

*Orphan keeper.* The facts walk stops at `koto/children/` and records a `holds_child_copies` flag.
One function, `decisions::children::orphaned_open(holder)`, read only when the flag is set and
cached per command, returns accepted open copies whose child is gone. The judge, `tick_hold`,
`sweep_hold`, cleanup's `orphans` and `needed` all call it, and `bucket_keepers` judges a child in
another prefix by its session id before a delete, with one listing and a header read per candidate.
Plain cleanup refuses such a holder; `--force` removes it, and a pin still refuses.

*Carry-up.* A stopped holder with an accepted area and a responsible session other than itself is
carried up by `koto session ensure`, its own terminal tick and anchor close, all through the same
create-only routine. Each records `koto/children-carried` (target, its session id and entry count), and a read-only
carry-pending keeper holds the session while the area's count is above that mark and a responsible
session is reachable. A top-level line has no responsible session, so its area ends with its last
run. Cleanup carries first without `--force`; with it, it tries once and names what it couldn't
carry. `deletable_keys` doesn't change.

Init is the one moment the predecessor is proven readable and fenced, so the copy there is cheap and
certain, and the owed-mark retry covers what init can't finish. The re-check turns the fence's order
into a proof that no late copy is stranded, for one marker read per hop (in the bucket, one
listing of the marker's exact key, and a GET only when it is there). One shared keeper avoids a fifth
copy of the open-question logic, and keeping copies out of `standing::Index` keeps them out of
`koto decisions open`. Carry-up at stop points, behind a keeper, means no deletion site and no
read-only path writes (D4).

#### Alternatives Considered

**Lazy start-copy on the successor's ticks, keeper through the decisions index**: rejected because a
copy landing after the last catch-up is stranded once the successor stops ticking (D1), and copies in
`standing::Index` would show in `koto decisions open` and its gate unless every reader filtered them.

**Ensure step as the only writer, bucket-side keeper only**: rejected because ensure runs only in
niwa's removal path, so a successor started by hand or released by koto's own retention never gets
its start-copy, and a local-backend holder would be released with an orphaned undecided copy (D1).

**Carry-up inside every release site**: rejected because there are six deletion sites, often on a
host that doesn't hold the responsible session, `cleanup --force` would bypass it anyway, and the
judge, which the read-only `koto session hierarchy` uses, would be one step from a write (D4).

**Read through the line, no start-copy**: rejected because the requirements settle on a start-copy,
and niwa can remove the predecessor's instance once a later member is anchored elsewhere, taking the
area with it (D3).

## Decision Outcome

**Chosen:** a write-ahead spool with a pointer-shaped layout; `inherit` and `dismiss` as two
dedicated verbs refused at write time; a shared read-only resolver behind a read-only check, with
`koto session ensure` as the removal path's writer; and a start-copy at init with a writer re-check, one shared
orphan-copy keeper and carry-up at stop points.

### Summary

When a session writes a decision record, koto builds a copy bundle inside the same critical section
that writes the record. The bundle is one JSON object holding the record's exact bytes, the
escalation packets, the child's own aimed entries, a header snapshot with the owner chain, and the
cited events. It's checked against its 64 KiB cap before anything is written, then spooled to
`<koto root>/fleet/owed-copies/<D>/<record-id>` before the event append, so the order is spool,
then event, then publish. After the lock is released, koto puts the spooled bytes create-only at
`<P-prefix>/<P>/ctx/koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` in the receiving
session, or at the hash-suffixed `<record-id>~<16 hex>` when different bytes already hold the plain
key, and removes the spool once that session accepts the copy. The key's `<C-prefix>/<C>` segments
are the children pointer's own, so a reader accepts most copies with one pointer GET per child: the
pointer under the receiving session names the bundle's holder. When it doesn't, one more GET reads
the delivery link for that session id. A spool that's still there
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

On the removal path, `koto session ensure` is the only writer. It retries owed spools, writes
copies that are missing, redirects past gone parents, and carries a torn-down parent's area up to
its own responsible session. It isn't the only writer outside record time: the start-copy at init,
carry-up at a holder's terminal tick and at anchor close, `inherit` and `dismiss`, and the copy
writer's put into a fenced run's successor all write too, each create-only and mark-first where it
can be cut off. Ensure marks before it writes, so a run cut off by niwa's 10 s budget
leaves debts the check can see. `koto session needed` stays read-only. It reads each session under
the path once (items, owed spools, reserved area), plus the responsible sessions' aimed entries for
closures, and keeps the path with exit 1 while anything is open or owed, whatever `--owner-ended`
says. Under the cloud backend it reads the reserved areas from the bucket before it lets a path go,
and gives exit 2 when it can't. When no session in a child's chain is reachable, `on_unreached`
writes nothing. The child is kept, the line ends `for no reachable session`, and a person's `niwa --force` or a live session
adopting the child are the ways out. Retention keeps a holder while it has an orphaned undecided
copy or an area it hasn't carried up yet. A successor run copies its predecessor's area at
`koto init --continues --supersede`, and copy writers re-check the fence so a late copy lands at the
successor. All of this rests on one stated exception to the one-writer rule: koto alone may write
copy bundles and carried envelopes, create-only, into another session's `koto/children/`, and the
delivery links that vouch for them into its `koto/child-links/`.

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
koto writes into it, for the child, at record time; on the removal path, through
`koto session ensure`; at a successor's start; and when a holder is carried up at its terminal tick
or anchor close. Nothing else writes there. The
receiving session reads it to list, search and act on a child's items. The removal check reads it,
along with each child's own store and spool, to decide whether a path may go. Retention reads it to
decide whether the holder may go. Only koto, acting for a child or for a parent being torn down,
puts objects into another session's area, and only create-only.

### Components

**The reserved area.** `src/decisions/children.rs` (new) builds and parses bundles and envelopes,
builds keys from validated segments (the plain key and the hash-suffixed `<record-id>~<16 hex>`),
runs the membership check, and holds `orphaned_open(holder)`, the one function every keeper site
calls. It also holds `children::put_copy`, the one create-only copy routine. The record-time put,
ensure's owed, missing, redirected and carried copies, the successor's start-copy and the carry-up
at the terminal tick and anchor close all go through it. It does the conditional put, the
equal-bytes 412 rule, the move to the suffixed key, and the fence re-check after a put into a
workflow position.

**The spool.** `src/decisions/children/spool.rs` (new) owns `<koto root>/fleet/owed-copies/<D>/`:
write and sync, retry under the session's lock, discard of a spool whose record never committed,
and re-aim of a spool whose receiving session stopped being reachable. It also owns
`fleet/owed-start-copy/<S>`.

**The child's own records.** Each child keeps two records in its own store: its owner chain, as
`{prefix,name,session_id}` entries, rewritten at each copy write and read by the resolver past a gone
session; and its first-copy time, written once at its first copy and carried in every bundle as
`first_copy_at`. Both live in `src/decisions/children.rs`.

**The record writer.** `src/decisions/store.rs` changes in `write_area`. The bundle build, its cap
check and the spool come before the commit step, and `publish_both` follows. The put through
`children::put_copy` and the spool removal come after the lock is released. Before a record that
needs a copy, the writer retries the session's spools and refuses with an owed error if one is still
owed.

**The resolver.** `src/decisions/route.rs` gains `responsible_for(child) -> Reached(place) |
Unreached { climbed }`. `live_owner` gains one rule: a dispatcher carrying a `superseded-by` marker
whose successor exists counts as ended, so `live_successor` fires for a fenced run.

**The local children pointer.** `src/session/fleet.rs`: `write_pointer` writes the pointer into the
parent's local `ctx/` under the local backend instead of returning `PointerWrite::NoBucket`.

**The check.** `src/session/needed.rs` gains the item rule and the start-copy completion check,
which keeps a predecessor while it holds the owed record, or its successor the owed signal, without
the successor's completion marker, reading a successor this host doesn't hold from the bucket at
the prefix its back-reference names.
`src/session/path_index.rs` gains the `waits` row, written best-effort when a raise names a session
recipient.

**Ensure.** `src/session/ensure.rs` (new) is `koto session ensure`: owed copies, missing copies,
redirects, carry-up, the start-copy retry, and `on_unreached`.

**Inherit, dismiss and the read rule.** The verbs live in `src/cli/decisions_handoff.rs`, beside
`moot`'s `src/cli/decisions_lifecycle.rs`. The reader crate's `resolve` gains the late-entry rule, and
`lifecycle_rule` reads the owner chain from a copy when the raiser is gone (both in
`koto-session-reader/src/decisions/questions.rs`).
`koto-session-reader/src/decisions/mod.rs` adds `koto/children/`, `koto/child-links/`, `koto/adopted/`
and `koto/start-copy-owed` to `is_write_once_key`. koto and the reader crate release together, so this ships in one version.

**Retention.** `src/session/hierarchy/facts.rs` stops the facts walk at `koto/children/` and records
`holds_child_copies`. `src/session/hierarchy/judge.rs` gains two `Keeper` fields: the orphaned-copy
keeper, and the carry-pending keeper, which holds a stopped holder while its area's entry count is
above its `koto/children-carried` mark (target, its session id and entry count) and a responsible session is
reachable. `tick_hold` and `sweep_hold` in `src/decisions/questions.rs`, cleanup's `orphans`, and
`bucket_keepers` in `src/session/continues_bucket.rs` call the same functions.

**Carry-up writers.** Three callers carry a holder's area up through `children::put_copy` and
advance `koto/children-carried`: ensure, the holder's own terminal tick (the tick path in
`src/cli/mod.rs` that calls `tick_hold`), and anchor close (`AnchorCommand::Close` in
`src/cli/session_anchor.rs`). The terminal tick and anchor close spend at most five seconds and
warn on stderr about each entry left behind. Under the cloud backend a child's copy is in the
bucket only, so these read the area there rather than skipping on an empty local directory. An
entry that lands after the holder's carry is carried by the next ensure. Cleanup's dispatch arm
in `src/cli/mod.rs` carries once before it reads the holds, so an entry still owed refuses plain
cleanup through the carry-pending keeper, and `--force` removes the session and names each entry
it couldn't carry. A pin still refuses `--force`, in `handle_cleanup`.

**The start-copy.** `src/cli/init_supersede.rs` gains the owed record's write in `run`, after the
fence and before the marker, and the start-copy step, after the create. The `--continues` flag itself is declared on `Command::Init` in `src/cli/mod.rs`,
where it requires `--supersede`. It doesn't change.

**CLI files that change.**
- `src/cli/mod.rs`: new `SessionCommand::Ensure` and `DecisionsSubcommand` entries `Inherit`,
  `Dismiss`, `Copies` and `BackfillCopies`, with their dispatch arms beside `Record`, `Answer`,
  `Moot` and `History`.
- `src/cli/store_guard.rs`: classify `Ensure` as a writer. `Needed` stays `ReadOnly`.
- `src/cli/session.rs`: `handle_ensure` beside `handle_needed`. Cleanup's carry-first step sits in
  its dispatch arm in `src/cli/mod.rs`.
- `src/cli/decisions.rs`: `handle_record` (the raise path) surfaces the cap, owed and secret
  refusals. `handle_answer` lets a verified person answer through after a session's close. `handle_history` prints
  `late: true` with the successor or disposition, and `overtaken` and `through_original`. The new `handle_copies` and
  `handle_backfill_copies` also live here.
- `src/cli/decisions_handoff.rs`: `handle_inherit` and `handle_dismiss`, kept apart from
  `handle_moot` in `src/cli/decisions_lifecycle.rs` because the four checks, the release read and
  the frozen history are theirs alone.
- `src/cli/init_supersede.rs` and `src/cli/session_anchor.rs`, as above.

### Key Interfaces

**Keys.** All under the receiving session's `ctx/`:

| Key | Holds | Written by |
|---|---|---|
| `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` | a direct child's bundle | koto, for the child |
| `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>~<16 hex>` | the same bundle, when different bytes hold the plain key | koto, for the child |
| `koto/child-links/<C-prefix>/<C>/<session-id>` | a delivery link, with the children pointer's body | koto, for the child |
| `koto/children/<P-prefix>/<P>/<P-session-id>/carried/<D-session-id>/<record-id>` | a carried envelope | koto, for the parent being torn down |
| `koto/children/<pred-prefix>/<pred>/<pred-session-id>/carried/<D-session-id>/<record-id>` | a successor's start-copy, as an envelope whose `via` names the predecessor | the successor, in itself |
| `koto/start-copy-owed` | start-copy owed record naming the successor by name and session id, written after the fence and before `koto/superseded-by`; write-once and never removed; the successor's completion marker supersedes it | `init --supersede`, in the predecessor |
| `koto/children-start-owed/<P-session-id>` | start-copy owed signal, write-once and never removed; the completion marker supersedes it | the successor, in itself |
| `koto/children-start-complete/<P-session-id>` | start-copy completion marker | the successor, in itself |
| `koto/children-carried` | carry-up high-water mark: target, its session id and entry count; a same-name replacement of the target matches no mark | the holder, in itself |
| `koto/adopted/<new id>` | the original's history, frozen at inherit | the inheriting session, in itself |

Local files under `<koto root>/fleet/`: `owed-copies/<D>/<record-id>` (spooled bundle bytes and
target key) and `owed-start-copy/<S>` (a successor's unfinished start-copy). Each child's own store
keeps its recorded owner chain, refreshed at each copy write, and its first-copy time, written once.
While an ensure hasn't checked a session's copies, its directory also holds `.copies-unchecked`.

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
spools the bundle with its target key, appends the event, and publishes the record with
`publish_both`. With the lock released, `children::put_copy` puts the spooled bytes create-only into
the receiving session's `koto/children/`, moving to the hash-suffixed key if different bytes already
hold the plain one. If the receiving run is a workflow position or an anchor holding one, it
reads that run's `superseded-by` marker (in the bucket, a listing of its exact key and a GET only
when it is listed), and if it's there, puts the same copy into the successor too, as the envelope
the start-copy would write, then walks on hop by hop while each successor is fenced too, at most
`MAX_SUPERSEDE_HOPS` hops. On success it removes the spool. On failure the spool stays, and the copy is owed. A session
with no receiving session spools nothing.

**At teardown.** The workspace's removal hook runs `koto session ensure <PATH>` and then
`koto session needed <PATH>`, passing the owner-ended signal to both. That hook belongs to niwa and
the workspace configuration; this design names it as a dependency and doesn't specify it. Ensure
walks the sessions under the path, children first. For each one it retries owed spools, lists the
target's area once and writes the missing copies, redirects open items and owed copies when the
resolver names a session other than the parent, and carries a holder's area up to its own
responsible session. It hands an unreached child to `on_unreached`. Then `needed` reads each session
under the path once and the responsible sessions' aimed entries, and decides. Any open item or owed
copy gives exit 1 with the item line. Otherwise the run reasons apply as today. When none does, under
the cloud backend, it reads the sessions' reserved areas from the bucket, and an open copy there gives
exit 1 too. Anything it needed but couldn't read, with nothing keeping, gives exit 2. niwa quotes the
line unchanged in its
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

**At a successor start.** `koto init <S> --continues <P> --supersede` fences P, writes its owed
record `koto/start-copy-owed` and then its `superseded-by` marker (the owed record lands no later
than the marker), creates S, and then runs the start-copy. It writes the owed signal
`koto/children-start-owed/<P-session-id>` in S, then the owed mark `fleet/owed-start-copy/<S>`; if
the mark can't be written and the copy doesn't finish, it refuses `start_copy_unrecorded` so the
same command is run again. S waits while P holds an owed signal with no completion marker or P's mark is
on this host. Then it lists P's position area alone, which holds the whole line once P's own copy is
done, writes each accepted entry create-only into S nested under P's name, writes
`koto/children-start-complete/<P-session-id>`, and clears the mark. A copy a worker writes for P
after the fence goes to S, either because `live_owner` now treats P as ended or because the writer's
re-check saw the marker and followed the line hop by hop. While P's owed record (or, for a P an
older koto superseded, S's owed signal) has no completion marker in S answering it, `needed` keeps
P's path, also while S doesn't exist yet. An unfinished start-copy is retried on S's next tick and
by `koto session ensure`, which finishes a line oldest first. When a middle run of the line was made
by a koto that had no start-copy, entries still held in runs before it aren't copied (the known gap
under "Start-copy" in the chosen approach).

**At release.** The facts walk records `holds_child_copies` without descending into the area. For a
holder with the flag set, the judge, `tick_hold`, `sweep_hold`, cleanup's `orphans` and `needed` all
call `orphaned_open`, and keep the holder while an accepted undecided copy's child is gone. Under the
cloud backend, `bucket_keepers` judges a child in another prefix by its session id before the
delete, with one listing and a header read per candidate. A stopped holder whose area holds entries
past its `koto/children-carried` mark, with a reachable responsible session, is kept by the
carry-pending keeper until ensure, its own terminal tick or anchor close carries it up; an entry
that lands after that carry waits for the next ensure. `cleanup` carries first and, without
`--force`, refuses while an entry is still owed. `--force` tries once and names what it couldn't
carry. `deletable_keys` is unchanged, so the area goes with its session once nothing keeps
it. A top-level line has no responsible session, so its area ends with its last run.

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
- **What:** copy bundles, carried envelopes, and the delivery links that vouch for them. Nothing else.
- **Where:** only under the receiving session's `koto/children/`, and `koto/child-links/` for a link,
  from any workspace prefix, subject to the membership check on read. Never into its decision areas,
  its log or any other key.
- **How:** create-only. A write never replaces an existing entry, never appends to the receiving
  session's log, and never changes anything that session wrote. A user context write into
  either area is refused, as it is for the decision areas.

`inherit`, `dismiss` and the successor's start-copy need no exception, since each writes only in the
session running it.

`docs/designs/DESIGN-decision-record.md` needs these changes to match. The "One writer per session"
driver gains the exception above, stated in full. The write sequence in Decision 1 and the data
flow gain the bundle build, the bundle cap check and the spool before the commit, so the order is
spool, event, publish, and the put after the lock. The command table (Decision 4) gains `inherit`, `dismiss`, `copies` and
`backfill-copies`, and notes that `inherit` is the verb for importing a child's item, distinct from
the reserved `koto decisions import <session> <file>`. The lifecycle rules gain the moot fields
`disposition`, `responsible` and `released`, the escalate fields `adopted_from` and
`adopted_history`, the late-entry rule after an in-effect inherit or dismissal, and the rule that a
verified person answer overtakes any session's close. The list of write-once keys gains `koto/children/`,
`koto/child-links/` and `koto/adopted/`.

### External dependency

The workspace's removal hook has to run `koto session ensure <PATH>` before
`koto session needed <PATH>`, passing the owner-ended signal to both, and niwa has to quote koto's
kept line unchanged. That hook lives in niwa and the workspace configuration, outside koto. This
design depends on it and doesn't specify it; tsukumogami/niwa#1267 tracks it. Both commands run
inside the removal gate's time budget, 10 s in today's declaration, so ensure's own deadline has to
leave `needed` room, or the declaration's timeout grows; that issue settles which. Without it, `needed` still keeps every path with an
open item or an owed copy, since it decides from its own reads, but redirects and carry-ups happen
only at a session's own stop points.

## Implementation Approach

Each phase is sized for one pull request. Phases 1 to 4 build the copy path, the reader and the
resolver, with no change to removal. Phases 5 to 7 add inherit and dismiss and then the removal
rules that rely on them. Phases 8 to 10 make the area outlive its holder, and phase 11 is the docs.

### Phase 1: The local-backend children pointer

Under the local backend, `write_pointer` writes the children pointer into the parent's local `ctx/`.
It depends on nothing. It comes first because the membership check rejects every local copy without
it.

Proves:
- A local dispatch leaves a pointer that `parse_pointer_body` accepts.

### Phase 2: The copy writer and the shared copy routine

This phase builds `children::put_copy`, the bundle and its cap, the spool, the
spool-then-event-then-publish order in `write_area`, the hash-suffixed key, the secret check over the bundle, the owed refusal
and retry, the child's two own records (its owner chain, rewritten at each copy write, and its
first-copy time), and `koto/children/` in `is_write_once_key`. Receiving sessions come
from `live_owner` until phase 4. It depends on phase 1. Every later writer reuses this routine.

Proves:
- Each record kind leaves a byte-identical copy with all its parts, and a second write changes
  nothing.
- An unreachable bucket leaves the copy owed and refuses the next raise. An over-cap bundle refuses
  the record, with no partial copy.
- A user `koto context add` under `koto/children/` is refused.

### Phase 3: The reader and the membership check

This phase adds `koto decisions copies` with its filters, its unlinked, unread and conflicting
groups, the original shown in place while the child exists, and the attested cap. It depends on
phases 1 and 2. Everything after it reads copies through this check.

Proves:
- A copy with no pointer, or a pointer naming another holder, reads as unlinked.
- A cross-prefix copy lists before and after the child is removed.
- The coordinator's `koto decisions open` and gate counts don't change.

### Phase 4: The resolver

This phase adds `responsible_for`, which reads the owner-chain record phase 2 writes and writes
nothing itself. The record writer and the spool re-aim switch to it. It depends on phase 2. Inherit,
dismiss, the check and ensure all need it.

Proves:
- A closed parent anchor sends the copy to the next reachable session.
- With the middle of a three-level chain gone, the resolver reaches the top.
- With every session gone, it returns `Unreached`.

### Phase 5: Inherit and dismiss

This phase adds the two verbs, their subject fields, `koto/adopted/`, the late-entry change to
`resolve`, and the read rule's use of the copy's owner chain. It depends on phases 3 and 4. It comes
before the item rule because that rule counts an item closed only through these moots, and its
tests need a way to close one.

Proves:
- Inherit writes the new item and the moot and nothing in the child. Two racing inherits yield one
  item.
- A non-responsible session or a live raiser is refused, by name.
- A late session-made close shows `late: true`. A verified person answer to the original overtakes an
  inherit, a dismissal or a moot, and closes the adopted item through its original.

### Phase 6: The item rule in the check

`koto session needed` reads items, owed spools and reserved-area copies under the path, and reads
the responsible sessions' aimed entries for closures. This phase also adds the `waits` row and the
store read counter. It depends on phases 3, 4 and 5. It's the first phase that changes removal.

Proves:
- An open question keeps the path with and without `--owner-ended`, and inheriting it releases the
  path.
- The kept line matches its form within 200 bytes, `for no reachable session` included.
- The store hash is unchanged, and each session is read once.
- A removed child's undecided question keeps the path under both backends, and a bucket that can't be
  read, or doesn't answer within the limit, gives exit 2.

### Phase 7: The ensure command

`koto session ensure` covers owed copies, missing copies, redirects, the run deadline and
`on_unreached`. This phase also adds `koto decisions backfill-copies`. It depends on phases 2 and 6:
it uses the shared routine and the check's enumeration. Carry-up comes in phase 10.

Proves:
- Ensure writes an owed copy and an uncopied record, and a second run writes nothing.
- With the store unreachable, ensure exits non-zero and the check then keeps the path.
- On 50 sessions and 500 open items, the check and ensure each finish within 10 s.

### Phase 8: The orphaned-copy keeper

This phase stops the facts walk at `koto/children/`, adds `holds_child_copies`, `orphaned_open`
at every keeper site, and the cross-prefix judgment in `bucket_keepers`. It depends on phases 3 and
5: a holder is released only once its orphaned copies are inherited or dismissed, so the keeper's
tests need both verbs.

Proves:
- A force-removed worker's undecided copy keeps the coordinator until it's inherited or dismissed.
- The judge, tick, sweep, cleanup and `needed` agree on one store.

### Phase 9: Successor start-copy and late copies

This phase adds the start-copy in `init_supersede::run` with the predecessor's owed record (written
before the marker), its owed signal, owed mark, completion marker, the wait on an unfinished
predecessor and the tick retry. It also adds the fenced-run rule in `live_owner`, the hop-by-hop
fence re-check in `put_copy`, ensure's oldest-first rounds, and `needed` keeping a predecessor while
its owed record, or its successor's owed signal, has no completion marker. It depends on phases 2
and 7.

Proves:
- A `-s3` coordinator lists copies written into `-s1` and `-s2`.
- A copy written for a predecessor after the start lands at the successor.
- A crashed start-copy finishes on the successor's next tick.

### Phase 10: Carry-up

Carry-up runs in ensure, the terminal tick and anchor close, with the `koto/children-carried` mark,
the carry-pending keeper and cleanup's carry-first rule. It depends on phase 2 for `put_copy`,
phase 7 for ensure, and phase 8 for the keeper machinery.

Proves:
- Tearing down a sub-coordinator leaves its worker's records nested under it at the coordinator.
- A top-level line gets no carry and no keeper.

### Phase 11: Docs

This phase states the four-part exception and the matching changes in
`docs/designs/DESIGN-decision-record.md`, and adds command docs for `ensure`, `needed`'s item rule,
`inherit`, `dismiss`, `copies` and `backfill-copies`. It can land alongside phase 5, but it has to
land before the feature is released.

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
a different workspace prefix. The write is limited to two key families, `koto/children/` and the
`koto/child-links/` that vouch for it. It's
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
pointer for that child, or a delivery link for that session id, names the bundle's position, and the
key path agrees with the bundle. A copy failing the check is listed as unlinked: never counted as an
item, never shown as the child's, never deleted. Unlinked objects don't count toward the area's
fullness, which counts accepted copies only, so stray objects can't make the child's records refuse.
A stray object at the key a copy needs doesn't block it: the writer moves to the hash-suffixed key
described in Decision 1, and the copy is never left owed by a squat. A carried envelope's inner
levels are the carrier's claim. The reader checks the outer level against its own pointer and shows
the inner levels as vouched for by the carrier, never as checked by the reader. A person's answer
read from any copy shows as attested at most, never as verified.

**Who vouches for a child.** A session koto runs writes its own delivery link, as an anchor writes its
own children pointer when it opens, so a link proves no more than a pointer does and gives a forger
nothing new. koto links only under the session routing has just found responsible, and never from a
spool, so an edited spool can't make koto vouch for a session it names.

**Forged pointers, markers and moots.** A writer that can forge a children pointer, a delivery link, a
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
- No silent crash window. The order is spool, event, publish, so every record that exists or can be
  republished from its event already has its spool. A crash before the event leaves a spool the
  retry discards; a crash after it leaves an owed copy the next record, the check and ensure see.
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
- A successor waits only on a predecessor whose own start-copy was recorded as owed. A middle run
  made by a koto that had no start-copy recorded nothing, so its successor lists only that run's
  area, and entries still in an earlier run's area aren't copied. Only a line that crossed a koto
  version without the start-copy is affected.
- Two cases keep a predecessor until a person acts. If the host holding a successor's owed mark is
  gone, nothing retries that start-copy, and the predecessor stays kept until the same
  `koto init --supersede` is run again elsewhere or the predecessor is forced out. And a crash after
  the owed record and before the successor exists keeps the predecessor until `koto init
  --supersede` is run again, which creates the successor and finishes the copy.
- A predecessor fenced with neither the owed record nor the marker, whose successor doesn't exist,
  reads undecided until the same `koto init --supersede` is run again. An older koto's line from
  before the marker clears because its successor exists; one whose successor was since removed
  reads undecided too. That's rare, and it keeps rather than drops.
- Every keeper site must call the new orphaned-copy function, or one removal path will release a
  holder the others keep.
- Records written before the feature by a session that's already removed are gone, and a forced
  removal of a child whose copy was still owed loses that copy.
- The membership check stops a mis-aimed copy, not a holder of the bucket credentials, who could
  also write a child's state directly.
- A child whose record holds secret-shaped text, which could be written before, now has that record
  refused, since the copy writer checks the bundle with `typed::holds_secret` before it spools it.

### Mitigations

- The spool is small and local, the route's reads are bounded at 3 s each, and the put runs outside
  the lock, so the 6 s lock budget isn't stretched.
- The kept line names the blocked child and its responsible session, so an unreachable prefix shows
  up at removal rather than as a silent gap. `niwa --force` stays the way out.
- The item line comes before the run line and names who can act, and the pending list shows the
  `inherit` and `dismiss` commands for each item. Every extra read in the check is bounded, and an
  unreadable one answers exit 2, which keeps.
- The late answer is still recorded, shown with `late: true`, and names the new item, so nothing a
  person said is lost.
- The loser's leftover entries are counted nowhere and stay visible in history.
- The exact scan is the fallback when the `waits` row is missing, and the raiser's own path is kept
  while its item is open.
- A live session can adopt an unreached child through the existing adoption link, and ensure's
  stderr names each unreached child so a person can see why it's kept.
- The cap is checked before the first put, and the refusal names it.
- A test asserts that the judge, tick, sweep, cleanup and `needed` agree on one store.
- `koto decisions copies` shows each child's first-copy time and says when earlier records may be
  missing, and `backfill-copies` copies what a session's own store still holds.
- The secret refusal names the check and the field, so the child can rewrite the record without
  the secret.
- Per-prefix permissions remain the boundary against a hostile writer. The check is a consistency
  check, as koto's other checks are.
