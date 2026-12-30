---
schema: design/v1
status: Current
problem: |
  koto records that an agent harness session ran a workflow only inside the
  workflow, as a held-by link to the session's anchor, so nothing under the
  anchor lists what it held. A read that starts from a harness session id
  has to scan every session in the store and then rebuild each workflow's
  current state, transitions and position from its log and template by hand,
  where the phase list koto already projects can't serve as a path length.
decision: |
  hold() writes a small pointer, ctx/koto/holds/<workflow>, under the live
  anchor it already writes its activity event to, whenever the pointer is
  missing, and anchors
  created as new or as successors carry holds_recorded in their header. A new
  library function, chain::session_workflows, and the verb koto session
  workflows --harness-session <ID> walk the anchor family by name, list each
  anchor's holds, verify every pointer against the workflow's own held-by
  link, and return each workflow's current state, its transitions with their
  logged times, and its position: n of m on a fixed path by a
  single-successor rule, route depth with no total elsewhere. Workflows are
  ordered by first hold, one is named current, removed ones are marked, and
  families older than the record are flagged rather than scanned.
rationale: |
  A pointer under the anchor makes the read's cost follow the harness session
  instead of the store, for one stat on a tick that finds it and one write on
  a tick that doesn't, and it doesn't touch retention, hierarchy edges or the
  activity record. A bounded scan costs seconds per call on a large store and
  goes silently partial at its cap; a context-store key would suppress the
  anchor's activity record. Flagging old families keeps every poll cheap where
  a fallback scan would charge the long-running sessions most. The read joins
  the forward-read family's module and settles that design's open points for
  every entry point, so koto has one read contract.
upstream: docs/prds/PRD-koto-session-workflow-read.md
user_visible_surface: true
decision_provenance: inline-resolved
---

# DESIGN: Reading a harness session's workflow and position

## Status

Current

## Context and Problem Statement

Two answers come first. A pointer under the anchor doesn't reopen the
forward-read design's Decision 2: that decision's reasons are about the
reports read and don't carry over to this one (Decision 1 takes them one by
one). And data written before any pointer existed is flagged, not scanned
for: an anchor that predates the record reads `predates_record`, and the
answer says it may be missing workflows (Decision 2).

A harness session reaches koto through its anchor. The session-start hook
runs `koto session anchor open --harness-session <ID>`, which creates the
anchor session `anchor-<ID>`, or a successor `anchor-<ID>-s2`, `-s3` when an
earlier one closed. Each `koto init` and `koto next` run with `KOTO_ANCHOR`
set calls `hold()` (`src/session/anchor.rs`), which writes
`koto/links/held-by/<anchor>` into the workflow session through the context
store and, at most once per tenth of the idle period, appends an
`anchor_activity` event to the anchor. The link lives on the workflow's side
only. The anchor's own directory holds nothing that names the workflows, and
the activity event is too sparse to stand in: the first hold after an open
usually falls inside the throttle window that `anchor_started` opened.

So the question "which workflows does harness session H run, and where is it
in each" has no starting point but the whole store. `koto session hierarchy`
answers its own question the same way, through `Graph::scan`, which reads
every session's header and `ctx/koto/` entries; it takes 2.9 s at 1,381
sessions and passes 10 s near ten thousand under load (koto#843), and the
forward-read design measured 3.1 to 6.0 s per call at 9,565 local sessions.
The PRD asks for a read whose cost follows the harness session (R19), so a
record has to exist on the anchor's side, written by the calls that already
write the held-by link (R16), at a cost a tick can carry (R22), and without
moving any retention verdict, hierarchy edge or activity event (R23).

Once a workflow is found, the answer has three parts koto doesn't compute
anywhere today:

- **Current state and transitions.** The state comes from three event types
  (`transitioned`, `directed_transition`, `rewound`), and the transitions list
  is those events in log order with their timestamps byte for byte, the first
  with a null source (R3, R4). Timestamps are milliseconds in new logs and
  whole seconds in old ones, so ordering by time means parsing, not comparing
  strings.
- **Position.** `ordered_phases` (`src/workflows_surface/project.rs`) lists
  every state, branch arms and failure exits included, so its length isn't a
  path length. The compiled template (`CompiledTemplate` in
  `koto-session-reader/src/template/types.rs`: `initial_state`, each state's
  `transitions[].target`, `terminal`, `failure`) holds what a path rule
  needs, but the crate's
  promised template surface today is `states.<name>.terminal` alone, and the
  load behind the phase list skips koto's hardened template read (koto#770).
  The PRD needs n of m on a fixed path (R5), a position with no total
  elsewhere (R6), and a field that tells the two from an unknown position
  (R7).
- **Damage, removal and order.** One bad template or log must stay with its
  workflow (R8). A lone workflow at its success terminal is removed by
  default, leaving only a host-local finished record under
  `<sessions>/.finished/<name>.json` (R9). Several workflows need one stored
  order and one current pick: the non-terminal readable workflow whose latest
  state change is newest (R10).

The read joins a family that is specified but not yet in the code:
`docs/designs/DESIGN-koto-holder-and-reports-reads.md` (Proposed) defines
`koto_session_reader::chain`, a read-only `ChainSource` with a local
implementation in the crate and a bucket one in koto, a shared `Limits`, the
stop values `hop_cap`, `request_budget`, `broken_hop` and
`pointers_predate_record`, an exit table (0 printed, 2 malformed or usage, 3
store unreadable, 4 unknown with `{"error","command","unknown":[...]}` on
stderr), and `"v": 1` outputs. None of `chain`, `ChainSource`, `StoreKind`
or `Limits` exists yet. That design also left four points open: `reports()`
takes no `Limits`; `request_budget` is missing from its exit table and its
reports output; several helper types are named but never sketched; and its
cost table prices reads at 4 KiB while `Limits.object_bytes` allows 64 KiB.
This design settles each the same way for its own read and says what the
family's other entry points take from it (R12 to R15, R18).

## Decision Drivers

- **D1. Cost follows the harness session (R19, R22).** The read opens objects
  belonging to the family's anchors and the workflows they held, never one
  per store session. A tick that finds the record present adds at most one
  existence check, under the live anchor of the hold; one that finds it
  absent adds at most one write there.
- **D2. Write only where koto already writes a workflow (R16, R23).** The
  record is written by `koto init` and `koto next`, never by the read or by
  the session-start hook itself. On the cloud backend a tick and
  `koto session anchor open` also write again the records the bucket is
  missing, once the open has printed its answer. It must sit
  outside `koto/links/` so retention and `hierarchy` never read it as an
  edge, and it must not land in the anchor's event log, where
  `record_activity`'s throttle reads the last event of any type and would
  start suppressing activity events.
- **D3. One family, one contract (R12 to R15, R18).** Exit codes, the error
  object, `Limits`, stop values, `"v": 1`, the crate home behind
  `ChainSource` and its bucket twin all come from the forward-read design.
  Where that design is still open, this one settles the point the same way
  for every entry point, so the family doesn't split.
- **D4. Nothing existing changes (R20).** No existing command's output or exit
  code moves. The new verb's stderr refusal can't change the stdout refusals
  `session origin`, `identity` and `hierarchy` print, and exit 4 must keep
  meaning only "unknown" for this verb, though `read_deadline` and
  `session prune` give 4 other meanings elsewhere.
- **D5. Never a wrong total or a silent omission (R5 to R7, R9, R17).** A
  position with a total is only ever the fixed path's length, a workflow
  that is gone is never current, and a list that may be short says so by a
  field rather than reading as complete.
- **D6. Damage stays local (R8, R21).** Every object comes through a
  size-capped hardened read, and a failure in one workflow's template, log
  or link marks that workflow, not the answer. Only the family's own anchors
  can fail the read (exit 3).
- **D7. Smallest useful read first.** The first consumer needs the workflow,
  its current state, its transitions with times and n of m. The pieces have
  to split so that read lands first, with the record that keeps it off the
  store scan, and with the behaviour-changing write in its own piece.
- **D8. The record must work on both backends.** Anchors live in the bucket
  under the cloud backend, so the record needs a bucket form a
  `BucketChainSource` can list, and the local one must follow the pointer
  rules the forward-read design already set (temp file and rename, no
  manifest entry, no event, `O_NOFOLLOW`, mode 0600).

## Considered Options

### Decision 1: The record that lets the read follow the harness session

Resolved inline.

The read has to get from `anchor-<ID>` to the workflows the family held
without listing the store (D1). `hold()` is the one place that knows both
names at the moment of holding: it runs on every `koto init` and `koto next`
under `KOTO_ANCHOR`, has no early return for an existing link, stats
`koto/links/held-by/<anchor>` through `write_link`, and links to the family's
later anchor too when the named one is closed. Whatever is written must
satisfy R22's tick budget and R23's no-side-effect rule, and must be
verifiable from the workflow's side.

Key assumptions:

- The forward-read design's pointer writer (temp file and rename, `O_NOFOLLOW`
  from a directory handle, refusal of a target owned by another OS user,
  mode 0600, no manifest entry, no event) is reused if it has landed, or
  created here exactly as it specifies.
