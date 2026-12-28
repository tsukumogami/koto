---
schema: design/v1
status: Proposed
problem: |
  `koto session replace`, as designed for a session that stands alone,
  refuses any session with a running child, a parent, an open request leg,
  an open question, waiters, dispatched sessions, or an agent-session
  anchor that other work is addressed to. Those are exactly the sessions
  whose driver most often has to change: a coordinator with workers, a
  batch parent, a batch child, a run bound to a request. Today the only way
  to change their driver is `init --supersede`, which moves none of the
  ties: superseding a parent leaves its running child reporting to a fenced
  log, and superseding a child leaves its parent's batch waiting on a slot
  that never finishes (both reproduced on 0.57.2). koto needs replace to
  carry every live tie to the new session, with no result and no answer
  lost, on one host and, where it can be made safe, between two.
decision: |
  With the name kept, every tie another session records by name (children,
  waiters, dispatched sessions, a bound leg, questions to the session)
  moves to the successor the moment the seal lands, and the package copies
  the ties the source records itself before the seal. Readers keyed by an
  old id resolve it through the successor's absorbed list, confirmed at the
  tombstone's seal; a parent accepts a replaced child that way and
  re-registers it in its own log. The successor moves to the replacing
  caller's anchor, and its absorbed entry records the old anchor, the
  replacer and the lane of runs whose questions it now carries, so answers
  are stamped with the absorbed id that vouches for them. A holder fence
  refuses writes from an anchor that used to drive the session. The sealed
  source is a tombstone judged alone, its pin goes inert, and an unheld
  successor gets an idle clock. Catch-up rounds let a busy session seal.
  `--as`, `--from` and other hosts refuse, by name, the ties they can't
  carry, including a parent with a running child replaced from another host.
rationale: |
  koto already keys nearly every inbound tie by name, so keeping the name
  moves them without writing into any other session, and the seal stays the
  one commit point. Recording standing once, in the absorbed entry the seal
  vouches for, is what keeps answers counting across repeated replaces;
  koto#1023's history shows read-time judging drifts. Re-pointing peers'
  records, forwarding writes through the sealed source, keeping the anchor
  fixed, and a driver epoch or token were each weighed and rejected: they
  write other sessions' records, add a second commit, sort two holders by
  name, or refuse every person and script. Refusing what can't move between
  hosts writes nothing and loses no result, and the bucket has no liveness
  record that would make moving it safe.
upstream: docs/briefs/BRIEF-session-replace-live-tree.md
---

# DESIGN: Replacing a session inside a live tree

## Status

Proposed

## Context and Problem Statement

