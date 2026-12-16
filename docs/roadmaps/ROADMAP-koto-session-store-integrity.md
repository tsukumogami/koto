---
schema: roadmap/v3
status: Draft
theme: |
  koto's session store should never lose, truncate, misattribute or strand a
  session's record, and every reader should agree on which session holds a
  run. Cloud write integrity (PLAN-koto-cloud-write-integrity) is landing
  first and settles whether a write reached the session's own bucket. This
  roadmap sequences the rest of session-store integrity around and after it:
  writes that survive a crash, who may write into a session, and the lineage
  and takeover verbs (supersede, continues, rebind, import, same-host
  takeover) that move a run from one session to another. The work needs one
  order because the lineage fixes share files and contracts with the
  integrity work and with each other, and because a new replicated lineage
  record is only safe once koto can refuse a binary too old to read it.
scope: |
  Covers the cloud-write-integrity effort as a tracked milestone (its PLAN
  owns and executes it), a way to exercise cloud behaviour without a real
  bucket, atomic local writes of keys and pulled state, the one-writer rule
  for a session's context, a written contract for --supersede and the
  reconciliation of lineage doc statuses, mutual exclusion between lineage
  moves and removals, a minimum koto version recorded in the bucket, one
  answer from every chain reader, a replicated succession record, family-aware
  moves, and the decision store under the integrity contract. Excludes
  subagent anchor and sub-anchor work, koto#889, the flaky and false-green
  tests effort, live cross-host takeover, the name-index and request-cost
  clusters, and small import and chain-read follow-ups that are filed and
  worked one at a time.
---

# ROADMAP: koto session-store integrity

## Status

Draft

## Theme

koto keeps a run's state in a session: an event log, context keys, a
manifest, and, on the cloud backend, the same objects in a bucket. A run
often outlives one session. It's continued (`--continues`), fenced and
replaced by a successor (`--supersede`, `--replaces`), rebound to a moved
checkout (`session rebind`), or imported into another workspace or host
(`session import`, same-host takeover). Each of those moves writes into more
than one session, and each was built by its own design with its own record.