- A pull copies the bucket's pointer areas into a cloud host's mirror, as the
  forward-read design states for its own pointers, so a tick on the cloud
  backend can check for the pointer with a local `stat`.
- Anchors live in the bucket under the cloud backend; the start hook puts
  them in whichever store the session's koto commands use.

#### Chosen: A holds pointer under the live anchor, written by `hold()` whenever it's absent

The pointer goes under the live anchor and nowhere else: the same anchor
that receives the `anchor_activity` event. `hold()` in
`src/session/anchor.rs` already picks it. The live anchor is the one the
tick names, unless that anchor reads closed and `current_of_family` returns
a later anchor of its family; then it is that later anchor. So:

- An open anchor gets the pointer.
- A closed anchor with a successor is never written by a tick's own pointer.
  The successor gets that, which keeps `hold()`'s existing rule that a
  closed anchor is left as it is. Its successor compares the sessions with a
  held-by link to the closed anchor with the pointers in the bucket, and
  writes each missing one under the closed anchor
  (`src/session/holds_check.rs`). `hold()` links a session to the anchor the
  tick names as well, so one first ticked under the closed anchor's name gets
  a pointer there too, while the successor still has that anchor on its list
  of those to compare.
- A closed anchor with no successor is the live anchor, so it gets the
  pointer beside the activity event it already receives. The read still
  lists a workflow first held there, and its `complete` stays honest.

Once `hold()` has made sure of its held-by links and picked the live anchor
A (on the cloud backend a `koto init` that creates the session first puts the
links on this host's disk alone, then writes the pointer, so that its answer
can name one the bucket refused, and uploads the links after the answer), it stats
`<sessions>/<A>/ctx/koto/holds/<W>` and, when it's missing, writes it, body
`{"v":1,"holder_session_id":"<W's session_id>","at":"<RFC 3339 ms>"}`. On
the cloud backend the key is `<Ap>/<A>/ctx/koto/holds/<Wp>/<W>`, written by
the same checked cross-prefix PUT the forward-read design uses for its
dispatched pointer, and the tick's check reads the host mirror's copy.
After a PUT succeeds, the tick writes the same body into the mirror, so the
next tick's `stat` finds it without waiting for a pull. A reader trusts a
pointer only when W's own `koto/links/held-by/<A>` link exists and names A,
and takes its `at` as W's first hold only when its `holder_session_id`
equals W's `session_id`. When they differ, W was removed and created again
under the same name after the pointer was written; the tick's `stat` can't
see that within R22's one existence check, so the read handles it: it uses
W's own header `created_at` as the first hold, which places the new
workflow after everything held before it. It sorts at the later of the
pointer's `at` and `created_at`; the two differ only when a clock was wrong
or the pointer's time was forged, and the shown first hold stays
`created_at`. A read the budget cuts keeps only entries that sort strictly
before the pointer time of the first workflow it couldn't read (see "When a
limit bites"). The area sits under `ctx/koto/` (so `koto context`
can't touch it) and outside `koto/links/` (so retention and `hierarchy`
never read it as an edge), and the write appends nothing to A's log (so the
activity throttle is unaffected).

It wins on every driver at once. The read lists one directory per anchor
(D1); a tick with the pointer present adds one `stat`, under the live
anchor, and no write, and one without it adds one write (R22); the write
lands only in an anchor that already receives the tick's activity event
(D2); the first write happens only in
`init` and `next` (D2); and because the check runs on every tick, a
workflow held before the release picks the pointer up on its next tick with
no migration (R16, R17).

This doesn't reopen the forward-read design's Decision 2. That decision
rejected keying a seat's *direct reports* by the dispatcher's anchor,
written at anchor open or in `hold()`, for five reasons, and each one is
about the reports read:

- Over-attribution when one assistant session holds several workflow
  sessions is a defect when the question is "which sessions did this seat
  dispatch". Here the set of workflows the assistant session held is the
  answer.
- An added write in a hook that's already over budget doesn't arise. This
  record is written inside `koto init` and `koto next`. Under the cloud
  backend `koto session anchor open`, which the hook waits for,
  compares the anchor's pointers with the bucket and writes missing ones,
  for 5 seconds at most (`src/session/holds_check.rs`).
- Picking up `-sN` successors is the scope R1 asks for, not a leak.
- Verification costs one read, the workflow's own held-by link to that
  anchor, and the read opens that workflow's state file anyway.
- Legs already give the main workers a workflow-level link, but nothing
  links a workflow to the harness session it ran under except the held-by
  link itself, so this reason has no counterpart.

Decision 2 stands for the reports read as written. The pointer is a third
area beside its `continued-by` and `dispatched` areas, with the same body
shape plus `at`.

#### Alternatives Considered