`docs/designs/current/DESIGN-session-replace.md` (koto#1043) gives koto a
`koto session replace` for a session that stands alone. It copies the
session's whole past into a successor with a new id, keeps the name by
default, puts the successor at a bucket prefix hashed from its own id, and
seals the old session with one conditional write: a `session_superseded`
fence marked `replaced: true`, appended at exactly the log version the
copy was cut from. The successor's header carries `absorbed`, a cumulative
list of every earlier id it stands for, so signed answers stay valid with
nothing rewritten. That design refuses every live tie by name
(`replace_not_alone`), because moving ties was left to a later design. This
is that design.

`docs/designs/current/DESIGN-parent-child-list.md` (koto#1034) is the other half
it builds on. A parent records each child in its own log
(`ChildRegistered`, with a session id the parent mints), reads its
uncollected children by name on each advance, checks each one's header id
against the registration, and appends its own `ChildCompleted`. A child's
terminal tick stops writing into its parent.

Neither design is implemented on `main` at `c664d5ac` (koto 0.57.2): there
is no `src/session/replace/` and no `child_registered` event anywhere in
`src/` or `koto-session-reader/src/` (read). This design is written against
both designs as merged, and its implementation waits for theirs.

Evidence labels used throughout: **reproduced** means run against koto
0.57.2 in a throwaway `HOME`, `KOTO_HOME` and `KOTO_WORKFLOWS_DIR`, on the
local backend, with every `KOTO_*` and `CLAUDE_*` variable removed from the
command's environment; **read** means seen in code at `c664d5ac` or in an
issue or pull request; **inferred** means concluded from those.

### What happens today

The only way to change a tied session's driver today is
`koto init NEW --supersede --continues OLD`. It fences OLD, creates NEW as
a root session, and copies only the `--carry` prefixes, never a `koto/`
key (read: `src/cli/init_supersede.rs:447-668`, `:465-475`, `:600-615`).
It moves no tie:

- **Superseding a parent with a running child** (reproduced). With `par`
  and `par.kid` created by `koto init --parent`, `koto init par2
  --supersede --continues par` reports `outcome: superseded` and says
  nothing about the child. When the child finishes, its terminal tick
  prints `failed to notify parent of child completion; deferring child
  cleanup ... session 'par' was superseded by 'par2'`, and
  `koto workflows --children par2` is empty. The child's notice is
  addressed to the parent by name, every log append refuses a fenced log,
  and the child is kept and retries on every later tick (read:
  `append_child_completed_to_parent`, `src/cli/mod.rs:5779-5825`;
  `refuse_if_fenced`, `src/engine/persistence/append.rs:193-207`;
  `parent_lacks_notice`, `src/cli/mod.rs:6139-6169`).
- **Superseding a running child** (reproduced). `koto init q.kid2
  --supersede --continues q.kid` succeeds, and `q.kid2` has no
  `parent_workflow`. Finishing `q.kid2` leaves the parent's children list
  showing only the fenced `q.kid` in state `work`, so the batch can never
  complete. `--supersede` can't be combined with `--parent` at all
  (read: `src/cli/mod.rs:2992-2998`), which is koto#676.
- **A bound request leg** is stranded. The leg pointer is a host-local
  sidecar `request-leg.toml` in the session directory, the request record
  lives under `<koto home>/requests/` and doesn't replicate, and `bind_leg`
  refuses a different child, with no verb to re-bind (read:
  `koto-session-reader/src/engine/leg_pointer.rs:56`,
  `src/engine/request_store/mod.rs:48-54`, `:1635-1640`). The
  `bound_superseded` flag (koto#932) only reports it.
- **Questions** follow supersede hops through read-time rules.
  `addressed_to` matches names from the holder's run predecessors, and
  koto#1009's `taken_over` works out again on every read whether a lane's
  successor stands for the anchor it took over (read:
  `koto-session-reader/src/decisions/questions.rs:372-400`;
  `src/decisions/chain.rs:569-666`). While reviewing koto#1023, the commit
  `57ed153de4` and its test
  `an_answer_from_the_successor_keeps_counting_after_another_hand_over`
  record an answer that stopped counting once its answerer was itself
  handed over, because "the rules are judged again on every read" (read).

### How each tie is recorded

Every tie a session has is recorded in one of three ways (read; the full
list is under Solution Architecture):

- **In the session itself**, so the copy carries it: its parent link
  (`parent_workflow`, `parent_session_id` in the header), its dispatched-by
  and held-by links and its pin (`koto/links/*` keys), its own waits (a
  `wait_recorded` event), the questions it raised (`koto/decisions/`), and
  its child registrations (in its log, once koto#1034's design is built).
- **In another session, by the replaced session's name**: a child's
  `parent_workflow`, a dispatched session's
  `koto/links/dispatched-by/<name>`, a waiter's wait items and the
  `koto/links/waited-by/<waiter>` link, a question's `session:<name>` or
  `anchor:<name>` recipient, an anchor's dispatcher record, pool holder
  and queue records, wake files (read: `src/session/links.rs:227-302`;
  `src/cli/wait.rs:780-908`;
  `koto-session-reader/src/decisions/body.rs:323-345`;
  `src/pool/store.rs:112-126`). Links also carry the peer's `session_id`
  as a hint, which retention turns into an edge to whatever session holds
  that id (read: `src/session/hierarchy/graph.rs:438-450`).
- **In another session or index, by the replaced session's id or bucket
  place**: answers and pass-ups under `koto/aimed/<raiser id>/`, the
  bucket's `koto-aimed/<id>/` index, an anchor's holds pointer
  (`ctx/koto/holds/<prefix>/<name>` with `holder_session_id`), a
  dispatcher's `koto/dispatched/` pointers, a `--needs-agent` child's
  `requested_by` and default `coordinator_of_record`, and telemetry's
  `parent_session_id` and `root_session_id` (read:
  `src/session/cloud.rs:197-236`; `src/session/anchor.rs:2080-2200`;
  the fleet read in `src/decisions/`, lines 736-805;
  `src/cli/session.rs:213-240`).

Some records also live only on one host: request records, the leg
pointer, wake files, pool records, the terminal index, background-run
locks and tick locks (read: `src/engine/request_store/mod.rs:48-54`;
`src/engine/wake_signal.rs:127-134`; `src/session/tick_lock.rs`;
`src/engine/background.rs:861-872`). Nothing in the bucket says a session
is running on another host: there is no lease and no "running" field, only
`summary.json`'s last pushing machine and `last_event_at` (read:
`src/session/summary.rs:63-86`).

### The gap

Replace keeps the name and changes the id and the bucket place. Records
keyed by name follow the name; records keyed by id or place don't, and
records on one host can't be reached from another. A live-tree replace has
to say, for each tie, which of those it is, what the successor has to hold
before the seal so the tie works the moment the seal lands, and what has
to happen afterwards. It has to keep every answer counting across any
number of replaces without judging an answerer's standing again on every
read. It has to stop a stale driver that still types the kept name. And it
has to refuse, by name, what it can't move between hosts.

### Scope

In: replacing a session that has running or finished children, a parent,
an open request leg it is bound to or a request it opened, questions it
raised or that are addressed to it or to the anchor holding it, waiters,
sessions it dispatched, a dispatcher, a pin, or an agent-session anchor
holding it; the order of writes around the seal; the reads that resolve an
old id or name to the live session; retention of the sealed source and the
successor; the case of a parent replaced from another host.

Out: replacing an anchor itself (`replace_source_is_anchor` stays); moving
running children to another host; delivering a leg's result across hosts
(koto#970); the version floor (koto#669); fork; deleting tombstones.

## Decision Drivers

1. **Nothing is lost.** Every child result, leg result and answer that
   would have reached the old session reaches the new one, and every
   answer that counted keeps counting after any number of later replaces.
2. **A session writes only its own records.** Replace writes the source's
   log at the seal and the successor's records. Beside the seal it keeps
   the stand-alone design's create-only packs marker, and on the session's
   host it removes the source's host-local `request-leg.toml` sidecar,
   which nothing else reads once the seal lands. The one other write into
   the source's log is allowed only under `--as` or `--from`, before the
   cut: the `ChildCompleted` events the source's own next advance would
   have written anyway. It doesn't rewrite a
   child's header, a dispatched session's links or another session's
   answers, which may be running, on another host, or under another
   agent's control.
3. **One commit point.** The seal stays the single conditional write that
   decides a replace. Ties don't add a second commit or a lock that spans
   hosts.
4. **Standing is fixed when it's written.** Whether a session may answer,
   pass up or carry a question is decided from records that don't change
   later, not from whichever run happens to be newest at read time.
5. **Readers resolve, never guess.** Any read that meets an old id or the
   old place resolves it to the live session through a record the seal
   vouches for, at a bounded cost.
6. **Refuse what can't move.** A tie that lives only on another host, or
   that the chosen options can't carry, refuses the replace with the tie
   named and nothing written.
7. **A sealed session neither keeps nor is kept.** The sealed source holds
   no tree alive and isn't held by one, a pin stays only on the successor,
   and a successor nobody holds still has a retention clock.
8. **Same command, same result** on one host and between two, wherever
   the tie allows it.
9. **Cost follows what moves.** A tie adds requests in proportion to the
   records it has, not to the size of the store; a replace of a session
   with thousands of keys can finish while its tree keeps working.
10. **No compatibility period.** koto commands are used only by this
    workspace; the version floor (koto#669) keeps older builds off a
    sealed store.

## Considered Options

### Decision 1: How each live tie reaches the successor, and what replace refuses

The stand-alone design keeps the name by default, gives the successor a new
id and a bucket prefix hashed from it, and seals the source with one
conditional write. Here the question is where each tie comes from: the
package copied before the seal, the name moving at the seal, or readers
resolving an old id or place after it. A second question is what replace
refuses under `--as NEW`, under `--from WORKSPACE`, and from a host that
lacks a tie's host-local records.

Nearly every inbound tie names the source by name (read): a child's
`parent_workflow`, wait items and `waited-by/<waiter>` links
(`src/cli/wait.rs:855-907`), `dispatched-by/<name>` links
(`src/session/links.rs:227-302`), `session:<name>` recipients, a leg's
`bound_child` (`src/engine/request_store/mod.rs:1633-1638`) and wake ring
principals (`src/engine/wake_signal.rs:197-215`). The id- and place-keyed
ones are fewer: the aimed areas, an anchor's holds pointer, a dispatcher's
`koto/dispatched/` pointers, a parent's `ChildRegistered.session_id`, a
child's `parent_session_id`, the `requested_by` and `coordinator_of_record`
ids, and the `session_id` hints on links. A cross-host rewrite of a running
session's header is undone by that session's next push, because the
bucket compares logs by events only (read:
`src/session/state_log.rs:53-74`, `src/session/cloud.rs:2466-2482`).

Key assumptions:

- Every id-keyed reader takes "a session's own ids are its header id plus
  its absorbed ids, vouched for by a replaced fence whose `by_session_id`
  is the header id" (Decision 3 adopts this).
- Machine names are stable per host. A renamed host reads as another
  host, and replace refuses, which is safe.

#### Chosen: the name carries inbound ties, the package carries what the source records, readers resolve ids, and `--as`, `--from` and other hosts refuse what they can't carry

With the name kept, every inbound tie keyed by name moves at the seal,
because the name now resolves to the successor. Nothing in another session
is rewritten. The package carries the outbound ties the source records
itself: its log (so its `ChildRegistered` events, waits, pool events and
`dispatch_epoch`), every `koto/links/*` key, its decisions, and the header
fields `parent_workflow`, `parent_session_id`, `root_session_id`,
`needs_agent`, `dispatch_epoch`, `requested_by` and
`coordinator_of_record`, verbatim. On the replacing host a bound leg's
`request-leg.toml` is copied into the successor's directory, once the
request record shows the leg open, bound to the name and, for a
dispatched child, at the same epoch.

Readers keyed by id accept the header id or a vouched absorbed id. A
parent meeting a replaced child accepts the new header id when the
registered id is among the child's vouched absorbed ids, then appends a
re-registration to its own log (`child_registered` with the new id and
`replaces: <old id>`), so later advances check the new id. That's a
record in the parent's own log, written by the parent.

`--as NEW` and `--from` carry outbound ties only. After collecting
finished children before the cut, they refuse `replace_not_alone` for
each live inbound tie, by name: a running child, a parent, a bound leg,
waiters, live dispatched sessions or an anchor whose dispatcher record
names the source, open `session:<name>` questions, and requests the
source opened. `--as` also refuses the source's own current wait and its
reports pointer, because both have a name-keyed record in a peer.

A replace runs "on the session's host" when the source log's producing
machine is this host. The replace event records its machine, so the
producing machine moves with each replace. On every host, replace refuses
a tie whose bucket-visible witness points at a host-local record this
host lacks. Those witnesses are `summary.json`'s `is_request_leg`, a
`via: leg` link in the source or naming it, and a `needs_agent` header.
From another host it also refuses any `needs_agent` source until two new
own-log events exist, a pool hold or queue, and a parent with a running
child, naming each child and the host it runs on.

#### Alternatives Considered

**Re-point inbound records** (rewrite children's headers as move-aside
does, rewrite dispatched-by links, re-bind legs with a request event).
Rejected: it writes other sessions' records and adds partial states
outside the seal. Between hosts, the running child's next push silently
undoes the rewrite, so it buys nothing over refusing.

**The sealed source forwards** (writers follow the fence after a typed
refusal, and readers trust a replaced seal as a pointer). Rejected for
now. Once the parent-child list exists, only answer delivery and
cleanup's collection still write into a replaced session, and both can
resolve first and then write. Carrying live children and waiters under
`--as` this way would teach about fifteen name-keyed readers a second
resolution path, in the one mode where the old name is most likely still
typed.

**Seal-vouched re-binds for `--as`** (a `legs` list in the seal body
that the request store honours on its own host, plus a parent that
follows a seal to the new name). Deferred, not rejected. It's additive,
and it changes no record the chosen option writes.

### Decision 2: The order of writes around the seal, re-runs, and sealing a busy session

The stand-alone order is: attempt record, cut at log ETag E, copy, pending
successor log, seal with If-Match E, packs marker, late decision carry,
root forward, release. A re-run keeps its successor id only when the cut
hasn't moved, and an attempt is deleted once the source passes its cut.
koto#745 reports 28 minutes to copy about 2,500 files (3 MB). The code
explains why: one GET per key in chunks of 8, then a serial PUT loop
(read: `src/session/cloud.rs:9490-9495`, `:9706-9716`). A live-tree source
is the session whose driver keeps ticking, so under those rules it may
never seal.

What moves the cut (read): the source's own driver, and rarely a peer: a
new waiter's first `waited-by` link, `session link --dispatched-by`, a
second driver's held-by link, and, once the parent-child list exists, a
`--parent` creation or a child's cleanup. Every key changed after a cut
is named by the log tail (`context_added`, `context_removed`,
`context_cleared`, transition assignments).

Key assumptions:

- An agent driver pauses for seconds to minutes between ticks, so a final
  round of 6 to 9 requests fits between two ticks. Nothing measures this.
  If it's wrong, replace refuses `replace_source_busy` and keeps its
  attempt, and nothing is lost.
- A killed run's in-flight uploads land before the next run on that
  machine takes the lock and verifies.
- Bucket listings are strongly consistent, and a single-part upload's
  ETag is the MD5 of its body, as the stand-alone design assumes.

#### Chosen: one successor id per machine and options across moved cuts, catch-up rounds to the seal, deletion only for permanent reasons, and every write after the seal either completion or a verified index

The run keeps its successor id across moved cuts on the same machine
with the same options. After the bulk copy (with the PUTs run eight at a
time instead of serially), catch-up rounds copy only what changed: the
events after the last round's `through_seq`, plus one listing of
`ctx/koto/` and one of `koto-aimed/<id>/` per own id. The final round
takes the source's tick, state and manifest locks without blocking on a
host that holds the source's mirror, then puts the last delta and the
pending successor log, verifies with one listing against the package
index, and seals. If the seal gets a 412 from anything other than the run
itself, another round starts. If `--wait` runs out, the replace refuses
`replace_source_busy`, keeps the attempt, and prints
`koto session replace <N>` as the next step.

Everything a tie needs at the instant of the seal is in the successor
before it. Between the seal and release come the packs marker, the late
carries, the host-local moves, and the root forward. The successor is
still pending throughout, so a crash shows "replace in progress", never
a wrong answer. Waiters are rung only after release, and then the
attempt records are deleted. Another host deletes an unsealed attempt
only for a permanent reason: the source was sealed by another attempt,
revoked, migrated or removed.

#### Alternatives Considered

**Stand-alone order and resume, unchanged.** Rejected: every moved cut
means a new id and a full re-copy, so a busy source may never seal.

**A new id per cut, with server-side copies from the last attempt's
place.** Rejected: it still costs one request per object per try, and
koto has no server-side copy path.

**Content-addressed successor parts shared across attempts.** Rejected:
it changes the by-name key format every reader uses, for a problem a
change to the deletion rule solves.

**Freeze writes on the source while a replace is pending.** Rejected:
it's a second commit point and, across hosts, a lock. A dead replace
would freeze the session unless the freeze were leased.

### Decision 3: Anchors, standing to answer, resolving old ids, and the stale agent session's pending read

A replace moves run W, held by the old agent session's anchor A1, to a
successor W' driven by a new agent session whose anchor is A2. Workers
sit under A1, held by it or as worker anchors whose dispatcher record
names A1, and they address their questions to `anchor:A1` by name. Today
the only way a successor stands for an old anchor is koto#1009's
`taken_over`, worked out again on every read (read:
`src/decisions/chain.rs:569-666`). Open PR koto#1023, owned by another
work lane, adds `Takeovers{now, once}` and a `stood_for` stamp. Both are
still rebuilt from the local store on each read, and its own commit
`57ed153de4` records an answer that stopped counting once its answerer
was handed over again. A replace seal is neither a supersede marker nor
a `continues` link, so neither of those sees a replace successor.

Other facts (read): a carry written from W' while A2 holds it reads as
`writer_not_allowed`. `open --at A1` has no field that can say a session
moved. The fleet read drops a body whose id isn't the holder's header id
(PR tip, `src/decisions/`, lines 1822-1824). `raiser_ended` counts only a
cancelled workflow or a closed anchor. Wakes for `anchor:A1` go to A1's
own `-sN` family and are written only on the local host.

Key assumptions:

- Decision 4's refusal runs in `koto next` before `hold_from_tick`, and in
  `koto init` before `point_from_env` and `hold_after_init`, so a stale tick
  never links A1 into W'.
- Every sealed log is kept for good, as the stand-alone design says and
  Decision 5 keeps.
- Nothing here depends on koto#1023 merging. If it merges, its stamps
  keep their meaning on the supersede path.
- Nothing here was reproduced. The sandbox strips `KOTO_ANCHOR`, so all
  of it was read in code at `c664d5ac` and at koto#1023's tip.

#### Chosen: the successor moves to the caller's anchor; the absorbed entry records the carried address and its lane; stamps name the absorbed id that vouches for them; the seal authorises and the absorbed list finds

W' is held by A2 under #1039's workspace rule. The new agent's first tick
would write that link anyway (read: `src/session/anchor.rs:2016-2051`).
Before the seal, replace writes into W''s absorbed entry for W:
`held_by: A1`, `replaced_by: {anchor: A2, actor}`, and the lane. The lane
lists each member's name, id and tie to A1. Its members are W, everything
below W, sessions dispatched by a lane member, and the worker anchors
whose dispatcher record names A1, with the runs they hold. The entry is
written once and copied verbatim on every later replace, and the seal
vouches for it.

From the seal on, the live holder of W carries `anchor:A1` for every
question raised in the lane. An answer, pass-up or carry accepted only
through that carry is stamped
`stood_for: {anchor: A1, through: <absorbed id>}`. A read and a write make
the same check against records that never change:

- the holder's own ids include the writer and `through`;
- the `through` entry names A1 and lists the raiser;
- each seal after `through` names the next id with a matching digest.

So an answer keeps counting after W' is replaced again, read from the top
or from the last session, and after A1 gets a live run again.

A sealed run reads as handed over: neither live nor ended. It never sets
`raiser_ended`. The questions W raised list once, beside W', with their
raiser shown alive while W' lives.

To resolve an old id, a reader that already has a candidate by name looks
up the id in the live header's absorbed list, then confirms it at the
tombstone's seal. A bare id starts at the tombstone. `open --at A1` and
the owner read gain a `moved` list, built from A1's holds pointers, which
says the session was replaced, by which session, and who holds it now.

#### Alternatives Considered

**Fold replace into koto#1023's `Takeovers{now, once}`.** Rejected:
both are rebuilt from the local store on every read, so a stamped answer
can count on one host and not on another. `now` would also let a stale
agent's `koto init` under A1 switch off the successor's standing.

**Keep the anchor fixed, with W' still held by A1.** Rejected: it doesn't
stay fixed. The new agent's first tick adds a held-by link to A2, and
which holder a reader picks then depends on how the two anchor names sort
(read: `src/decisions/route.rs:133-149`). The stale agent would also keep
full standing.

**Write a forward record or hint into A1.** Rejected: it writes another
session's record and adds a second write after the seal. Every writer
into an anchor refuses an anchor that isn't in the local store (read:
`src/session/fleet/record.rs:274-294`), so it fails between hosts.

**Read-time judgment only.** Rejected: koto#1023's own history shows
answers stop counting under it.

**Trust the absorbed claim without reading the seal.** Rejected: since
tombstones are kept for good, the stand-alone design's claim rule always
requires the seal check. Without it, a planted header could capture A1's
address.

### Decision 4: Stopping a stale driver when the name is kept

The stand-alone design stops two stale writers. One is a process that read
the old header before the seal, which records the header id at first read
and refuses a different one under its lock. The other is a stale or older
host, stopped by the seal and the new prefix. It doesn't stop an old
agent that starts a fresh command typing the kept name, because the name
now resolves to the successor. A coordinator has to keep its name, so
`--as NEW` doesn't help there.

koto already fences a displaced writer from the header line it reads on
every write path: the rebind fence (read:
`src/session/fence_state.rs:177-204`). Every agent that ran with
`KOTO_ANCHOR` set has left a held-by link naming its anchor.

Key assumptions:

- An anchor's chain of earlier anchors, which `/clear` and resume record
  (read: `src/session/anchor.rs:1183-1200`), can be read from the local
  store.
- Background processes inherit the agent's `KOTO_ANCHOR` (inferred), so
  a stale agent's leftover loops are fenced with it.

#### Chosen: a holder fence read from the successor's absorbed entries and the caller's `KOTO_ANCHOR`

Every writing command checks the caller at the header read it already
makes, next to the rebind fence, and for `koto next` before
`hold_from_tick`. The current holder is the newest absorbed entry's
`replaced_by.anchor`. The past holders are every `held_by` anchor across
all absorbed entries.

- A caller with no `KOTO_ANCHOR` is allowed.
- The current holder is allowed. That covers the agent replacing its own
  session, because the current holder wins over a past one.
- For any other anchor, koto walks that anchor's earlier anchors, nearest
  first, and the first match decides. The current holder is allowed,
  which is the new driver after a `/clear`. A past holder is refused with
  `replace_stale_driver`, naming who took the session over and when.
- An anchor that matches neither is allowed. It's a third agent, not a
  stale one.

Reads are never fenced, and neither is `koto session replace`, the
deliberate way to take a session back.

#### Alternatives Considered

**A driver epoch on every write.** Rejected: callers rebuild the name
and have no epoch to present. A missing flag would have to count as a
mismatch, which refuses every person, script and skill.

**A token the new driver presents.** Rejected: agent shells don't keep
environment between calls, and a stale agent presents nothing either, so
the token either refuses everyone or stops nobody.

**An allowlist of harness session ids.** Rejected: the id is absent
outside Claude Code and changes on `/clear`, so the new driver would fence
itself out.

**No fence, with `--as NEW` whenever the old driver might run.**
Rejected: a coordinator's name is its address.

### Decision 5: Retention, pins, an unheld successor, and delegate attribution

Retention keeps a connected component while any member is alive (read:
`src/session/hierarchy.rs:18-32`). Edges include a hint edge from every
link whose `session_id` matches a session's header id (read:
`src/session/hierarchy/graph.rs:438-450`). That would join the tombstone
at `N_r<k>`, which still has the old id, to the successor's live tree. A
carried pin leaves a pin record in the source, and only a cloud migrated
source's pin is inert today (read: `src/session/pin.rs:1196-1206`). A
running koto session is alive with no clock (read:
`src/session/hierarchy/judge.rs:827-841`). So a successor moved from a
bare shell, with no anchor, would be kept forever. On the leg side,
`different_driver` compares harness ids (read:
`src/engine/request_store/view.rs:137-145`). The harness always differs
after a replace, so that comparison can't tell the delegate's own replace
from a stranger's.

Key assumptions:

- An anchor's `/clear` or resume successor counts as the same agent
  session.
- The seal's `by_session_id`, confirmed by the successor's absorbed entry,
  identifies which successor absorbed the source.

#### Chosen: an isolated tombstone with its own clock, an idle clock on replace successors, and attribution stamped when the result is written

A session whose log ends in a replaced seal joins nothing. Its own
links, lineage and aimed records add no edge. Its old id maps to the
successor that absorbed it, and a name naming it resolves to that
successor. Unlike a migrated session it keeps its own stop: close kind
`Replaced` at the seal. Once `retention.keep` has passed, prune removes
its bulk and leaves the tombstone (sealed log and packs marker) for good.

The pin travels to the successor verbatim. A rule keyed on the seal makes
the source's pin record inert on every backend, checked both in
`guard_removal` and in the graph's pin fact. `unpin` on the tombstone
refuses and names the successor, so only an unpin of the successor
releases the pin.

A running session whose absorbed list holds a `replaced` entry is alive
only until its last event plus `retention.idle_period`. That's the clock
and the 7-day default an unobserved anchor already uses (read:
`judge.rs:922-927`). A held successor, including one in another
workspace, stays in its live anchor's component and is kept by it.

When a successor promotes a bound leg's result, the result event records
the absorbed `replaced` entries written since the bind, with one verdict
fixed when it's written:

- `delegate`: each entry's `replaced_by` anchor, or one of its family,
  is among that entry's `held_by`.
- `dispatcher`: the replacer is the leg's binder or the source's
  dispatcher at the cut.
- `other`: anything else.

#### Alternatives Considered

**Treat the tombstone as migrated.** Rejected: that drops the source's
own stop and ties its removal to the successor. The stand-alone design
rejected it for the same reason.

**Clean up after the seal** (remove the source's pin record and links,
and write the attribution into the request record). Rejected: these are
writes to the source after the commit point and to another record, and
on cloud a failed cleanup would leave the tombstone pinned forever.

**An idle clock for every unheld running session.** Rejected for this
design: it changes retention for every bare-shell workflow nobody
replaced. It's worth an issue of its own.

**Attribution worked out at read time.** Rejected: it judges standing
again on every read, and it stops answering once the successor is
removed, while the request record outlives it.

### Decision 6: Bounding the recorded lane

Writing Solution Architecture made one more choice that could have gone
another way: what to do when the lane recorded at the cut is very large.
The lane lives in the successor's header, which every write reads, and
the stand-alone design caps that header's size.

#### Chosen: cap the lane at 1,024 entries and refuse beyond it

Replace refuses `replace_lane_too_large` with the count, and writes
nothing. A coordinator's lane is inferred to be tens of entries, so the
cap only stops a runaway tree. It never truncates a lane that the
standing check would later rely on.

#### Alternatives Considered

**No cap.** Rejected: the header is read on every write, and an
unbounded list makes every tick pay for the largest tree ever replaced.

**Store the lane outside the header, in the successor's context.**
Rejected: the standing check then needs one more read per question, and
the lane would no longer sit in the one object the seal vouches for.

## Decision Outcome

The first five decisions rest on one idea; the sixth bounds a size. A replace with the name kept moves
every tie keyed by name at the moment the seal lands. Everything else
the successor needs is copied into it before the seal, or recorded in its
absorbed list, which is written once and vouched for by the seal. Ties
keyed by id or place are resolved by readers through that list and the
kept tombstone, so replace writes nothing into any other session.

The decisions depend on each other in four places:

- Decision 3 records who held the session and who replaced it, plus the
  lane of runs whose questions move with it.
- Decision 4 reads those fields to stop a stale agent before its tick
  can link itself back in.
- Decision 5 reads them to attribute a delegate's result, and to give an
  unheld successor a clock.
- Decision 2 puts every one of those records in the successor before the
  seal, so a tie works the instant the seal lands. After the seal come
  only completion steps, done while the successor is still pending, and
  hints whose absence costs a hop.

Cross-validation turned up no contradiction that needed a decision
rerun. Four assumptions were reconciled:

- `--as` and `--from` collect finished children before the cut, which
  Decision 2's default form doesn't need. Driver 2 now allows that one
  write.
- Decision 3 wanted a refusal when the old anchor is shared, and Decision
  1 has none. It's narrowed to the one case where ownership is ambiguous:
  the old anchor holds a live run outside W's tree and also has worker
  anchors, so it can't be told which coordinator those workers serve.
  Replace refuses `replace_anchor_shared` and names that run.
- The absorbed entry's `replaced_by`, which the stand-alone design leaves
  unshaped, becomes `{anchor, actor}`: the caller's `KOTO_ANCHOR`, or
  null, and who ran the command.
- A holds pointer is overwritten only when the anchor is the same (a
  restart). Under a new anchor, A1's pointer stays as it was and names
  the old id, and that's the record the `moved` list reads.

### What a reader sees

A whole tree isn't replaced as a unit, so each session's takeover lands
on its own. A session's replace has landed when its successor is released
(`schema_version` set back from the pending sentinel). Until then the name
reads "replace in progress". Afterwards the reads show it:

- `koto status N` reports `replaced: {from, at, by}` from the absorbed
  list.
- The tombstone's status reads close kind `Replaced` with its successor.
- `open --at <old anchor>` lists the session under `moved`.

`koto session replace` prints the same three facts on success. A
coordinator replacing itself and then its workers one by one sees each
land the same way.

### The precedent read

`decisions precedent --chain` gets no new hop for a replace. Its chain
walk follows the dispatcher edges `origin::above` reports, plus supersede
successions (read: `src/decisions/precedent.rs:47-85`). It doesn't follow
replace seals, because a replace successor already holds the old
session's answers: the package copied them. The one change is that its
raiser match by session id accepts the holder's vouched absorbed ids, so
an answer to a question the old session raised keeps counting.

### Questions this design settles, and the ones it leaves open

- **Can running children move hosts with their parent?** Not here. A
  parent with a running child is refused from another host, and the child
  is named. What would change this is a liveness record in the bucket that
  one host can trust about another: a lease, or a running field with an
  expiry. koto has neither (read: `src/session/summary.rs:63-86`). A
  design that adds one decides whether children can move.
- **How does a leg's result reach another host?** Still open. Request
  records and leg pointers live on one host, so a leg-bound source is
  refused from any host that lacks them. koto#970 decides this.
- **Does replacing a parent re-home its children, or does each child need
  its own replace?** Neither. Children reach their parent by name, so
  nothing re-homes. A child needs its own replace only when its own driver
  changes.
- **Where does a reader see that a takeover has landed?** At each
  session's release, through the reads above.
- **Is a session moved from a bare shell, held by no agent session, still
  never kept forever?** It isn't kept forever. It gets the idle clock
  (Decision 5).
- **What does copying cost for a coordinator's record of about 2,500
  keys?** One bulk copy: about 2,500 GETs in chunks of 8 and 2,500 PUTs
  eight at a time. Inferred: at 50 to 250 ms a request that's roughly 30
  seconds to 2.5 minutes, against the 28 minutes koto#745 reports for the
  serial loop. Then come catch-up rounds of about 6 to 9 requests plus
  whatever changed. Nothing here was measured. The first implementation
  phase records the real figure.
- **How is a stale coordinator stopped when the new one takes its name?**
  By the holder fence (Decision 4). A stale process with no `KOTO_ANCHOR`
  isn't stopped, as Consequences says.
- **How do pins and the agent session's link move?** Pins travel to the
  successor, and the source's pin goes inert by the seal. The held-by link
  is settled to the caller's anchor.
- **Does the anchor move, or stay fixed across a hand-over, and who
  carries it?** The successor moves to the new anchor. The old anchor
  stays where it is, untouched. Its address is carried by whoever holds
  the successor, for the lane recorded at the cut.
- **How does a read turn a raiser's or addressee's old id into the live
  session?** It looks the id up in the absorbed list and confirms it at
  the tombstone's seal. A bare id starts at the tombstone.
- **Can a seal read as the session having ended?** No. A sealed run is
  "handed over", a third class that never sets `raiser_ended` or any other
  ended reading. Retention's `Replaced` stop is a separate reader.

## Solution Architecture

### Overview

This design extends `koto session replace` from the stand-alone design
rather than adding a command. Its refusal `replace_not_alone` stops
applying to ties this design carries. The `ties` array keeps its shape,
but only for ties the design still refuses. The changes fall in four
places:

- what the package copies;
- what the absorbed entry records;
- how a handful of readers resolve old ids;
- what retention and the write paths check.

No record in another session is written.

### Every tie, and how it reaches the successor

The table is for the default form, with the name kept. "Name" means the
tie moves at the seal because the name now resolves to the successor.
"Package" means it is copied before the seal. "Reader" means a reader
resolves an old id or place after it.

| Tie | Recorded where, keyed by | How it reaches the successor |
|-----|--------------------------|------------------------------|
| Registered children | the source's log, `ChildRegistered` | Package (the log). The successor collects them by name on its first advance |
| A running child's link to it | the child's header `parent_workflow` (name) | Name |
| A child's `parent_session_id` | the child's header (id) | Reader: the parent's own ids include it |
| Its own parent link | its header `parent_workflow`, `parent_session_id` | Package (header fields) |
| Its slot in its parent | the parent's `ChildRegistered` (id) | Reader. The parent accepts it through absorbed and re-registers it |
| A bound leg | request record `bound_child` (name), host-local `request-leg.toml` | Name, plus Package on this host (the pointer file). Refused where the request record isn't local |
| Requests it opened | request record on this host | Name (requester principal) on this host. From another host they can't be seen, so the refusal output names them as a gap |
| `requested_by`, `coordinator_of_record` | a `needs_agent` child's header (id) | Reader (wake and discovery accept vouched ids) |
| Waiters on it | waiter's items and `waited-by/<waiter>` link (name) | Name. Rung after release |
| Its own wait | its log, `wait_recorded` | Package |
| Sessions it dispatched | their `dispatched-by/<name>` link (name), its `koto/dispatched/` pointers (cloud, id-checked) | Name. Package copies the pointers into the successor's area. Reader accepts the vouched id |
| Its dispatcher | its `dispatched-by` link, or an anchor's dispatcher record | Package (link) |
| Questions it raised | its `koto/decisions/` | Package. Readers match the raiser by vouched id |
| Answers aimed at it | `koto/aimed/<raiser id>/`, `koto-aimed/<id>/` | Package (copies), late carry after the seal |
| Questions to `session:<name>` | the question body (name) | Name |
| Questions to `anchor:<old>` | the question body (name) | Recorded lane in the absorbed entry (Decision 3) |
| Holding anchor | `koto/links/held-by/<anchor>` in it, holds pointer under the anchor | Settled to the caller's anchor; the old anchor's pointer is read for `moved` |
| Pin | `koto/links/pin` in it | Package. The source's pin goes inert by the seal |
| Pool hold or queue | pool records on this host (name) | Name on this host. Refused from another host |
| Wake files | this host (name) | Name. Rung after release |
| Telemetry ids | `parent_session_id`, `root_session_id` | Not resolved; reporting shows two ids for one run |

Under `--as NEW` and `--from WORKSPACE`, every "Name" row is a refusal
while the tie is live. The source's own wait and its reports pointer are
refused under `--as` too.

### Components

- **Tie survey** (new, `src/session/replace/ties.rs`). It runs before the
  attempt record. It lists the source's ties from its own log and links,
  the host-local stores, and the bucket witnesses (`summary.json`, link
  `via` values, the `needs_agent` header). It returns two things: what to
  carry, and what to refuse. It also decides "on the session's host" from
  the producing machine. One survey feeds the refusal output, the package
  plan and the lane.
- **Package** (extended). It adds the header fields listed above, the
  leg pointer on this host, the cloud `koto/dispatched/` pointers
  re-keyed under the successor's prefix, and the lane.
- **Catch-up copier** (new, inside the cloud copy path). It builds the
  log-tail delta, runs the listings, puts changed parts eight at a time,
  and takes the final round's non-blocking locks.
- **Resolver** (new, `src/session/resolve.rs`). It's the one function
  readers call to turn `(name, id)` or a bare id into the live session.
  It takes the id's absorbed entry in the live header at that name first,
  then confirms it at the tombstone's seal. For a bare id it starts at the
  tombstone: in the cloud, `H(id)/N` or the root, and locally `N_r*`, or
  the move-aside name the local absorbed entry records. It shares its
  first steps with koto#1035's home lookup. A recorded prefix wins. When
  there's no local copy it takes the same step as `check_located_with`
  (`src/session/cloud.rs:1063-1118`), then confirms the session id. The
  resolved home is memoised for the process. If koto#1035 merges first,
  this resolver calls its lookup instead of copying it.
- **Standing check** (new, `src/decisions/`). This is the `through` check
  of Decision 3. It's called from `addressed_entry`, `judge_closing`,
  `walk`, `lifecycle_rule` and the three writer sites koto#1023 stamps.
- **Pending reads** (extended, `src/decisions/`). Builds the `moved`
  list for `open --at` and the owner read from the old anchor's holds
  pointers through the resolver, and makes `ring_addressee` walk those
  pointers before the anchor's family.
- **Status read** (extended, `src/cli/`). `koto status` reports
  `replaced` from the absorbed list, and on a tombstone the `Replaced`
  close kind with its successor.
- **Leg events** (new, the request commands). `koto request bind`,
  `attach` and `init --koto-leg` append `leg_bound` to the session's own
  log, and `koto request create` appends `request_opened`, so a host
  without the request store can see a session's legs and requests.
- **Holder fence** (new, next to `src/session/fence_state.rs`). This is
  Decision 4's check. It's called at each site the rebind fence is called
  from.
- **Retention** (extended, `src/session/hierarchy/`). `Graph::scan` marks
  sealed sessions. `by_id` and `resolve()` map them to their successors.
  Both pin readers learn the seal-based inert rule, and `unpin` on a
  tombstone refuses naming the successor.
  `inspect_koto_session` gains the idle clock for replace successors.
- **Parent collection** (extended, the parent-child list's advance). It
  accepts a replaced child through the resolver and appends the
  re-registration.
- **Leg promotion** (extended, `finish_terminal_tick`). It skips
  promotion when the session's own-log append was refused as superseded,
  or when the log under the lock holds a replaced fence.

### Key Interfaces

The absorbed entry gains three fields. Everything else in it is as the
stand-alone design has it.

```json
{
  "name": "coordinate-x",
  "session_id": "2b1c...",
  "kind": "replaced",
  "held_by": ["anchor-a1"],
  "replaced_by": {"anchor": "anchor-a2", "actor": "agent"},
  "moved_aside_as": "coordinate-x_r1",
  "lane": [
    {"name": "coordinate-x", "session_id": "2b1c...", "tie": "self"},
    {"name": "coordinate-x.task-a", "session_id": "9e0f...", "tie": "below"},
    {"name": "anchor-w7", "session_id": "51aa...", "tie": "dispatched_by_anchor"}
  ]
}
```

`replaced_by.anchor` is null when the replace ran with no `KOTO_ANCHOR`.
`moved_aside_as` is present only on the local backend. The lane holds at
most 1,024 entries. A longer lane refuses `replace_lane_too_large`, which
names the count. Inferred: a coordinator's lane is tens of entries.

A carried answer, pass-up or carry is stamped with
`stood_for: {anchor: "anchor-a1", through: "2b1c..."}`. The koto#1023
string form `anchor:<a>` keeps its meaning on the supersede path.

The parent re-registers a replaced child with this event:

```json
{"type": "child_registered", "payload": {"session_id": "<new id>",
  "name": "coordinate-x.task-a", "task_name": "task-a", "epoch": 3,
  "replaces": "<old id>"}}
```

The two leg events, appended to the session's own log:

```json
{"type": "leg_bound", "payload": {"request_id": "r-41c2", "leg": "review",
  "epoch": 2, "via": "bind"}}
{"type": "request_opened", "payload": {"request_id": "r-41c2",
  "legs": ["review", "fix"]}}
```

`via` is `bind`, `attach` or `init`. A session with `needs_agent` set and
neither event is refused from any other host, as now.

The replace event (`session_superseded` with `replaced: true`) gains a
`machine` field, and the producing machine is read from it. A leg's
result event gains `replaced_through`, the absorbed `replaced` entries
since the bind. It also gains `attribution`, one of `delegate`,
`dispatcher` or `other`. The request view shows `replaced_by_other: true`
only for `other`.

`koto decisions open --at <anchor>` and the owner read gain a `moved`
list. Each entry is `{session, session_id, replaced_by,
replaced_by_session_id, now_held_by, carries, lane_size, at}`. It names
the session and its successor but not the lane's members, so the stale
holder learns where its session went, not the shape of the new tree.

`koto status` gains `replaced: {from, at, by}`.

These refusals are new. Each exits 2 with its tie named:
`replace_stale_driver` (from a write, not from replace),
`replace_source_busy`, `replace_anchor_shared`, `replace_lane_too_large`,
and `replace_tie_elsewhere` (a tie whose host-local record is on another
host, naming the tie and that host). `replace_not_alone` keeps its name
for the ties still refused. Its `ties` array gains `host` for each entry
and a `gaps` list. One gap is always present: requests the source opened
with no bound leg can't be seen from another host.

### Data Flow

The order for one replace, default form:

1. **Survey.** Refuse anything the survey can't carry, writing nothing.
   Under `--as` or `--from`, first collect finished children under the
   source's tick lock, before the cut.
2. **Attempt record**, create-only, naming the successor id, its place,
   the options digest and the machine.
3. **Bulk copy** at the first cut, with the PUTs run eight at a time.
   This includes the lane, the header fields, the leg pointer copied into
   the successor's directory, the re-keyed dispatched pointers, and the
   name-index entry.
4. **Catch-up rounds**, until a round's delta is a handful of keys or
   `--wait` runs out.
5. **Final round.** Take the non-blocking locks, put the last delta and
   the pending successor log, and verify with one listing. Under `--as`
   or `--from`, run the survey's peer listing again, because a peer tie
   such as another session's new `dispatched-by` link doesn't move the
   source's ETag; a tie that appeared refuses. Then seal with If-Match.
6. **Packs marker** on the source.
7. **Late carry** of decisions and aimed records.
8. **Host-local moves.** Remove the source's `request-leg.toml`. Pool
   and wake records are keyed by name and need no move (read:
   `src/pool/store.rs:112-126`, `src/engine/wake_signal.rs:197-215`).
9. **Root forward**, on a second or later replace.
10. **Release.**
11. **Ring waiters** by name, from the copied `waited-by` links.
12. **Delete attempt records.**

From step 5 onward a re-run on any host finishes the steps from the
fence. Host-local steps run only where those records live.

### Scenarios

Each scenario below is the expected behaviour once this design is
built. It's inferred from the decisions. Facts about today's code are labelled where
they appear above.

- **Replace a parent while a child runs.** The successor carries the
  parent's `ChildRegistered` events. The child finishes and stops its own
  tick. It doesn't write to the parent, which is the parent-child list's
  rule. The successor's next advance reads the child by its registered
  name, checks the header id against the registration, and appends
  `ChildCompleted`. The result is in the successor's log.
- **Replace a running child.** The successor carries `parent_workflow`
  and `parent_session_id`. When the parent advances, the header id at the
  registered name differs from the registration. The resolver finds the
  registered id in the child's absorbed list behind a seal that names
  it. The parent appends the re-registration and later collects the
  successor's result into the same task slot.
- **Replace a session that owes a leg result.** On its host, the leg
  pointer moves to the successor and `bound_child` already names it. The
  successor's terminal tick promotes the result with its attribution. The
  sealed source can't promote: its ticks are refused, and promotion skips
  a sealed log. From a host without the request record, the replace is
  refused with `replace_tie_elsewhere` naming the request.
- **Replace a session that asked a question.** The question is carried
  under the same name. The answer, aimed at the raiser's old id, is
  copied before the seal or late-carried after it. The successor reads it
  as its own because the id is among its vouched ids.
- **A worker that knows only the old coordinator's id.** The worker's
  link names the coordinator by name, so the read reaches the successor
  directly. A bare old id goes through the resolver, which starts at the
  tombstone and follows the seal to the successor.
- **Dispatcher links, and a result reported up them.** The dispatched
  session's `dispatched-by/<name>` link resolves to the successor by name.
  A result it reports lands in the successor. A dispatcher's cloud
  pointers are copied into the successor's area, so a read from the
  successor finds its dispatched sessions.
- **Pins.** The successor is pinned, and the tombstone's pin keeps
  nothing. `unpin` on the tombstone refuses and names the successor, so
  only an unpin of the successor releases the pin.
- **Anchors and retention across workspaces.** No observed marker is
  carried, because no anchor is copied and an anchor can't be replaced.
  The idle-close rule therefore applies to the new anchor on its own
  terms. A successor in another workspace stays in its holder's component
  while that anchor lives. A successor with no holder gets the idle clock
  and isn't kept forever.
- **Delegate results.** `delegate` when the delegate's own anchor family
  replaced it, `dispatcher` when its binder or dispatcher did, and `other`
  otherwise. The verdict is fixed in the result event when it's written.
- **Questions addressed to the old anchor.** A worker under A1 raises a
  question to `anchor:A1`. `open --at A2` and `--at W'` list it, because
  the lane carries A1 for that worker. W' answers it, passes it up or
  carries it, stamped `through`. A1's own new answer after the seal
  doesn't count.
- **Answers across repeated replaces, and a live run on A1 again.** The
  `through` stamp checks against W''s header and the sealed logs, which
  W'' copies. A new run under A1 changes none of those records.
- **A question the old session raised.** It's listed once, beside W', at
  W' and at the top, and its raiser reads alive while W' lives. The
  tombstone's bodies don't index under `N_r<k>` (read: reader
  `entry.rs:207-209`).
- **A pending read from the stale old agent session.** `open --at A1`
  lists W under `moved`, naming W', its id and A2. It doesn't return an
  empty list.
- **The cross-host parent case.** From host B while a child runs on host
  A, the replace is refused with `replace_not_alone`. The tie is the
  running child, named with host A. Once the child finishes, the same
  command from B succeeds. The successor's first advance collects the
  child's result by name through the bucket.

## Implementation Approach

The stand-alone replace and the parent-child list come first. Neither is
built on `main`, and each phase below assumes both. The order lands the
readers, the copier and the fence before any phase lifts a refusal, so
no phase ships a replace whose ties fail silently, that can't seal a busy
session, or that leaves a stale driver unfenced.

### Phase 1: the resolver and readers that accept vouched ids

This phase builds the resolver, shared with koto#1035's home lookup. Each
id-keyed reader then learns to accept vouched absorbed ids:

- the parent's registration check
- the fleet `held` and `child` walks and `candidates`
- `entry.rs` and `read.rs`
- `SessionIdHint`
- `requested_by` in wake and discovery
- the precedent read's raiser match

Each change has a test against a hand-built successor header and
tombstone.

### Phase 2: the catch-up copier and the holder fence

This phase brings parallel PUTs, catch-up rounds, the final round's
locks, the new deletion rule and `replace_source_busy`. It also adds the
holder fence at every call site of the rebind fence. Both work on a
replace that stands alone, so they can ship before any tie is carried.

The phase records the copy cost on a 2,500-key session against a local
bucket stand-in, and the PR states the figure.

### Phase 3: retention, pins and the idle clock

Retention marks sealed sessions and maps old ids and names to the
successor. The seal-based pin rule applies on both backends, and `unpin`
on a tombstone refuses. Replace successors get the idle clock.

### Phase 4: the tie survey, refusals, and the parent and child cases

This phase adds:

- the survey and its refusal output;
- the package's new header fields;
- the parent's re-registration;
- the collection before the cut under `--as` and `--from`, and the final
  round's second peer listing;
- the replace event's `machine` field;
- the cross-host refusal for a parent with a running child.

This phase lifts `replace_not_alone` for children, a parent, waiters,
dispatched sessions and the dispatcher.

### Phase 5: legs and requests

The leg pointer is copied and removed, and the promotion gate checks it.
The `leg_bound` and `request_opened` events are added. The result event
gains its attribution fields, and the view shows them. This phase lifts
the refusal for a bound leg on its own host.

### Phase 6: anchors and standing

The absorbed entry gains the lane and `replaced_by`. The `through` stamp
is written and checked at the read and write sites. The pending reads
gain the `moved` list, and `ring_addressee` walks the old anchor's holds
pointers. `replace_anchor_shared` is added.

This phase lifts `replace_not_alone` for questions and for an anchor that
holds the session. After it, the three koto-skills skills are updated for
the new refusals, `moved`, `replaced` and the stale-driver refusal, and
for answers to `anchor:<old>` now being recorded in the successor.

## Security Considerations

**Who this defends against.** koto has no authentication between the
processes that share a koto home or a bucket. Every process that runs as
the same user on a host, and every host holding the bucket's
credentials, can already write any session directly: its log, its links
and its decisions. Anyone who can run `koto session replace` can do the
same, so replace grants nothing they can't already write. The design
guards against accidents and stale actors: an old agent still driving, a
host with a stale copy, a peer whose tie appears mid-replace. It doesn't
guard against a hostile process with write access, and a bucket writer
that forges objects is outside koto's trust model, as it is for the
stand-alone design.

**Who may replace.** The same callers as for the stand-alone design.
Taking over the right to answer for a lane gives no new power: today any
process can set `KOTO_ANCHOR` to the old anchor and answer as it. The
change is that the takeover is now recorded (`replaced_by`) and visible
(`koto status`, the `moved` list). The holder fence doesn't apply to
replace, so a driver displaced by mistake can take its session back with
another replace.

Within that model, these rules bound what the design adds:

- **Claims go through the seal.** A reader honours an absorbed id, a lane
  entry or a `stood_for` stamp only when the tombstone's replaced seal
  names the claimant and the package digest matches. The digest is the
  stand-alone design's: it covers the package index, which lists every
  copied part with its SHA-256, and the lane travels inside the header
  that index covers. A header that lists someone else's id in `absorbed`,
  or a lane edited after the seal, fails the check and gains nothing. The
  parent runs the same check before it writes a re-registration. Bucket
  ETags are used only to notice an accidental mismatch, never for
  integrity.
- **Witnesses and refusals.** A false `is_request_leg`, a planted
  `via: leg` link or a `needs_agent` flag can stop a replace, but it can't
  make replace carry a tie, because a carry needs the local request
  record itself. Deleting a witness can let a cross-host replace go ahead
  that should have been refused. A writer able to delete it could also
  write the session, so this falls under the model above. The leg itself
  isn't stolen: its result promotes only where its request record lives.
- **Peer ties that appear mid-replace.** Under `--as` and `--from`, the
  final round runs the survey's peer listing again before the seal,
  because a new `dispatched-by` link in another session doesn't move the
  source's ETag.
- **Workspace limits hold.** Under `--from`, held-by links are settled
  again by koto#1039's workspace rule, so a successor can't claim an
  anchor from a workspace it doesn't run in. `--from` copies the
  session's context into the caller's workspace, as the stand-alone design
  already does. That's the point of the flag, and it reads only what the
  caller can already read.
- **Sizes are capped.** The lane is capped at 1,024 entries. Header and
  link bodies keep their limits, and the `moved` list reads at most 256
  holds pointers per anchor.
- **Limited exposure.** A `moved` entry names the session, its successor
  and the anchor now holding it, plus a lane size, never the lane's
  members. A stale holder learns where its session went, which it could
  already find in the store, not the shape of the new tree. Refusal
  output names tied sessions and machine names, which `summary.json` and
  import records already hold.
- **Host-local moves.** The leg pointer is copied and removed with the
  same path handling as the rest of the session directory. Inferred: that
  handling never follows a link outside the koto home. The implementation
  must confirm it.

**Accepted residual risks.**

- A stale process with no `KOTO_ANCHOR`, such as a person, a cron job or
  a harness without anchors, isn't stopped by the holder fence and keeps
  writing under the kept name. `--as NEW` avoids this where the name
  needn't be kept.
- A replace can be held off. A driver on another host that writes every
  second, or a peer that keeps moving the cut, delays the seal until
  `--wait` runs out (`replace_source_busy`), and a lane over the cap
  refuses. Both write nothing and lose nothing. The fix is to run replace
  on the driver's host or pause the driver.
- A replace successor left untouched for seven days, with no live holder
  and no pin, becomes removable once `retention.keep` passes. A
  coordinator that waits that long unheld has to be pinned, and
  retention's report says so.

The design adds no dependency, downloads nothing and runs no external
code.

## Consequences

### Positive

- A coordinator, a batch parent, a batch child, or a run bound to a
  request can be replaced under its own name on its own host. Every
  child result, leg result and answer reaches the successor.
- Replace writes nothing into any other session. The seal stays the one
  commit point, and a failed replace leaves every peer untouched.
- Standing to answer is fixed when it's written and checked against
  records that never change, so an answer counts the same on every host
  and after any number of replaces.
- One resolver replaces several ad hoc lookups for old ids and homes,
  and koto#1035 can share it.
- A replaced session no longer keeps or is kept by a tree, and a running
  successor nobody holds has a clock.
- A busy source can be sealed. A re-run after an interruption copies only
  what changed.

### Negative

- About a dozen readers change, and a missed one fails silently: a
  result or answer that just doesn't show up.
- `--as NEW` and `--from` stay narrow. They refuse every live inbound
  tie.
- From another host, a parent with a running child, a leg-bound session,
  a `needs_agent` session (until two new events exist) and a pool holder
  are all refused.
- The holder fence doesn't stop a stale process that has no
  `KOTO_ANCHOR`: a person, a cron job, a harness without anchors.
- A replace successor left untouched for seven days, with no live holder
  and no pin, becomes removable. That's new for a running session.
- After the seal, the old anchor's own new answers to lane questions
  don't count. The shared-anchor refusal is stricter than koto#1009.
- The supersede path keeps koto#1023's read-time rules, so koto has two
  stamp shapes until supersede moves to recorded lanes.
- An abandoned unsealed copy from a machine that never comes back stays
  until the source is replaced or removed.
- Telemetry shows two ids for one run across a replace.
- A running parent that was never replaced and has no anchor is still
  kept forever, as today.
- Wakes for the old anchor are host-local and best effort. While its
  holds pointer is owed, the stale read at A1 can miss the session.

### Mitigations

- Each reader change ships with a test against a hand-built successor and
  tombstone (Phase 1). The scenarios above become functional tests, one
  per scenario, before `replace_not_alone` is lifted for that tie.
- `--as` and `--from` refusals name each tie, so the caller can finish or
  detach it and retry. The deferred seal-vouched re-binds can lift the
  leg refusal later without changing any record this design writes.
- Cross-host refusals name the host the tie lives on, so the caller can
  run the same command there.
- The stale-driver gap is named in the koto-user skill and in
  `koto session replace --help`. Where the name needn't be kept, `--as
  NEW` avoids it.
- Retention's report names the idle stop and the pin command.
- An abandoned copy is at most one per machine and option set, and it's
  swept when the source is next sealed.
- A request for an idle clock on every unheld running session is worth an
  issue of its own. This design doesn't change that.