Cloud write integrity, now landing, answers one question: did a write reach
the session's own store, and does the command say so? It adds a store check
on every writing verb, a per-session record of owed pushes, exit 3 when a
required push isn't confirmed, an atomic version record, and a rule that a
local copy is removed only after the bucket confirms. Its release closes two
issues from the lineage cluster, koto#473 (prune deleting a same-host
import's moved copy) and koto#681 (stale `--continues` help text), and partly
covers four more (koto#560, #536, #563, #588).

A body-level read of all open koto issues finds about forty more in the
lineage and takeover cluster, roughly twice the count title matching
suggested. They cluster because each lineage verb keeps its own record and
each reader interprets those records its own way, so the same run can look
different depending on which command, host or backend asks. The open bugs
fall into four groups: fences that don't reach every copy of a session,
links that only one side writes, multi-part moves that don't see each
other's half-finished state, and moves that leave a session's children
behind.

Two crash-consistency bugs sit beside the lineage cluster. `koto context
add` truncates a key before writing it (koto#375), so an interrupted write
leaves a partial key that `koto context get` serves with exit 0, on both
backends. And any process can write into another session's context, recorded
only as `writer: "agent"` (koto#411). Both were reproduced on main in a
scratch home. They belong here, along with the decision store, because the
integrity work defines what a session's own store is, and these are the
remaining ways something other than the session's holder, or a crash, can
change what that store holds.

Sequencing matters for three reasons. The integrity work edits the same files
most of these fixes need, so some must wait for it and some can land first
only by agreement. The integrity contracts (every new verb classified, owed
pushes, exit codes, the request-count budget) apply to everything after it.
And a replicated lineage record can't be trusted by readers until a
minimum-version check exists, because a build older than the record would
misread it silently.

## Milestones

### Milestone 1: A writing command's exit says whether the bucket has the write

**Outcome:** A user on the cloud backend who runs any writing koto command
gets exit 0 only when every required object reached the session's own
bucket; otherwise the command exits 3, keeps the local write, and names what
is owed. A process pointed at a different store than the session's refuses
instead of writing.

**Evidence:**
- A reviewer, with the released binary and a scratch home pointed at a test
  bucket that refuses writes, runs `koto context add` and sees exit 3 naming
  the owed key; after the bucket recovers, the next command settles it and
  exits 0.
- The same reviewer runs a writing command against a cloud session from a
  local-backend process and sees a `store_mismatch` refusal naming both
  stores.

**Left open:** Everything. PLAN-koto-cloud-write-integrity and its
coordination PR (koto#958) own and execute this milestone; this roadmap
tracks it and doesn't re-plan it.

**Dependencies:** None
**Status:** Not started

### Milestone 2: A reviewer can exercise cloud behaviour without a real bucket

**Outcome:** A contributor or reviewer can run any cloud-backend scenario in
this roadmap, including two hosts sharing one bucket, against a disposable
local store, with no credentials and no risk of touching a shared bucket.

**Evidence:**
- A reviewer on a machine with no cloud credentials follows the documented
  setup, initializes a session in one scratch home, imports it into a second
  scratch home through the same disposable store, and sees the import
  succeed.
- The same reviewer makes the disposable store refuse one write and sees the
  refusal surface from koto as it would from a real bucket.

**Left open:** Whether this is a file-backed bucket built into koto
(koto#344) or a documented recipe for a local S3-compatible endpoint, which
koto's existing endpoint settings already accept.

**Dependencies:** None
**Status:** Not started

### Milestone 3: An interrupted context write leaves the old value or the new one

**Outcome:** A user whose `koto context add` is killed, runs out of disk, or
loses power mid-write finds the key holding either its previous content or
the complete new content, never a partial file. A key whose bytes don't match
what the manifest recorded is reported on read instead of served as valid.

**Evidence:**
- A reviewer, in a scratch home on either backend, stores a small key, then
  re-runs `koto context add` with a large file under a file-size limit that
  kills the process partway, and sees `koto context get` return the original
  content.
- The same reviewer edits a key's bytes on disk behind koto's back and sees
  `koto context get` refuse with a code naming the mismatch, not exit 0.

**Left open:** Whether a mismatched key is refused outright or served with a
warning, and how an operator finds keys already truncated by older builds.

**Dependencies:** None
**Status:** Not started

### Milestone 4: A contributor can answer any supersede question from the docs

**Outcome:** A contributor who asks what `--supersede` does to a session that
is mid-rebind, mid-tick, already fenced, a child, or on another host gets the
answer, with its refusal code and exit status, from one design; and no
lineage document contradicts another or the shipped code.

**Evidence:**
- A reviewer lists every refusal the supersede path can raise from the
  binary's error-code reference and finds each one in the design with its
  trigger and exit status.
- A reviewer reads the continues, migration, hygiene, takeover-carry, rebind
  and restart documents side by side and finds no two that describe a
  different rule for the same behaviour, and each one whose code shipped
  reads accepted or current and names the change that shipped it.

**Left open:** Whether the supersede contract is one retrospective design or
an amendment to an existing one, and the answers to the contract questions
koto#503 raises (refusal wording, the mid-tick fence reason, whether the
expected-state check is advisory). Includes koto#320 and closing issues that
shipped code already answers, such as koto#890 and koto#313, after
re-checking each.

**Needs:** `needs-design` -- supersede has no PRD or design today
**Dependencies:** None
**Status:** Not started

### Milestone 5: A lineage move never lands inside another move or strands its runs

**Outcome:** A user who starts a supersede, import, takeover or whole rebind
against a session that is partway through another move gets a refusal naming
the move in progress, instead of a half-moved session that can't be
recovered. A supersede whose carry can't fetch a key from the bucket finishes
from a matching local copy or refuses before fencing, so neither run is left
stranded.

**Evidence:**
- A reviewer, in a disposable store, interrupts a `session rebind --whole`
  between its commit and its remaining parts, then runs `koto init
  --supersede` on that session and sees a refusal naming the unfinished
  rebind; finishing the rebind lets the supersede proceed.
- A reviewer pre-places an import marker for a source in the disposable
  store, runs a second import of that source, and sees a refusal instead of
  the marker being overwritten.
- A reviewer creates a session whose manifest names a key the bucket lacks,
  runs a supersede with carry, and sees it complete from the local copy or
  refuse with the predecessor still writable.

**Left open:** How each move checks for another move in progress (the
restart path already has such a check to port); the takeover journal's
idempotency; how a crash between fence and wake ring is retried. Milestone
13 may later carry the in-progress state in its record, but this milestone
ships the check without waiting for it.

**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 6: An older koto refuses to write a bucket newer koto has raised

**Outcome:** An operator can record in the bucket the oldest koto that may
write it. From the first release that reads that record onward, a koto older
than the recorded floor refuses to write, naming its version, the floor and
how to upgrade, instead of silently misreading newer records.

**Evidence:**
- A reviewer, with the first floor-aware release and a disposable store,
  raises the floor above that binary's own version and runs a writing
  command, and sees a refusal naming both versions and the upgrade step.
- The same reviewer runs a read-only command under the raised floor and sees
  it either succeed with a warning naming the floor or refuse naming both
  versions, never return records it can't interpret as if they were valid.

**Left open:** Where the floor lives, whether it's a version or a format
number, how it's raised mid-run, and how it fits the request-count budget the
integrity work pins. A floor can't stop releases that predate it; the design
states what, if anything, protects against those.

**Needs:** `needs-spike` -- koto#669 asks for exploration before a mechanism is chosen
**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 7: An interrupted pull leaves the previous local copy intact

**Outcome:** A user whose pull from the bucket is interrupted, whether a
fresh host's first command or a resolve, finds the previous local state log
and keys intact, or a refusal naming the incomplete pull, never a shorter log
or a partial key.

**Evidence:**
- A reviewer, with a disposable store holding a session, kills a pull partway
  on a second scratch home and sees the next command either complete the pull
  or refuse naming it, and the local log is never shorter than before.
- The same reviewer pulls a session whose bucket copy holds lock files and
  sees none of them written to the local copy.

**Left open:** How pulled files are staged and swapped in; whether the
deferred-write hardening follow-ups in koto#392 ride with this; the remaining
pull half of koto#371.

**Dependencies:** Milestone 1, Milestone 3
**Status:** Not started

### Milestone 8: Removal never takes what another workspace or a running tick still needs

**Outcome:** An operator who runs prune or cleanup in one workspace never
removes a session another workspace imported, a session in the middle of a
tick, or a session its own retention rule would keep; and a session nothing
drives anymore is not kept forever because it reads as running.

**Evidence:**
- A reviewer, with a disposable store, imports a session from workspace A to
  workspace B on the same host, runs prune in A, and sees B's session
  directory and bucket objects still present.
- A reviewer holds a tick open on a session and runs prune, and sees the
  session skipped with a reason.
- A reviewer runs cleanup on a session that retention keeps and sees a
  refusal before anything is removed, not a warning after.
- A reviewer starts a session, kills its driver mid-run so nothing drives it
  again, waits past retention, runs prune, and sees the session removed or
  reported as abandoned rather than kept as running.

**Left open:** The order of checks inside prune and cleanup; the caller
changes the before-remove and reap hooks need before a new refusal ships.
Covers koto#563 and koto#921, and koto#473 if the integrity release leaves
any of it open.

**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 9: Only the holder writes a context and every write names its writer

**Outcome:** A process that tries to write into a context it doesn't hold is
refused unless it asks explicitly, and every context write records which
session wrote it, so a reader can tell a session's own writes from anyone
else's.

**Evidence:**
- A reviewer, in a scratch home with two sessions, runs `koto context add`
  into one with the other as the calling anchor and sees a refusal naming
  both; with the explicit override the write lands.
- The same reviewer runs `koto context history` on the key and sees each
  write attributed to the session that made it.

**Left open:** How a shell with no anchor is treated; the override's name
and whether it follows the integrity work's escape pattern; a survey of
callers that write into another session today before the refusal ships;
whether holder history on rebind (koto#664) lands here. The one-writer rule
itself is already a requirement in PRD-session-retention.

**Needs:** `needs-decision` -- the anchorless-shell policy
**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 10: A session and its children share one home after a move

**Outcome:** After a parent session is rebound or imported, a child it
creates or already has lives under the same bucket prefix as the parent, and
a session's prefix no longer depends on the directory a command happened to
run from.

**Evidence:**
- A reviewer, with a disposable store, rebinds a parent session, creates a
  child, and sees `koto session dir --json` report the same prefix for both.
- The same reviewer runs a command against a session from an unrelated
  directory and sees it read and write the session's own prefix.

**Left open:** Whether a live child's execution directory moves with its
parent (koto#698) or is refused; covers koto#702, #639, #700, #695 and the
prefix part of koto#509.

**Needs:** `needs-design` -- how a prefix is chosen and carried
**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 11: A decision recorded from the wrong store refuses like a context write

**Outcome:** A user who records a decision into a cloud session from a
process using the wrong store gets the same refusal a context write gets, and
a decision publish whose bucket write fails says so with the integrity
contract's exit code instead of warning and continuing. Lock timeouts across
the session and decision stores exit with one consistent code.

**Evidence:**
- A reviewer, with a disposable store, records a decision into a cloud
  session from a local-backend process and sees `store_mismatch`.
- A reviewer makes the disposable store refuse a decision write and sees exit
  3 naming the unpublished record.
- A reviewer holds a decision-store lock from one process and runs a second
  writer that needs it, and sees the second writer give up with exit 3 and a
  message naming the lock wait, the same code a session-store lock wait
  gives.

**Left open:** Whether the integrity release already routes decision
publishing through its guard, which shrinks this milestone; covers koto#953,
#699, #966 and the lock-policy question in koto#171.

**Needs:** `needs-design` -- the decision store's own publish path
**Dependencies:** Milestone 1
**Status:** Not started

### Milestone 12: Every chain reader names the same newest member

**Outcome:** For any run built from continues, supersede, replace and import
hops, `koto session chain`, the hierarchy view, the wake ring, decision
standing, retention and the dashboard all name the same newest member and
the same fenced members.

**Evidence:**
- A reviewer, in a scratch home, builds a chain with one continue, one
  supersede, one replace and one import, then asks each read surface for the
  newest member and sees one answer.
- The same reviewer checks a superseded member in the hierarchy view and
  sees it marked superseded, not alive.

**Left open:** Whether readers share one walker or one rule set; the hop cap;
how the decision-record lane's reversal read (koto#735) consumes it. Covers
koto#583, #513, #808, #592 and #596.

**Needs:** `needs-design` -- one walk over today's records
**Dependencies:** Milestone 4
**Status:** Not started

### Milestone 13: Succession holds across hosts that share a bucket

**Outcome:** Two hosts sharing a bucket can't give a session two
predecessors or two successors, a supersede fence stops writes from every
host's copy rather than only the one it was written on, and chain reads over
runs created before the change show the same forward hops as new ones.

**Evidence:**
- A reviewer, with two scratch homes on one disposable store, records a
  continue of the same session from both at once and sees one succeed and the
  other refuse naming the winner.
- The same reviewer supersedes a session on one home and then writes to it
  from the other, and sees a `session_superseded` refusal before anything is
  written.
- The same reviewer runs a chain read over a run created before the change
  and sees its forward hops.

**Left open:** The record's shape and where it lives; whether links, pins
and pointers become required owed objects; a dual-write period beside
today's records; the backfill (koto#809). Readers rely on the new record alone
only once every writer is on a floor-aware build. Covers koto#598, #601 and
the cloud half of the fence reach.

**Needs:** `needs-design` -- a replicated, conditionally written succession record
**Dependencies:** Milestone 5, Milestone 6, Milestone 12
**Status:** Not started

### Milestone 14: A parent with children can be superseded or imported with its children

**Outcome:** A user can supersede or import a session that has children, and
the children stay reachable from the new parent and from the coordinator that
dispatched them; a successor can start at its predecessor's state instead of
replaying from the beginning.

**Evidence:**
- A reviewer, with a disposable store, imports a parent with two children
  into a second workspace, drives one child to completion, and sees the new
  parent record it.
- The same reviewer supersedes a parent with a live child and sees the child
  report its new parent.
- A reviewer, with a predecessor stopped partway through its workflow,
  creates a successor from it, runs `koto next` on the successor, and sees
  the directive for the predecessor's current state rather than the
  workflow's first state, while the predecessor's history still reads back.

**Left open:** Whether children move with the parent or are re-linked; how a
child's completion reaches a parent across a version boundary (koto#409);
how an imported run's questions reach its coordinator (koto#967). Covers
koto#676, #677 and #961.

**Needs:** `needs-prd` -- what moving a family means
**Dependencies:** Milestone 6, Milestone 10, Milestone 12
**Status:** Not started

## Sequencing Rationale

Milestone 1 is first because the integrity work is already in flight and
sets the contracts everything else follows: every new writing verb is
classified, required pushes are owed and reported, a failed push exits 3,
and a successful tick has a pinned request budget. Its PR edits the session
backends, the append path, the context and dispatch code, and prune. The
edges to it differ in kind:

- Hard, because the behaviour builds on integrity's: Milestone 7 (pulls are
  rewritten by it), Milestone 8 (removal order and the import guard),
  Milestone 11 (the store guard and exit codes it extends), and the carry
  fallback in Milestone 5 (owed keys).
- Hard, because the change must follow integrity's contract or fit its
  request budget: Milestone 6 (the floor adds a bucket read) and Milestone 9
  (the refusal runs before owed pushes settle, and any override follows
  integrity's escape pattern).
- Shared files only: Milestone 10 (prefix choice touches the same backend
  code). It could land first if the integrity PR's owner agrees to rebase,
  but nothing gains from that.

Four pieces of work need nothing and can start now, alongside Milestone 1.
Milestone 3 is the most urgent fix: it's reproduced, silent, hits both
backends and every `context add`, and its write half lives in code the
integrity work doesn't change. Milestone 4 is documentation and design and
conflicts with nothing. Milestone 12 rewrites readers, not writers, so it can
start too, rebasing over Milestone 1 where the two meet. And the slice of
Milestone 5 that fixes koto#818, by porting a guard the restart path already
has, and koto#372 can start before Milestone 1 lands; only the carry
fallback waits, which is why the milestone as a whole lists it.

Milestone 2 has no dependents on paper, and that's deliberate: no
milestone's implementation waits for it. It's a soft dependency for
verification. Almost every later Evidence clause needs a bucket, and nobody
may point a check at a shared one, so it should land before the first
verdict on Milestones 5 through 14 is due. If it ends up as a documented
recipe rather than a feature, it may fold into the cloud setup guide instead
of standing as a milestone.

Milestone 4 comes before Milestone 12 because the readers can only agree
once the rules they encode are written down: whether a replace fence is a
chain hop, what an import of a superseded source means. Milestone 5 is
softly after Milestone 4 for the same reason. The koto#818 slice doesn't
need the contract, but the refusal wording and mid-tick fence questions it
touches are answered there.

Milestone 6, the version floor, is the first new design after Milestone 1. A
floor protects only from the first release that reads it, so the sooner it
ships the sooner later records are protected. The edges from Milestone 13
and Milestone 14 to it mean more than a merge: those milestones can add
records and events while older builds still write, but readers can rely on
the new records only after the floor-aware release is the one every writer
runs.

Milestones 7 through 11 can run in parallel with each other and with
Milestones 6 and 12 once Milestone 1 lands. Milestone 7 also follows
Milestone 3 because it reuses the same atomic-write approach for pulled
files. Milestone 10 and Milestone 14 both concern children but are separate
questions: how a session's prefix is chosen is a design question that holds
for any session, while what it means to move a family is a requirements
question that needs a PRD.

Milestone 12 makes today's readers agree before Milestone 13 changes what
they read. Doing it first shrinks Milestone 13 to a change of source rather
than five rewrites, and it surfaces semantic disagreements (one walker
follows a replace fence, another stops at it) while they're still cheap to
settle. Milestone 13 then needs Milestone 5's move-in-progress check and
Milestone 6's floor. Milestone 14 comes last because moving a family needs
consistent reads (Milestone 12), a settled child prefix (Milestone 10), and
new events that need the floor (Milestone 6). Milestone 14 also changes the
supersede and import paths Milestone 5 touches; the order between them is
free, but whichever lands second rebases.

The critical path runs Milestone 1, Milestone 6, Milestone 13, Milestone 14,
with Milestone 4 and Milestone 12 feeding the last two. Slippage there delays
the end of the roadmap; slippage elsewhere mostly doesn't.

Live cross-host takeover stays out. Three accepted documents decide it's a
non-goal and route the case to an import of a stopped source; reopening it
means the cloud lease design the cross-host rebind decision rejected.

The boundary with the delegated-session authority work is that this roadmap
owns how sessions are linked and read across moves, and that work owns
anchors and sub-anchors. That work has to decide how an anchor open with a
deferred push fits the owed model before koto#752 and koto#755 land, and its
caller-resolution issue (koto#754) informs Milestone 9's policy; both are
soft. koto#889's slow decision listing overlaps Milestone 11 only in that
both touch the decision store. The test-isolation issues where a script or
hand-run command inherits cloud settings (koto#562, #697, #835) belong to the
flaky and false-green tests effort. The name-index and request-cost clusters
the integrity PRD deferred (koto#637, #640, #641, #642, #678, #512, #551) are
reads and cost, not integrity, and aren't picked up here. Small follow-ups to
the chain read and import (koto#343, #501, #585, #745, #842, #891, #892,
#914) are filed and worked one at a time.

Three findings from this roadmap's research are for the owner of Milestone 1
rather than for any milestone here. The PLAN's notes on koto#473 point at a
remote ownership check that main already has, while the local directory
removal is the part that skips the same-host import guard. The supersede and
replace fence appends don't go through the append path the integrity design
puts its store guard on. And the lock-file filter in koto#371 should also
cover the new version lock.

Several gaps found during research have no issue yet. Each needs one before
its milestone is planned: the pull path's non-atomic writes (Milestone 7),
the unconditional import marker write (Milestone 5), prune not skipping a
session mid-tick (Milestone 8), and what an import of an already-superseded
or replaced source does (Milestone 4).

## Progress

- Milestone 1 is in flight under its own PLAN and coordination PR; its
  configuration change has merged and its main implementation PR hasn't
  opened yet.
- No other milestone has started.

## Implementation Issues

<!-- Populated by `shirabe roadmap populate`. Do not fill manually. -->

| Milestone | Issues | Dependencies | Status |
|-----------|--------|--------------|--------|
| A writing command's exit says whether the bucket has the write | None | None | Not started |
| _A user on the cloud backend who runs any writing koto command gets exit 0 only when every required object reached the session's own bucket; otherwise the command exits 3, keeps the local write,..._ | | | |
| A reviewer can exercise cloud behaviour without a real bucket | None | None | Not started |
| _A contributor or reviewer can run any cloud-backend scenario in this roadmap, including two hosts sharing one bucket, against a disposable local store, with no credentials and no risk of touching..._ | | | |
| An interrupted context write leaves the old value or the new one | None | None | Not started |
| _A user whose `koto context add` is killed, runs out of disk, or loses power mid-write finds the key holding either its previous content or the complete new content, never a partial file._ | | | |
| A contributor can answer any supersede question from the docs | needs-design | None | needs-design |
| _A contributor who asks what `--supersede` does to a session that is mid-rebind, mid-tick, already fenced, a child, or on another host gets the answer, with its refusal code and exit status, from..._ | | | |
| A lineage move never lands inside another move or strands its runs | None | F1 | Not started |
| _A user who starts a supersede, import, takeover or whole rebind against a session that is partway through another move gets a refusal naming the move in progress, instead of a half-moved session..._ | | | |
| An older koto refuses to write a bucket newer koto has raised | needs-spike | F1 | needs-spike |
| _An operator can record in the bucket the oldest koto that may write it._ | | | |
| An interrupted pull leaves the previous local copy intact | None | F1, F3 | Not started |
| _A user whose pull from the bucket is interrupted, whether a fresh host's first command or a resolve, finds the previous local state log and keys intact, or a refusal naming the incomplete pull,..._ | | | |
| Removal never takes what another workspace or a running tick still needs | None | F1 | Not started |
| _An operator who runs prune or cleanup in one workspace never removes a session another workspace imported, a session in the middle of a tick, or a session its own retention rule would keep; and a..._ | | | |
| Only the holder writes a context and every write names its writer | needs-decision | F1 | needs-decision |
| _A process that tries to write into a context it doesn't hold is refused unless it asks explicitly, and every context write records which session wrote it, so a reader can tell a session's own..._ | | | |
| A session and its children share one home after a move | needs-design | F1 | needs-design |
| _After a parent session is rebound or imported, a child it creates or already has lives under the same bucket prefix as the parent, and a session's prefix no longer depends on the directory a..._ | | | |
| A decision recorded from the wrong store refuses like a context write | needs-design | F1 | needs-design |
| _A user who records a decision into a cloud session from a process using the wrong store gets the same refusal a context write gets, and a decision publish whose bucket write fails says so with the..._ | | | |
| Every chain reader names the same newest member | needs-design | F4 | needs-design |
| _For any run built from continues, supersede, replace and import hops, `koto session chain`, the hierarchy view, the wake ring, decision standing, retention and the dashboard all name the same..._ | | | |
| Succession holds across hosts that share a bucket | needs-design | F5, F6, F12 | needs-design |
| _Two hosts sharing a bucket can't give a session two predecessors or two successors, a supersede fence stops writes from every host's copy rather than only the one it was written on, and chain..._ | | | |
| A parent with children can be superseded or imported with its children | needs-prd | F6, F10, F12 | needs-prd |
| _A user can supersede or import a session that has children, and the children stay reachable from the new parent and from the coordinator that dispatched them; a successor can start at its..._ | | | |
## Dependency Graph

<!-- Populated by `shirabe roadmap populate`. Do not fill manually. -->

```mermaid
graph TD
    F1["A writing command's exit says whether..."]
    F2["A reviewer can exercise cloud behaviour..."]
    F3["An interrupted context write leaves the..."]
    F4["A contributor can answer any supersede..."]
    F5["A lineage move never lands inside..."]
    F6["An older koto refuses to write a bucket..."]
    F7["An interrupted pull leaves the previous..."]
    F8["Removal never takes what another..."]
    F9["Only the holder writes a context and..."]
    F10["A session and its children share one..."]
    F11["A decision recorded from the wrong..."]
    F12["Every chain reader names the same..."]
    F13["Succession holds across hosts that..."]
    F14["A parent with children can be..."]

    F1 --> F5
    F1 --> F6
    F1 --> F7
    F3 --> F7
    F1 --> F8
    F1 --> F9
    F1 --> F10
    F1 --> F11
    F4 --> F12
    F5 --> F13
    F6 --> F13
    F12 --> F13
    F6 --> F14
    F10 --> F14
    F12 --> F14

    classDef ready fill:#bbdefb
    classDef blocked fill:#fff9c4
    classDef needsDesign fill:#e1bee7
    classDef needsPrd fill:#b3e5fc
    classDef needsSpike fill:#ffcdd2
    classDef needsDecision fill:#d1c4e9

    class F1 ready
    class F2 ready
    class F3 ready
    class F4 needsDesign
    class F5 blocked
    class F6 needsSpike
    class F7 blocked
    class F8 blocked
    class F9 needsDecision
    class F10 needsDesign
    class F11 needsDesign
    class F12 needsDesign
    class F13 needsDesign
    class F14 needsPrd
```

**Legend**: Blue = ready, Yellow = blocked, Purple = needsDesign, Cyan = needsPrd, Red = needsSpike, Indigo = needsDecision