**A bounded scan, filtered by held-by.** Read every session's
`ctx/koto/links/held-by/` and keep those naming an anchor of the family,
capped at some session count. It needs no new record and no write on a tick.
Rejected because its cost is the store's, not the family's: the same walk in
`hierarchy` measures 2.9 s at 1,381 sessions (koto#843) and 3.1 to 6.0 s at
9,565 (the forward-read design's "Today's cost, measured" table), a page
refreshing every few seconds would run it on each refresh, and a cap makes
the answer silently partial once the store passes it. AC24 asks for the same
object count with 10,000 unrelated sessions added, which no scan meets.

**An index key in the anchor's context store.** Append
`koto/holds/<W>` through `koto context add` on the anchor. It reuses the
manifest and is readable by existing tools. Rejected because every tick of
every held workflow would take the anchor's manifest lock and append
`context_added` to the anchor's log. `record_activity` reads the anchor's
last event of any type, so those events would suppress the anchor's activity
record, which R23 forbids and which the anchor's idle detection relies on.

**Write the pointer only when the held-by link is new.** `write_link`
already reports `Written` for a new link, so the pointer would cost nothing
on later ticks, not even a `stat`. Rejected because a workflow linked by an
older release never gets one, which leaves R17's live-workflow pickup to a
migration, and R16 requires the record on any call that finds it absent.

**A store-wide index keyed by harness id.** One file per harness id under a
store-level directory, or `koto-names/_holds/<ID>/` on the bucket. Rejected
because it outlives the anchor it describes (retention removes anchors, not
index entries), its bucket form is listable across workspaces, and it would
need its own completeness rule where a pointer inside the anchor goes away
with the anchor.

### Decision 2: Workflows held before the record existed

Resolved inline.

R17 rules out a silent omission and lets the design pick between finding
the old workflows and flagging the family. It also fixes when the flag is
set: only for a family with an anchor opened before the release. Anything
that says "this anchor was opened by a build that writes pointers" has to
be recorded when the anchor is created, since nothing later can tell.

Key assumptions:

- The mark below isn't the record R16 confines to `init` and `next`. It's a
  field in the header that anchor creation writes anyway, costs no write and
  no read, and isn't what keeps the read off the store; it states which
  build created the anchor, which R17's field needs.
- On one host the hook and the agent's koto calls run the same koto build. An
  older binary ticking a workflow under a marked anchor writes no pointer;
  that's accepted, as the forward-read design accepts its stamps as a lower
  bound.

#### Chosen: Flag, don't scan, using a `holds_recorded` mark in the anchor header

An anchor created by this release as `new` or as a successor gets
`"holds_recorded": true` in its state-file header. A `reopened` anchor
doesn't, because workflows held under the earlier anchor of that name lost
their pointers when it was removed; an anchor that is only continued keeps
the header it had. The read reads each anchor's header anyway (to check its
kind), so the mark costs nothing to read. An anchor without it reads
`"holds": "predates_record"`, and the answer carries `complete: false` and
`stop: "pointers_predate_record"` unless another stop goes first.
For a family whose anchors were all created under the release, the stop is
null and nothing is flagged.

Live workflows pick the pointer up on their next tick, because `hold()`
writes it whenever it's missing (Decision 1). A workflow that never ticks
again (finished, parked or cancelled) stays covered by the flag, which is
what AC23 asks.

A harness session that was already running when koto was upgraded keeps its
old anchor, which has no mark. Once its workflows tick under the new build,
`hold()` writes their pointers and the read lists them, but that anchor
still reads `predates_record`, so the answer for that harness session id
carries `complete: false` for as long as the session lives: its family
always includes the anchor opened before the upgrade, even after a `-s<n>`
successor (which is marked) takes over. In practice that's the remaining
life of the sessions open at upgrade time. Every harness session started
after the upgrade gets a marked anchor and a clean answer, and nobody runs
anything for that to happen. Stamping the old anchor's header later, once
every workflow it held has a pointer, was considered and left out: koto
can't know that set without the scan this design exists to avoid, so a
stamp written on any narrower evidence could turn a real gap into a
`complete: true` answer, and it would mean rewriting an existing header
line that every other path treats as written once.

#### Alternatives Considered

**A fallback scan for flagged families.** Run the held-by scan only when a
family is flagged, and say so by a field, which R19 allows. It would list
every old workflow. Rejected because the flagged families are exactly the
long-running ones a page polls, and each poll would pay the 3 to 6 second
scan until every old workflow had ticked or gone; on the bucket the scan
means listing every workspace prefix. The flag already meets R17, and a
caller that wants the old workflows can still run `hierarchy` once.

**An empty list.** Ruled out by R17: it reads "nothing yet" when the truth
is "not recorded".

**A store since-stamp** (`<sessions>/.holds-since`, and
`koto-names/_holds-since/<prefix>` on the bucket), created by the first
pointer write, as the forward-read design's Decision 6 does. An anchor
created before the stamp reads `predates_record`. Rejected because the stamp
only appears at the store's first tick under the new release, so an anchor
opened under that release before any tick reads as predating forever, and
the bucket form needs a conditional create per workspace prefix. The header
mark has neither problem.

**The mark on the creating `anchor_started` event.** Equivalent in meaning.
Rejected because the read would have to parse the anchor's log to find the
creating event, where the header is already read.

### Decision 3: What the read computes for each workflow

Resolved inline.

R4 to R7 need a transitions list, a rule for when a template has a fixed
path, an n and m on it, and a position with no total elsewhere, all from the
workflow's log and template alone (R6). `ordered_phases` can't serve as m.

Key assumptions:

- A state skipped by `skip_if` still logs a transition, so it counts on the
  chain and in the route.
- A failure terminal is a state with `terminal: true` and `failure: true`.
  An unmarked failure terminal reads as a second success terminal, so the
  template gets no total, the safe side the PRD names.

#### Chosen: A single-successor rule over the whole template, and route depth for a position with no total

The forward targets of a state are its distinct transition targets, minus
itself, minus terminal states marked `failure`. A template is a fixed path
when all three hold:

1. every non-terminal state has exactly one forward target;
2. exactly one state is a success terminal (terminal and not failure);
3. from every non-terminal state, following forward targets reaches that
   success terminal without visiting a state twice.

m is the number of states on the walk from `initial_state` to the success
terminal, both ends counted, and n is the current state's place on it,
`initial_state` being 1. When the template isn't a fixed path, or the
current state isn't on the walk (a directed jump off it, a failure
terminal), the position has no total.

A position with no total counts the route depth. Replay the
state-changing events in order, keeping the route as a list of states: the
initial entry starts it at one state; an ordinary transition or a directed
jump to a different state appends that state; a transition to the same
state does nothing; a rewind to X cuts the route back to just after X's
last place on it, or appends X when it isn't there. The position is the
route's length. On a fixed path walked normally the route depth equals n,
so the two never disagree on the same workflow, and a rewind moves both
back.

Transitions are the `transitioned`, `directed_transition` and `rewound`
events in log order, each as `from` (null for the initial entry), `to`, `at`
(the event's `timestamp` string as written) and `kind` (`ordinary`,
`directed` or `rewind`).

#### Alternatives Considered

**m from the phase list.** `ordered_phases` already exists and every state
appears in it. Rejected because it counts branch arms and failure exits, so
on any template with either it shows a total longer than any run (D5).

**The longest or shortest path on a branching template.** Gives every
workflow a total. Rejected because it's an estimate the PRD rules out: a
total must be the fixed path's length, and which arm a run takes isn't known
until it takes it.

**Checking only the walk from `initial_state`.** Cheaper, and it gives the
same m on every template where the walk is the whole graph. Rejected because
a loop between two states off that walk, reachable by a directed jump, would
still yield a total, which R5 forbids for any template with a loop between
distinct states.

**Counting transitions as the no-total position.** Simple and monotonic.
Rejected because it grows on a rewind and on every pass round a loop, so it
drifts from where the workflow is.

**Counting distinct states visited.** Stable under loops. Rejected because it
never moves back on a rewind, so a rewound workflow reads further along than
it is.

### Decision 4: The verb, its output, and what it says about each workflow

Resolved inline.

R2, R3 and R7 to R13 and R18 fix what the answer must say; the PRD leaves
the verb name, the order, removed workflows and the stream reconciliation to
this design.

Key assumptions:

- The forward-read design's line "on stderr, the shape `session origin`
  uses" means the object's shape, not its stream: `session origin` prints
  refusals to stdout through `exit_with_error_code`. That design's text is
  corrected to say so.
- `first_held_at` for a workflow held before the release is the tick that
  picked its pointer up, not its creation. That's documented with the field.

#### Chosen: `koto session workflows --harness-session <ID> [--json]`, ordered by first hold, removed workflows marked

The id is a flag, as `koto session anchor open` takes it, and goes through
the anchor id grammar (`^[A-Za-z0-9_-]{1,128}$`, not ending in `-closed` or
`-s<n>`), so a malformed id exits 2 before anything is read. The verb name
says what comes back; the flag keeps it apart from the top-level
`koto workflows`, which lists a store's workflows by name.

Workflows are ordered by `first_held_at` ascending, the `at` of the pointer
under the earliest anchor of the family that holds the workflow, then by
name. A session's workflows appear in the order it took them up, and a new
one appends at the end, so a page doesn't reorder as the agent ticks. The
current workflow is named once, in a top-level `current` field: among the
workflows whose log and template read and whose state isn't terminal, the
one whose latest state-changing event is newest (timestamps parsed, ties to
the later entry in order). Timestamps later than the read's own clock are
taken as the read's clock for this pick and for ordering, so a forged
future time can't pin a workflow as current; the transitions list still
prints them byte for byte. `current` is null when every workflow is
terminal or unreadable, and null when the stop is `hop_cap` or
`request_budget`, since a limit means the true current one might not have
been read. Under `pointers_predate_record`, `broken_hop` or `truncated_tail`
the walk read everything it could reach, so `current` is the pick among those
workflows.

`truncated_tail` says the log of an anchor of the family, or of a workflow
the answer lists, ends in a line that isn't a whole event, so what that line
recorded is in no entry. A limit or a `broken_hop` wins over it, and it wins
over `pointers_predate_record`.

A workflow that's gone from the store is listed with `"read": "removed"`,
never current. When the host's finished record for its name exists and its
`session_id` equals the pointer's `holder_session_id`, the entry carries the
record's state, `terminal: true` and `finished_at`; otherwise those are
null. A workflow with something unreadable is `"read": "partial"` with the
parts named in `unreadable` (`template`, `log`, `link`), and carries
whatever could still be read (R8).

A known id whose family holds nothing prints the normal shape with
`workflows: []` and exits 0. An unknown id (no `anchor-<ID>`, or one that
isn't an anchor) exits 4, prints nothing on stdout, and writes
`{"error":"unknown harness session","command":"session workflows","unknown":["<ID>"]}`
to stderr. Exits 2 and 3 write the same object without `unknown`. The verb
arms no read deadline and takes no `--deadline-secs`, so 4 means only
"unknown" here, whatever it means for `decisions` reads and `session prune`.
The older session reads keep printing refusals to stdout (R20); the guide
says which family prints where.

#### Alternatives Considered

**Leave removed workflows out.** R9 allows it, and it keeps every entry
fully readable. Rejected because koto removes a lone workflow at its success
terminal by default, so a session that finished one workflow and started
another would show only the second, and the review in story 3 would lose the
run that finished.

**Order by latest state change, newest first.** Puts the current workflow on
top. Rejected because the order then changes on every tick, which makes a
page jump, and `current` already names the workflow being worked on.

**Order by the workflow's `created_at`.** The workflow's own start time.
Rejected because a removed workflow has no header to read it from, and
mixing two keys gives an order that isn't one rule.

**Name the verb `koto session held`.** Matches koto's held-by vocabulary.
Rejected because a reader of a script can't tell what it returns;
`workflows` says it.

**Print the refusal on stdout, like `session origin`.** Keeps every koto
refusal on one stream. Rejected because the PRD and the read family put this
family's refusals on stderr, so a program reading `chain`, `reports` and
this verb parses one stream, and stdout stays empty on every failure.

### Decision 5: The read's home, and the forward-read design's open points

Resolved inline.

The forward-read design puts its walk in `koto_session_reader::chain` behind
`ChainSource`, with `LocalDirSource` in the crate and `BucketChainSource` in
koto. Its plan notes left four points open, and each touches this read.

Key assumptions:

- The crate keeps its guard against network access and writes; the bucket
  source lives in koto, in `src/session/chain_source.rs`.
- Counting requests alone doesn't bound a read whose objects include 512 MiB
  logs, so the family's `Limits` gains a total byte budget, and
  `pointers_per_holder` caps an anchor's holds listing as it caps a reports
  holder's dispatched listing.

#### Chosen: `chain::session_workflows` behind `ChainSource`, with `Limits` on every entry point, `request_budget` in exit row 0, and `object_bytes` at 4 KiB

The read is one function, `session_workflows(src, harness, opts)`, in the
same module, so the verb and a linked program can't drift (R14).
`ChainSource` gains `PointerArea::Holds`, a `template` read through the
crate's 32 MiB hardened template read, and a `finished` read of the host's
finished record. The four open points are settled for the whole family:

1. **Limits for `reports()`.** Every walk entry point takes `Limits` through
   an options struct. This read takes `WorkflowsOptions { limits }`, and
   `reports()` becomes `reports(src, name, opts: ReportsOptions { scope,
   limits })`.
2. **`request_budget` as a stop with an exit.** Exit row 0 reads "printed,
   including a `hop_cap` or `request_budget` stop", for every verb in the
   family, and a reports read carries `stop` beside `complete` so a spent
   budget has somewhere to say so.
3. **Type sketches.** The helper types the forward-read design names but
   never sketches are sketched in Solution Architecture: `Want`,
   `NameListing`, `ChainOptions`, `ChainRead`, `ReportScope`,
   `ReportsOptions`, `ReportsRead` and `SupersedeMarker`, along with
   `LinkRecord`, `FinishedRecord`, `PathTemplate` and this read's own types.
   `Stretch` and `HolderReports` keep the shapes that design draws, and
   they're its verbs' to add.
4. **4 KiB against `object_bytes`.** `Limits.object_bytes` defaults to 4 KiB,
   `MAX_LINK_BODY_BYTES`, the cap every link reader enforces today
   (`hierarchy`, `origin`, the continues bucket reader). Pointers and links
   are read under it, logs and templates keep their own 512 MiB and 32 MiB
   caps, and the cost tables price link and pointer reads at 4 KiB.

`Limits` also gains `bytes`, a budget for everything one call reads (1 GiB
by default), because `requests` counts objects, not their size. A holds
listing past `pointers_per_holder` entries, or a call past `bytes`, stops
with `request_budget`: the call's budget ran out before the walk did. The
same rule applies to `chain` and `reports`.

If this design's read lands before the forward-read design's, it creates the
module with these definitions, and that design's phases build on them.

#### Alternatives Considered

**A separate module for the reverse read.** Its own error type, limits and
exit mapping, with no dependency on a design that hasn't landed. Rejected
because two exit tables and two `Limits` would drift, and a program reading
both families would parse two error shapes (D3).

**Keep `object_bytes` at 64 KiB.** Leaves headroom for larger bodies.
Rejected because no writer produces more than 4 KiB and every existing
reader refuses more, so a new reader accepting 64 KiB would accept what koto
itself treats as damage, and the cost table would price the wrong figure.

**Leave `reports()` without `Limits`.** Smaller signature. Rejected because a
test can't lower its caps, the CLI can't pass them, and the rule "every walk
takes `Limits`" would have an exception.

### Decision 6: Walking the anchor family

Resolved inline.

R1 makes the family `anchor-<ID>` and its successors. `current_of_family`
walks `-s2`, `-s3` while each next anchor exists and holds a dispatched-by
link to the one before, with no cap. The read needs a bounded walk that
agrees with it.

#### Chosen: Name order with an anchor-kind check, capped by `Limits.hops`

The read checks `anchor-<ID>` (exit 4 if it's missing or not an anchor),
then probes `anchor-<ID>-s2`, `-s3`, and so on, stopping at the first name
that doesn't exist. A name that exists but isn't an anchor stops the walk
with `broken_hop`. At `Limits.hops` anchors it stops with `hop_cap`. The
anchor id grammar forbids an id ending in `-s<n>`, so no other harness id can
own a successor name, and the read doesn't re-read each successor's
dispatched-by link. A workflow held by several anchors of the family appears
once, under the earliest of them.

#### Alternatives Considered

**Verify each successor's dispatched-by link, as `current_of_family` does.**
Catches a successor whose link was lost. Rejected because it adds one read
per anchor and guards against nothing the name grammar allows; `hold()`
writes held-by links to whichever anchor `KOTO_ANCHOR` names, so a successor
with a lost link still holds its workflows directly.

**Skip gaps and keep probing past a missing successor.** Would find `-s4`
after a removed `-s3`. Rejected because the number of names to probe would
have no natural end short of the cap, and `current_of_family` stops at the
first gap too, so the two would disagree about which anchor is current.

## Decision Outcome

koto writes one small pointer under the live anchor of each hold and reads
it back through the read family's crate module, and everything else is
computed at read time from data koto already has.

On the write side, `hold()` keeps doing what it does and adds one step: in
the live anchor, the one that receives its activity event, it stats
`ctx/koto/holds/<W>` and writes it when it's missing. A tick writes no
pointer under a closed anchor with a successor; the successor's comparison
writes the ones missing there. The step is idempotent, needs no migration, and costs one `stat` on a tick that
finds the pointer and one write on a tick that doesn't. Anchors created as
`new` or as successors carry `holds_recorded: true` in their header, so the
read can tell a family whose pointers are complete from one whose oldest
anchor predates them. Nothing is written by the read. Under
the cloud backend a tick and an anchor open also compare the anchor's
pointers with the bucket and write the missing ones again, with the time the
session was first held (`src/session/holds_check.rs`).

On the read side, `koto session workflows --harness-session <ID>` and the
library function `chain::session_workflows` share one walk: check the first
anchor (exit 4 if it isn't there), walk its successors by name up to
`Limits.hops`, list each anchor's holds, verify each pointer against the
workflow's own held-by link, then read each workflow's state file and
template. Each workflow gets its current state, terminal flag, transitions
with their logged times, and a position: n of m when the template is a fixed
path by the single-successor rule and the workflow is on it, the route depth
with a null total otherwise, unknown when the template can't be read.
Workflows are ordered by first hold; the current one is the live workflow
with the newest state change; removed ones are marked. Old families are
flagged with the family's own `pointers_predate_record` stop, not scanned.

The output is `"v": 1` and shares the family's exit table, its stderr error
object and its `Limits`. Settling the four open points the same way for this
read and for `reports()` keeps the family to one contract: every walk takes
`Limits`, `request_budget` is a stop that exits 0, every named type is
sketched, and pointer and link reads are capped at 4 KiB. No existing
command's output or exit code changes.

## Solution Architecture

### Overview

```
writes (koto, inside calls the agent already makes)
  koto init | koto next under KOTO_ANCHOR -> hold(store, W, A, cmd)
      held-by link in W                        (unchanged)
      held-by link to the family's current anchor when A is closed
                                               (unchanged)
      in the live anchor L only (A, or the family's current anchor when A
      is closed and has one; a closed A with a successor is not written):
        local -> stat <sessions>/<L>/ctx/koto/holds/<W>; write if absent
        cloud -> stat the mirror's <L>/ctx/koto/holds/<Wp>/<W>;
                 if absent, PUT <Lp>/<L>/ctx/koto/holds/<Wp>/<W>
        anchor_activity                         (unchanged)
  koto session anchor open (new | successor) -> header gains
      "holds_recorded": true                    (no extra write)
  koto next | koto session anchor open, cloud -> when due, list
      <Lp>/<L>/ctx/koto/holds/ and PUT the pointers it lacks

reads
  koto session workflows --harness-session <ID> --+
  a program linking koto-session-reader ----------+--> chain::session_workflows
                                                       |-- LocalDirSource (crate)
                                                       +-- BucketChainSource (koto)
```

### Components

- **`koto_session_reader::chain`** (new, or extended if the forward-read
  design landed first). The family's shared types, `ChainSource`,
  `LocalDirSource`, and the new `session_workflows` walk with its output
  types. The per-workflow projection (transitions, current state, position)
  lives in a submodule, `chain::workflow_view`, as pure functions over
  `&[Event]` and a parsed template, so it's testable without a store.
- **Template shape for the path rule.** The crate's template read parses
  `initial_state`, and per state `terminal`, `failure` and
  `transitions[].target`, through the same 32 MiB hardened read. Every other
  template field is ignored, as today.
- **Holds writer** (`src/session/anchor.rs`, beside `hold()`). One function,
  `ensure_holds_pointer(store, anchor, workflow)`, called by `hold()` once,
  for the live anchor that also gets the activity event, after the held-by
  links are made sure of. On the cloud backend `koto init` calls it for a new
  session before it prints, through `anchor::point`, so that its answer can
  say when the pointer wasn't written. `point` puts the links on this host's disk first,
  with no request, so an init stopped while the pointer goes up leaves a
  session the next comparison finds; `hold_but_point` uploads them after the
  answer. An init that attaches to a live session goes through `hold()` after
  its answer, like a tick: another home may be writing to that session, and a
  link in this host's copy ahead of its push would set the two in conflict.
  `ensure_holds_pointer` shares the forward-read design's pointer
  writer, so the local and cloud write rules live in one place. It
  publishes without replacing: when two ticks race on the first write, the
  first pointer and its `at` stay. On the cloud backend it also writes the
  mirror's copy after the PUT succeeds. The held-by link keeps its `?` in
  `hold()`, so a link failure still fails the tick as today; an error from
  `ensure_holds_pointer` doesn't fail the tick, and the next tick finds the
  pointer missing and tries again. When the bucket refused the pointer, the
  tick says so in one line on stderr, unless it ran under `--offline`.
- **Anchor header mark** (`create_anchor` in `src/session/anchor.rs`).
  Sets `holds_recorded: true` when the open is `new` or `successor`.
  `StateFileHeader` gains the optional field, omitted when absent, so older
  readers ignore it under STABILITY.md's additive rule.
- **`BucketChainSource`** (`src/session/chain_source.rs`, new or extended).
  `pointers(A, Holds)` lists `<Ap>/<A>/ctx/koto/holds/`; `template` and
  `finished` read the host's local files, as the CLI does today.
- **The verb** (`src/cli/session_chain.rs`, new or extended). Argument
  checks, source choice by backend, JSON and text rendering, and the exit
  mapping. It's a new subcommand, so no existing parser path changes.

### Key Interfaces

```rust
// koto_session_reader::chain (family types; defined here if not yet present)
pub const MAX_CHAIN_HOPS: usize = 1024;
pub const MAX_OBJECT_BYTES: usize = 4 * 1024;        // == MAX_LINK_BODY_BYTES

pub enum StoreKind { Local, LocalMirror, Bucket }
pub enum LinkKind { Continues, DispatchedBy, HeldBy }
pub enum PointerArea { ContinuedBy, Dispatched, Holds }   // Holds is new
pub enum Stop { HopCap, RequestBudget, BrokenHop, PointersPredateRecord, TruncatedTail }

pub struct Limits {
    pub hops: usize,                // 1024
    pub pointers_per_holder: usize, // 1000 entries per anchor's holds listing too
    pub requests: usize,            // 4096 per call
    pub bytes: u64,                 // 1 GiB read per call, all objects together (new)
    pub fan_out: usize,             // 32 in flight per round
    pub object_bytes: usize,        // 4 KiB per link, pointer or stamp
}

pub struct Pointer { pub holder: String, pub prefix: Option<String>,
    pub holder_session_id: String, pub at: Option<String> }   // `at` is new, optional
pub struct SupersedeMarker { pub by: String, pub at: Option<String> }
pub struct PointerListing { pub pointers: Vec<Pointer>,
    pub superseded_by: Option<SupersedeMarker>,
    pub complete: bool,             // new: false when cut at pointers_per_holder
    pub refused: u32 }              // new: names or prefixes that failed the checks
pub struct NameListing { pub names: Vec<String>, pub complete: bool }
pub struct LinkRecord { pub v: u32, pub peer: String,
    pub peer_session_id: Option<String>, pub at: Option<String> }  // a held-by link body
pub struct FinishedRecord { pub name: String, pub session_id: String,
    pub state: String, pub state_title: Option<String>,
    pub finished_at: String }       // the fields this read uses
pub struct PathTemplate { pub initial_state: String,
    pub states: BTreeMap<String, PathState> }
pub struct PathState { pub title: Option<String>,
    pub terminal: bool, pub failure: bool,
    pub targets: Vec<String> }      // transitions[].target, in template order
pub struct StateChange { pub kind: MoveKind, pub from: Option<String>,
    pub to: String, pub at: String }

pub enum Want {                     // one read a round names up front
    Header(String),
    Link { name: String, kind: LinkKind, peer: String },
    Pointers { name: String, area: PointerArea },
    Events(String),
    StateChanges(String),           // new
    Template { name: String, path: String },
    Finished(String),
}

pub trait ChainSource {
    fn store(&self) -> StoreKind;
    fn header(&self, name: &str) -> Result<Option<StateFileHeader>, ReadError>;
    fn link(&self, name: &str, kind: LinkKind, peer: &str) -> Result<Option<LinkRecord>, ReadError>;
    fn link_peers(&self, name: &str, kind: LinkKind) -> Result<Vec<String>, ReadError>;
    fn pointers(&self, name: &str, area: PointerArea) -> Result<PointerListing, ReadError>;
    fn events(&self, name: &str) -> Result<Vec<Event>, ReadError>;
    fn state_changes(&self, name: &str) -> Result<Vec<StateChange>, ReadError>;  // new
    fn names_with_prefix(&self, prefix: &str) -> Result<NameListing, ReadError>;
    fn stamp(&self, area: PointerArea, prefix: Option<&str>) -> Result<Option<String>, ReadError>;
    fn template(&self, name: &str, path: &str) -> Result<PathTemplate, ReadError>;      // new
    fn finished(&self, name: &str) -> Result<Option<FinishedRecord>, ReadError>;        // new
    fn prefetch(&self, _round: &[Want]) {}
}

pub enum ReadError {
    UnknownName(Vec<String>),                       // exit 4
    InvalidName,                                    // exit 2
    Unreadable { category: String, path: String },  // exit 3 at the family level
}

pub struct ChainOptions { pub drivers: bool, pub limits: Limits }
pub enum ReportScope { Session, Chain }
pub struct ReportsOptions { pub scope: ReportScope, pub limits: Limits }   // reports() gains limits
pub struct ChainRead { pub v: u32, pub store: StoreKind, pub complete: bool,
    pub stretches: Vec<Stretch> }                   // Stretch as the forward-read design draws it
pub struct ReportsRead { pub v: u32, pub store: StoreKind, pub complete: bool,
    pub stop: Option<Stop>, pub holders: Vec<HolderReports> }  // `stop` is new

// this read
pub fn session_workflows(src: &dyn ChainSource, harness: &str, opts: WorkflowsOptions)
    -> Result<WorkflowsRead, ReadError>;
pub struct WorkflowsOptions { pub limits: Limits }

pub struct WorkflowsRead {
    pub v: u32,                       // 1
    pub harness_session: String,
    pub store: StoreKind,
    pub complete: bool,               // stop.is_none() && refused == 0
    pub stop: Option<Stop>,
    pub refused: u32,                 // listed names or prefixes refused
    pub anchors: Vec<AnchorEntry>,
    pub current: Option<String>,
    pub workflows: Vec<WorkflowEntry>,
}
pub struct AnchorEntry { pub name: String, pub holds: Holds }  // Recorded | PredatesRecord
pub struct WorkflowEntry {
    pub name: String,
    pub session_id: Option<String>,
    pub anchor: String,               // earliest family anchor that holds it
    pub first_held_at: Option<String>,
    pub read: ReadState,              // Ok | Partial | Removed
    pub unreadable: Vec<Part>,        // Template | Log | Link
    pub current_state: Option<String>,
    pub terminal: Option<bool>,
    pub finished_at: Option<String>,  // removed workflows with a matching record
    pub transitions: Option<Vec<Transition>>,
    pub position: Position,
}
pub struct Transition { pub from: Option<String>, pub to: String,
    pub at: String, pub kind: MoveKind }      // Ordinary | Directed | Rewind
pub struct Position { pub state: PositionState,   // WithTotal | WithoutTotal | Unknown
    pub n: Option<u32>, pub m: Option<u32> }
```

The output types derive `Serialize` with snake_case names, and the verb
prints them with `serde_json`, so the field names are the JSON contract and
the library and the command can't drift. `PathTemplate` is the parsed
subset the path rule reads. `state_changes` streams a workflow's log and
keeps only the three state-changing event types, so a large log costs read
time but not memory beyond its transitions; `events` stays for the other
verbs. Every read checks an object's size (`fstat` locally, the response
length on the bucket) before taking its body, so `Limits.bytes` stops a
read before an object that would overshoot it, never after.

### The output

```json
{"v": 1, "harness_session": "c41a", "store": "local", "complete": true, "stop": null, "refused": 0,
 "anchors": [{"name": "anchor-c41a", "holds": "recorded"}],
 "current": "deploy-7",
 "workflows": [
  {"name": "review-3", "session_id": "...", "anchor": "anchor-c41a",
   "first_held_at": "2026-12-01T09:58:02.311Z", "read": "removed", "unreadable": [],
   "current_state": "done", "terminal": true, "finished_at": "2026-12-01T10:20:44.002Z",
   "transitions": null, "position": {"state": "unknown", "n": null, "m": null}},
  {"name": "deploy-7", "session_id": "...", "anchor": "anchor-c41a",
   "first_held_at": "2026-12-01T10:21:10.540Z", "read": "ok", "unreadable": [],
   "current_state": "verify", "terminal": false, "finished_at": null,
   "transitions": [
     {"from": null, "to": "plan", "at": "2026-12-01T10:21:10.538Z", "kind": "ordinary"},
     {"from": "plan", "to": "build", "at": "2026-12-01T10:24:51.002Z", "kind": "ordinary"},
     {"from": "build", "to": "verify", "at": "2026-12-01T10:31:07.915Z", "kind": "ordinary"}],
   "position": {"state": "with_total", "n": 3, "m": 5}}]}
```

Every field is always present; a value that doesn't apply is null, so a
program never infers a state from a missing field (R7). Without `--json`
the verb prints one tab-separated line per workflow, name, state, position
(`3/5`, `3`, or `?`) and `current`, `past` or `removed`, then
`incomplete: <stop>` when the read is incomplete. The text form isn't a
stable shape; the JSON is.

| Exit | Meaning for `session workflows` |
|------|---------------------------------|
| 0 | Printed, including an empty list and a `hop_cap`, `request_budget`, `broken_hop`, `truncated_tail` or `pointers_predate_record` stop |
| 2 | Malformed id, no id, an unknown flag |
| 3 | The store or its layout marker can't be read, or an anchor of the family's header, event log or holds listing can't be read |
| 4 | `anchor-<ID>` doesn't exist as an anchor |

Every non-zero exit prints nothing on stdout and writes
`{"error", "command"}` to stderr, plus `"unknown": ["<ID>"]` for exit 4.

### Data Flow

**At a tick.** `koto next W` under `KOTO_ANCHOR=A` reaches `hold()`. The
held-by link is made sure of as today, and `ensure_holds_pointer(A, W)` runs:
a `stat`, and a write only if it's missing. When A is closed and the
family's current anchor is A2, both links are made sure of, as before, but
only A2 gets the pointer, `ensure_holds_pointer(A2, W)`; A is left as it
is. A closed A with no successor gets the pointer itself. The live anchor's
log gets the `anchor_activity` it got before, under the same throttle.

**At a read.** Round 1: the first anchor's state file, header and log
(missing or not an anchor means exit 4; unparseable means exit 3). The log
is parsed only to confirm it's a valid event log, which AC19 needs for its
exit 3, and nothing in the answer comes from it. Round 2: successor state
files, probed by name until the first missing one or the cap; the local
source probes one at a time, and the bucket source probes in batches of
`fan_out`, so it can spend up to `fan_out - 1` requests past the gap.
Round 3: each anchor's holds listing and each listed pointer's body, after
which every workflow has its `first_held_at` and the order is fixed. Round
4: for each distinct workflow, its state file and its held-by link to the
earliest anchor whose pointer names it (then the next such anchor, if that
link is missing); a missing state file adds a `finished` read. Round 5: each
distinct template once, by path. The projection then runs in memory. A
pointer whose workflow exists but holds no matching held-by link is
dropped; one whose link body won't parse lists the workflow with
`unreadable: ["link"]`. On a local store every round runs in order and
`prefetch` is a no-op; the bucket source fans each round out under
`fan_out`.

**When a limit bites.** Each request counts against `Limits.requests` and
each object's size against `Limits.bytes`. Rounds 4 and 5 admit workflows
in order of their earliest pointer's `at`, then by name, and a workflow is
kept only when all its reads fit in what remains. At the first one that
doesn't fit, it and every workflow after it are dropped whole, never
returned half-read, the walk stops with `request_budget`, and `current` is
null. A workflow sorts by its first hold, but never before its own pointer's
time, so every workflow not read sorts at or after the first one not read.
The cut therefore keeps only the read entries that sort strictly before that
workflow's pointer time; one that ties with it is dropped too, since an
unread workflow could tie and come first by name. So the entries returned
are a prefix of the unlimited read's list, and each equals its entry there
(R15): an entry's fields depend only on its own objects and on the anchors
before it in family order, which are read first.

### Read cost

a is the anchors in the family, w the distinct workflows they held, p the
pointers across the anchors (p is at least w, more when a workflow is held
through two anchors), and t the distinct templates.

| Read | Local store | Cloud bucket |
|------|-------------|--------------|
| Unknown id | 1 state-file read | 1 GET |
| Family walk | a state-file reads + 1 `stat` for the missing successor | at most a + 32 requests, in ceil((a + 1) / 32) rounds |
| Holds listings | a directory listings + p pointer reads (4 KiB cap) | a LISTs, then p GETs |
| Workflows | w link reads (4 KiB cap) + w state files + removed workflows' finished records | 2w GETs, one round, plus local finished records |
| Templates | t template reads (32 MiB cap) | t local template reads |
| Total | O(a + p + t) objects | about 6 rounds of O(a + p) requests |

None of it depends on how many other sessions the store holds. A typical
harness session with one anchor, three workflows and two templates opens 14
objects; today's alternative reads every session's header and `ctx/koto/`,
3.1 to 6.0 s at 9,565 sessions. A tick adds one `stat` under its live anchor
when the pointer is there and one write when it isn't.

## Implementation Approach

The read-only pieces and the one piece that changes what a run writes are
kept apart, and the smallest read that answers the first consumer comes
before the rest.

### Phase 1: The per-workflow projection

Pure functions in `chain::workflow_view`: the transitions list, the current
state, the fixed-path rule with n and m, and route depth, plus the template
subset parse through the hardened template read. If the forward-read
design's module isn't in the crate yet, this phase adds only the shared
types this read uses, as sketched above: `Limits`, `Stop`, `StoreKind`,
`LinkKind`, `PointerArea`, `Pointer`, `PointerListing`, `LinkRecord`,
`FinishedRecord`, `PathTemplate`, `StateChange`, `ReadError` and the
`ChainSource` methods this read calls. `ChainRead`, `ReportsRead` and
`ReportsOptions` come with the verbs that return them. Nothing in koto
calls it yet, so it changes no behaviour. It's independent of Phase 2.

Deliverables:
- `koto-session-reader/src/chain/` (module, shared types) and
  `chain/workflow_view.rs`, with unit tests over hand-built event lists and
  templates for every shape AC3 to AC8 name.

### Phase 2: The holds pointer and the anchor mark

`ensure_holds_pointer` in `hold()`, the shared pointer writer if it isn't
there, and `holds_recorded` in `create_anchor`, on both backends: the local
write, and on the cloud backend the mirror check, the checked cross-prefix
PUT and the mirror update. This is the only phase that changes what a koto
command writes, so it stands alone. It's independent of Phase 1.

Deliverables:
- `src/session/anchor.rs` changes and their tests: the pointer appears on
  the first hold and on the first tick of a workflow that lacks it (AC22);
  write and existence-check counts through a counting store, on the local
  backend and on the cloud backend after a PUT (AC27); retention verdicts,
  prune, hierarchy edges and the first hold's activity event are unchanged
  (AC28); a planted symlinked `holds` directory is refused; two racing first
  writes leave the first pointer.
- The pointer goes under the live anchor only, the same anchor that receives
  the activity event, as `hold()` in `src/session/anchor.rs` picks it. A
  tick that names a closed anchor with a successor writes the pointer under
  the successor, and `hold()` itself leaves the closed anchor byte-for-byte
  as it was, which keeps its existing rule that a closed anchor is left as it
  is. Under the cloud backend the successor's comparison, which runs after
  it, can write a missing pointer there (`src/session/holds_check.rs`). A
  tick that names a closed anchor with no successor writes the pointer there,
  beside its activity event, so the read still lists a workflow first held
  there and reads `complete` honestly.

### Phase 3: The minimum read

`chain::session_workflows` over `LocalDirSource` and
`koto session workflows` on the local backend: the family walk, holds
listing, verification, per-workflow entries, `current`, order, the empty
answer, the refusal and the exit table, with the JSON shape complete from
the start. Needs Phases 1 and 2. The CLI usage guide and STABILITY.md's CLI
output section document the shape at `"v": 1` here.

Deliverables:
- `src/cli/session_chain.rs` (or the subcommand beside the family's verbs),
  `docs/guides/cli-usage.md`, `docs/STABILITY.md` (the verb's JSON, the
  holds area, the header mark, the template fields the path rule reads).
- Integration tests for AC1, AC2, AC4, AC6, AC17, AC18, AC25, AC26, and
  AC19's three exit 2 cases.

### Phase 4: Several workflows, damage, removal and old data

The cases that make the answer trustworthy beyond one clean workflow:
damaged templates, logs and links (AC9, AC10), removed workflows with and
without a finished record (AC11), several workflows and two families
(AC12 to AC16), the predating flag on a store written by the previous
release (AC23), AC19's two exit 3 cases, and the object count with 10,000
unrelated sessions (AC24). Its damage tests also plant a holds name that
fails the grammar, a template path that leads outside the template roots
or to a FIFO, a future timestamp, and 1,001 junk pointers beside a real
one. Needs Phase 3.

### Phase 5: Library parity on the bucket, and limits

`BucketChainSource` gains the holds listing, `template` and `finished`, the
verb uses it on the cloud backend, and the stops under lowered limits are
tested (AC20, AC21). `reports()` gains `ReportsOptions` and its output gains
`stop` if the forward-read design's verbs exist by then; if not, the
signature lands with them. Needs Phase 3.

## Security Considerations

The verb and the library function only read. The one write added to
`koto init` and `koto next` is a small file under an anchor the caller
already names. The rules below keep both from becoming a way to read or
write outside what the caller already could.

**What the read trusts.** Everything it opens was written by some other
process: anchors, logs, templates, pointers, links, finished records and,
on the cloud backend, bucket keys and bodies. Each object goes through the
crate's size-capped hardened read, which refuses a symlink at the file, never
blocks on a FIFO or device, and keeps one workflow's damage on its own entry.
On top of that:

- A name from a holds listing, and a bucket prefix, is checked against the
  session-name grammar before it's joined into a path or a key. One that
  fails is refused: it's counted in `refused`, the answer reads
  `complete: false`, and it's never a reason to read outside the store. The
  local source also refuses a `holds` directory, or any directory on the
  way to it, that is a symlink.
- A template path comes from the workflow's header, so the read confines
  it: the path must resolve, with no `..` component, inside koto's template
  cache directory, where `koto init` compiles every template it starts, and
  name a regular file. Anything else makes the template `unreadable`. The
  path and the file's bytes never appear in the output or in an error,
  which carries a fixed category and a store-relative path, the rule
  STABILITY.md already sets for the crate.
- Pointer bodies are compared and sorted on, never printed. An `at` that
  doesn't parse as an RFC 3339 time reads as absent and sorts last, and
  `holder_session_id` is held to the 4 KiB object cap like the rest of the
  body. Every parsed time, from a pointer or a log, is clamped to the
  read's own clock before it orders workflows or picks `current`.
- The output is a fixed list of fields: names, session ids, states,
  transition times, `first_held_at`, `finished_at` and a removed workflow's
  last state. Event payloads, evidence, context values, directives,
  `execution_dir` and a finished record's `result` never reach it. The text
  form escapes control characters in names and states; the JSON form is
  escaped by `serde_json`. State names come from template authors, and the
  guide says so: a page or an agent that consumes the output treats every
  string in it as data, never as markup or instructions.

**Bounded work.** `Limits.requests` counts objects, so the read also honours
`Limits.bytes` and `pointers_per_holder`, and stops with `request_budget`
when either runs out, checking each object's size before taking its body.
`state_changes` streams a log and keeps only its transitions, so peak memory
follows the transitions, not the log's size. The route replay keeps each
state's last place in a map, so it's linear in the log, and the fixed-path
check is linear in the template's states, since each state has at most one
forward target once the first condition holds. A hostile pointer count
costs bounded time and memory.

**The write.** `ensure_holds_pointer` opens the anchor's directory by name
from the sessions directory's handle and never creates it: a missing anchor
directory or state file ends the write, so a tick racing retention can't
recreate a removed anchor. Below the anchor it opens or creates each
directory down to `ctx/koto/holds/` from a directory handle with
`O_NOFOLLOW | O_DIRECTORY`, refuses a directory or target owned by another
OS user, creates its temporary file with `O_EXCL` under a random name and
mode 0600, and publishes it without replacing an existing pointer. These
are the forward-read design's pointer rules, stated here so this design
doesn't depend on that one landing first. The tests that plant each case
are in Phases 2 and 4.

**Attribution is a claim.** `KOTO_ANCHOR` is an environment value, and koto
checks only that it names an anchor. The pointer and the workflow's held-by
link are written by the same caller, so checking one against the other
catches stale and damaged pointers, not a deliberate false claim. The answer
lists the workflows that say they ran under this harness session, and
`current` is the one of those with the newest state change; a program that
acts on `current` should treat it as that.

Two things follow that a caller should know. A process that runs koto many
times under one anchor can fill its holds listing past `pointers_per_holder`;
the read then stops with `request_budget`, keeps the workflows that fit and
says it's incomplete, so a flood can push real workflows out of an answer
but can't do it silently. And someone who can delete a pointer or edit an
anchor header can hide a workflow while the answer still reads
`complete: true`. So `complete` means no stop and no refused name, not that
nothing is missing; the guide and STABILITY.md word it that way. Setting
`KOTO_ANCHOR` takes running koto as the store's user, which already means
writing that user's session files. koto's local store is a single-user
directory, so a flood or a forged time needs no power that user's own
processes lack, the same footing today's `hierarchy` stands on.

**Cloud backend.** The bucket's credentials are the boundary for what can
be reached, and the workspace is the boundary for what's read. The pointer
PUT and the read's GETs and LISTs go through the same client and
credentials as every other koto bucket call. Since one credential can reach
more than one workspace, the read follows a pointer's `<Wp>` only when it's
the host's own workspace prefix or one its koto configuration lists; any
other prefix is refused and counted, and nothing under it is read. For
now the cloud backend follows only the host's own workspace prefix: the
configuration-listed prefixes aren't read yet
([#870](https://github.com/tsukumogami/koto/issues/870)). A
pointer naming a prefix the bucket refuses reads as an unreadable link on
that workflow (R8), not as exit 3.

**Residual risk accepted.** An older koto binary ticking under a marked anchor
writes no pointer, and the answer doesn't flag it. A family with an anchor
from before the release reads incomplete until that anchor is removed.
Exit 4 against exit 0 reveals whether an anchor exists for an id, as
`session origin` does for a session name today. Session ids appear in the
output as they do in `koto status`; on every backend they identify a
session and are never accepted as a credential.

## Consequences

### Positive

- A program holding a harness session id gets the session's workflows,
  states, logged transition times and positions in one call that opens a
  dozen objects for a typical session, where today it would scan the whole
  store at several seconds a call.
- The pointer self-heals. Because `hold()` checks on every tick, a pointer
  this host never wrote comes the next time the workflow ticks, and
  pre-release workflows need no migration step. One the bucket lost is
  written again by a comparison under the anchor, which is due ten minutes
  after the last complete one.
- A total is shown only when it's the fixed path's length, and the route
  depth moves back on a rewind, so neither number ever runs ahead of the
  workflow.
- The family gets one contract: the four open points are settled for every
  entry point, not just this one, and the types the forward-read design
  named are sketched in one place.
- The read and the pointer a tick writes changed no existing command's
  output or exit code. What came later for a pointer the bucket refused or
  lost does: `koto init` can answer with `pointer_owed`, `koto next` and
  `koto session anchor open` can warn on stderr, and a command whose
  comparison is the first to meet a version floor above this koto ends with
  exit 3.

### Negative

- Every `koto init` and `koto next` under an anchor pays one more `stat`,
  under the live anchor, forever, even once every workflow has its pointer.
- Families with an anchor from before the release read
  `pointers_predate_record` until those anchors are removed, and a
  workflow that never ticks again stays missing from their answer.
- A `reopened` anchor always reads `predates_record`, even when everything
  it ever held was ticked by this release.
- `first_held_at` for a workflow picked up from before the release is its
  pickup tick, so such a workflow can sort after one that started later.
- A removed workflow whose finished record is gone, or that was removed on
  another host, shows no last state, since finished records never sync.
- An older koto binary ticking a workflow under a marked anchor writes no
  pointer, and the answer doesn't flag it.
- The verb's refusals go to stderr while the older session reads' go to
  stdout, so koto has two refusal streams by command family.
- Attribution is by claim: a process that sets `KOTO_ANCHOR` can add a
  workflow to an answer, or flood the holds listing until real workflows
  fall past the cap.

### Mitigations

- The `stat` is local on both backends (the cloud backend checks its
  mirror and updates it after its one PUT), so a tick that finds the
  pointer adds no network request for it. The comparison with the bucket, when
  one is due, adds one listing per 1,000 pointers of the anchor and one PUT
  per missing pointer.
- A flooded listing stops the read with `request_budget` and `complete:
  false`, so the loss is always reported, and the guide tells consumers to
  treat `current` as the claimed workflow with the newest change.
- The flag is the family's own stop value, so a caller already handling the
  forward-read verbs handles it, and `hierarchy` remains for a one-off full
  view of an old session.
- The guide documents the `first_held_at` meaning for picked-up workflows
  and the two refusal streams, by family.
- Mixed binaries on one host are already outside what the forward-read
  design's stamps promise; the release notes say the hook and the agent
  should run the same koto.
