---
schema: prd/v1
absorbed:
  - docs/briefs/BRIEF-koto-session-workflow-read.md
status: Done
problem: |
  A program that holds an agent harness session's id can't ask koto which
  workflows that session runs or where it is in each. koto records the link
  only inside the workflow, so the answer today means scanning every session
  in the store, seconds at a few thousand sessions, and rebuilding the current
  state, the transitions and the position by hand, where each step has a trap.
goals: |
  A program names a harness session once and gets back, by field, each
  workflow the session ran, its current state, the transitions it passed with
  the times koto's event log records, and its position: n of m where the
  template fixes the path, a position with no total where it branches. A known
  session with nothing running reads as empty, an unknown one as a refusal,
  the read's cost follows that session's own workflows, and nothing koto
  prints today changes.
---

# PRD: Reading a harness session's workflow and position

## Status

Done

Absorbed [BRIEF](docs/briefs/BRIEF-koto-session-workflow-read.md); carried in Absorbed Brief.

## Absorbed Brief

The framing behind these requirements: a program that holds a harness
session's id should be able to ask koto, once, what that session is doing in
koto, and get the answer by field rather than by scanning the store and
rebuilding state by hand. The user outcome is the one in Goals: which
workflows the session runs, each one's state, the transitions it passed with
the times koto's log records, and how far along it is, as "step 3 of 7" where
the template fixes the path and "step 3" where it branches, never with a total
someone had to guess. A known session with nothing running reads as empty and
an unknown id as a refusal, so a caller can tell "nothing yet" from "wrong
id", and nothing that reads koto today sees a change.

Three journeys tested that outcome, and each became stories and criteria
below: a task page showing where its agent is (story 1; AC1, AC4, AC17), a
test asserting on the state a run reached and failing on a mistyped id (story
2; AC1, AC2, AC18), and a developer reviewing a finished session that ran two
workflows (story 3; AC12, AC6). The scope boundary drew the line at the
reverse read itself and whatever koto must record inside calls it already
makes; the forward reads, the consumer's rendering, titles, estimates and
the current state's gates and directives stayed out, as Out of Scope lists.
The questions the framing left to this document were how old data reads, how
several workflows are ordered and marked, and which states count toward m;
R17, R10 and R5 with R6 answer them, with the mechanism left to the design.

## Problem Statement

An agent harness session (a Claude Code session, say) drives koto workflows.
When it starts, the harness hands koto its own session id: the session-start
hook runs `koto session anchor open --harness-session <ID>`, which opens an
anchor session named `anchor-<ID>`. When an anchor closes and the harness
session goes on, koto opens a successor, `anchor-<ID>-s2`, then `-s3`. When
the agent runs `koto init` or `koto next`, koto writes a held-by link,
`koto/links/held-by/<anchor>`, into the workflow session.

That link points one way. It lives in the workflow; the anchor gets only a
throttled activity event, at most once per tenth of the idle period (about 17
hours at the default), so no anchor lists the workflows it held. A program
holding the harness session id has nowhere to start. It has to read every
session in the store, keep the ones whose held-by link names an anchor of
that family, then read each event log, find the current state, list the
transitions, load the compiled template and work out how far along the
session is.

Each step has a trap. A whole-store read takes time that grows with the
store: `koto session hierarchy`, which reads the store the same way, takes
2.9 s at 1,381 sessions and passes 10 s at about ten thousand under load
(koto#843). The current state comes from three event types, not one. And
the phase list koto already projects from a template lists every state,
branch arms and failure exits included, so its length isn't a path length,
and the load behind it skips koto's hardened template read (koto#770). A
caller that gets any of this wrong shows a position the workflow isn't in, or
a total that isn't real.

The first program that needs the answer is a page that shows a task's current
workflow position. Tests that drive a harness session through a workflow need
the same answer to assert on.

## Goals

A program that holds a harness session id asks koto once and learns what that
session is doing in koto: which workflow or workflows it runs, the state each
is in, the transitions it passed and when, each time equal to koto's own
event log, and how far along it is. Where the template fixes the path the
program can show "step 3 of 7"; where it branches it shows "step 3" and never
a total it would have had to guess. Every value comes by field, so the
program never matches wording.

A known harness session that runs nothing reads as empty, not as an error, and
an id koto has never seen reads as a refusal that names it. The read's cost
depends on that session's own workflows, not on how many sessions the store
holds. Everything that reads koto today keeps getting exactly what it got
before.

## User Stories

1. **A task page shows where its agent is.** As the author of a page that
   tracks a running task, I want to ask koto for the task's harness session's
   workflow position on each refresh, so that the page shows the workflow's
   name, its current state and "4 of 9", then "5 of 9" with koto's recorded
   time after the agent ticks, and "nothing running" before the agent starts
   a workflow.
2. **A test checks the state a run reached.** As the author of an end-to-end
   test, I want to start a harness session, have its agent run a workflow
   through three states, and assert by field on the workflow, its current
   state and its transitions with times equal to the event log, so that the
   test breaks on a wrong state and not on changed wording. A mistyped
   session id should fail the test on a refusal naming that id, not on an
   empty list.
3. **Reviewing a finished session's history.** As the developer who ran a
   harness session that has ended, I want to see that it ran two workflows one
   after the other, which one is current and which ended, the terminal state
   the first reached, and the second one's position with no total because its
   template branches, so that I know what the session did in koto without
   opening each workflow.
4. **A program links the read instead of running it.** As the author of a
   program that already links koto's read-only session reader library, I
   want the same answer from a function call, against a local store or a
   bucket store, so that I don't spawn a process per refresh.

## Requirements

The read family named below is the one defined in
`docs/designs/DESIGN-koto-holder-and-reports-reads.md`: its exit table, its
stderr error object `{"error", "command", "unknown": [...]}`, its limits
(hops, requests, objects per holder, object bytes) and its stop values
(`hop_cap`, `request_budget`, `broken_hop`, `pointers_predate_record`, and
`truncated_tail`, which only `session workflows` gives). Where
a requirement leaves a choice to the design, the design states it once and
every criterion below that depends on it tests the one stated outcome.

### Functional

- **R1. Lookup by harness session id.** The read takes a harness session id,
  the same value `koto session anchor open --harness-session` takes and
  checked by the same id grammar, and answers about the workflows held by
  every anchor in that id's family: `anchor-<ID>` and each successor
  (`-s2`, `-s3`, ...). An id is known when `anchor-<ID>` exists in the store
  as an anchor, open or closed.
- **R2. Workflow identity.** Each workflow in the answer is named by its koto
  session name in its own field.
- **R3. Current state.** Each workflow carries its current state, the same
  value `koto status` reports as `current_state` for it, and a field saying
  whether that state is terminal.
- **R4. Transitions.** Each workflow lists every state-changing event in its
  event log, in log order, starting with the entry into the initial state:
  the state it left (null for that first entry), the state it entered, the
  time exactly as the event log records it, and a field naming the kind of
  move (an ordinary transition, a directed jump, or a rewind). Events that
  don't change state (evidence, gates, context writes) aren't listed.
- **R5. Position with a total.** When the workflow's template has a fixed
  path and the current state is on it, the workflow carries a position n and
  a total m, where m is the number of states on that path and n is the
  current state's place on it, counting the initial state as 1. A workflow at
  the path's success terminal reads m of m. The rule that decides "fixed
  path" is stated once, in the design; it never yields a total for a
  template with a loop between distinct states, with more than one success
  terminal, or with no success terminal.
- **R6. Position without a total.** When the template branches, or the
  current state isn't on the fixed path, the workflow carries a position and
  a null total. The answer never carries a total that isn't the fixed path's
  length. What the position counts is defined once, in the design, and is
  computed only from the workflow's event log and template, so two reads with
  no new event between them give the same value.
- **R7. Position states by field.** A field tells apart the three position
  states: known with a total (R5), known without a total (R6), and unknown
  (R8). A program never infers the state from which fields are present.
- **R8. One workflow's damage stays with that workflow.** When something that
  belongs to one workflow can't be read (its template is missing, malformed
  or over koto's 32 MiB template read cap; its event log is malformed or
  over koto's log read cap; its held-by link or the record that points to it
  is malformed), that workflow is listed with a field saying what couldn't be
  read, and every other workflow in the answer is unaffected. A workflow with
  a readable event log and an unreadable template still carries its current
  state and transitions, with an unknown position. The read exits 0.
- **R9. Workflows that are gone.** A workflow the family held that no longer
  exists in the store (removed by cleanup, say) never makes the read fail and
  is never current. The design fixes whether it is left out or listed as
  removed by a field.
- **R10. Several workflows, and which is current.** When the family held more
  than one workflow, each appears once, in an order the design fixes and that
  is computed only from stored data. Current means: of the workflows whose
  state isn't terminal and that can be read, the one whose latest
  state-changing event is newest. Every other workflow is past. When every
  workflow is terminal, none is current. A workflow held by two families
  appears in each family's answer, and whether it is current is worked out
  per family.
- **R11. Empty answer.** When the id's anchor family exists and holds no
  workflow, the read prints its normal shape with an empty list and exits 0.
- **R12. Refusal.** When `anchor-<ID>` doesn't exist as an anchor, the read
  exits 4, prints nothing on stdout, and writes the read family's error
  object to stderr, naming the id in its `unknown` list.
- **R13. The rest of the exit table.** A malformed id or a usage error (a
  missing id, an unknown flag) exits 2. A store koto can't read, or an
  anchor of the family whose header or event log can't be read, exits 3.
  Both use the read family's stderr error object.
- **R14. Library entry point.** The same read is callable from koto's
  read-only session reader library, against the local store and the bucket
  store, and gives the same answer the command prints, refusals and empty
  answers included.
- **R15. Limits and stops.** The read honours the read family's limits. When
  it stops early it says why with one of the family's stop values, and each
  workflow it did return is complete and equal to that workflow's entry in an
  unlimited read.
- **R16. Records written inside existing calls.** Whatever koto writes so
  that the read doesn't scan the store is written inside commands that
  already write a workflow (`koto init`, `koto next`), never by the read and
  never by `koto session anchor open` or the session-start hook. It is
  written on any such call that finds it absent, not only when the held-by
  link is new.
- **R17. Data from before the record.** Workflows held before the release
  that adds R16's record are either found or reported as possibly missing by
  a named field; they're never left out in silence. The field is set only for
  a family with an anchor opened before that release, and absent for a
  family whose anchors were all opened under it. A live workflow gains the
  record on its next `koto init` or `koto next`, with no manual migration. A
  workflow that is never ticked again (finished, parked or cancelled) is
  covered by the same rule: found, or flagged.
- **R18. Versioned shape.** The output carries `"v": 1` and is documented
  next to the read family's other outputs as a stable parseable shape. Adding
  a field doesn't change `v`; removing or renaming one does.

### Non-functional

- **R19. Cost follows the session, not the store.** For a family whose
  workflows all carry R16's record, the number of store objects the read
  opens depends on those workflows and their event logs, and doesn't grow
  with the number of other sessions in the store. If the design answers R17
  with a slower path, that path runs only for a family that R17's field
  would flag, and the answer says by a field that it ran.
- **R20. No change to existing commands.** Every existing koto command prints
  the same output and exits with the same codes as before, `koto status`
  included.
- **R21. Hardened reads.** The read loads anchors, links, records, event logs
  and templates through koto's size-capped store reads. No input crashes the
  read; R8 and R13 say what each failure produces.
- **R22. Bounded cost on a tick.** A `koto init` or `koto next` that finds
  the record present for every holding anchor does no more store writes than
  it does today, and at most one extra existence check per holding anchor. A
  call that finds the record absent writes it with at most one extra store
  write per holding anchor.
- **R23. No side effects on other koto behaviour.** The record changes no
  retention verdict, adds no hierarchy edge, and doesn't suppress or delay
  the anchor's activity events.

## Acceptance Criteria

Counts of store writes, existence checks and objects opened are taken through
a counting wrapper around the store in the test, where one object is one
file or bucket object, however many lines it holds.

- [ ] **AC1 (R1, R2, R3).** A test opens an anchor for harness id H, runs
      `koto init` and two `koto next` ticks on one workflow under it so the
      workflow has passed three states, then runs the read for H. The output
      parses as JSON with `"v": 1`, holds exactly one workflow whose name field
      equals the workflow's session name, whose current-state field equals
      `current_state` from `koto status` for that workflow, and whose
      terminal field is false. Ticking it on to a terminal state flips the
      terminal field to true.
- [ ] **AC2 (R4).** In AC1's output, the workflow's transitions list has one
      entry per `transitioned`, `directed_transition` or `rewound` event in
      its event log, in log order, the first with a null source state, and
      each entry's time string is byte-equal to that event's timestamp in the
      log.
- [ ] **AC3 (R4).** A workflow that made one ordinary transition, one
      directed jump and one rewind lists three entries after its initial
      one, and the kind field reads ordinary, directed and rewind
      respectively.
- [ ] **AC4 (R5).** For a template whose states form one chain of length m
      from the initial state to one success terminal, a workflow reads n = 1
      at the initial state, n = 3 at the third state, and n = m at the
      terminal, each with total m. After a rewind from the third state to the
      second, it reads n = 2.
- [ ] **AC5 (R5).** A template whose only extra edges are self-loops, edges
      into terminals marked as failures, or several conditional edges to the
      same next state reads as a fixed path, with the same m as the chain
      without those edges.
- [ ] **AC6 (R5, R6).** Each of these templates gives a null total at every
      state: a state with two distinct forward targets; a loop between two
      distinct states; two success terminals; no success terminal; a failure
      exit whose terminal isn't marked as a failure.
- [ ] **AC7 (R6).** On a fixed-path template, a workflow moved by a directed
      jump to a state that isn't on the chain reads a position and a null
      total. On a branching template, two reads with no event between them
      give the same position value.
- [ ] **AC8 (R7).** Across AC4, AC6 and AC9, the position-state field reads
      known with a total, known without a total, and unknown respectively.
- [ ] **AC9 (R8).** In a family holding workflows A and B: deleting A's
      compiled template, replacing it with invalid JSON, or growing it past
      32 MiB leaves A listed with its current state, its transitions, an
      unknown position and a field naming the template; B reads as it did
      before; the read exits 0.
- [ ] **AC10 (R8).** In the same family, making A's event log invalid, or A's
      held-by link body invalid JSON, lists A with a field naming what
      couldn't be read, leaves B as it was, and exits 0.
- [ ] **AC11 (R9).** After a workflow the family held is removed from the
      store, the read exits 0, the removed workflow isn't marked current, and
      it is omitted or marked removed, whichever the design states.
- [ ] **AC12 (R10).** A harness session that runs workflow A to a terminal
      state, then starts workflow B, reads both, in the design's order, with
      A past and terminal and B current and not terminal.
- [ ] **AC13 (R10).** A harness session that starts A, leaves it at a
      non-terminal state, starts B and ticks it, then ticks C, reads three
      workflows in the design's order, with only C current and A and B past.
      Running the read twice gives the same order.
- [ ] **AC14 (R10).** A family whose workflows are all terminal reads none of
      them as current.
- [ ] **AC15 (R10).** A workflow ticked under anchors of two harness ids
      appears in both ids' reads.
- [ ] **AC16 (R1).** A workflow first held through `-s2`, and another first
      held through `-s3`, both appear in the read for the same harness id as
      workflows held through the first anchor. With the first anchor closed
      and the successor holding a running workflow, the read for the id still
      lists that workflow as current.
- [ ] **AC17 (R11).** For a harness id whose anchor is open and which has run
      no `koto init` or `koto next`, the read prints the `"v": 1` shape with an
      empty workflow list and exits 0.
- [ ] **AC18 (R12).** For a harness id koto has never opened an anchor for,
      the read exits 4, prints nothing on stdout, and stderr parses as JSON
      with `error`, `command` and an `unknown` list that contains the id.
- [ ] **AC19 (R13).** An id that fails the harness id grammar, a call with no
      id, and a call with an unknown flag each exit 2. A store the test makes
      unreadable through a fault-injecting store, and an anchor whose event
      log is invalid, each exit 3. All four print the family's stderr error
      object.
- [ ] **AC20 (R14).** For the stores from AC1, AC12, AC17 and AC18, the
      library call returns a value whose JSON form is equal to the command's
      stdout, or an error equal to the command's stderr object, against the
      local store and against a bucket store holding the same sessions.
- [ ] **AC21 (R15).** With the hop limit set to 1 for a family with a `-s2`
      successor, and with the request limit set below what the read needs,
      each read returns a stop value of `hop_cap` and `request_budget`
      respectively, exits as the family's exit table says, and every workflow
      it returns equals that workflow's entry in an unlimited read.
- [ ] **AC22 (R16).** A workflow whose held-by link exists but whose record
      is missing gains the record on its next `koto next`. Running the read,
      `koto session anchor open`, and the session-start hook writes no record.
- [ ] **AC23 (R17).** A store written by the previous koto release holds a
      running workflow R and a finished workflow F under an anchor for H.
      Under the new release, the read either lists both or sets the named
      field saying workflows may be missing. After one `koto next` on R, R is
      listed. F, never ticked again, is either listed or still covered by the
      field. For an id whose anchor was opened under the new release, the
      field is absent.
- [ ] **AC24 (R19).** For a family whose workflows all carry the record, the
      read for H opens the same number of store objects in a store holding
      only H's sessions and in the same store with 10,000 unrelated sessions
      added, and the slow-path field is absent. If the design has a slow
      path, AC23's read sets that field.
- [ ] **AC25 (R20).** The existing CLI snapshot and golden-output tests pass
      unchanged, and no existing command's exit codes change in the test
      suite.
- [ ] **AC26 (R18).** docs/STABILITY.md lists the read's output at `"v": 1`
      with its fields, beside the read family's other outputs, and states that
      adding a field leaves `v` unchanged.
- [ ] **AC27 (R22).** Counted through the store wrapper, a `koto next` on a
      workflow whose record exists for its one holding anchor performs the
      same number of writes as on the previous release and at most one more
      existence check. The `koto init` that first holds a workflow, and the
      first `koto next` on a workflow that lacks the record, each perform at
      most one more write than on the previous release.
- [ ] **AC28 (R23).** For a store with anchors and held workflows, the
      retention verdicts and the hierarchy edges koto reports are the same
      before and after the records are written, and the first hold of a
      workflow under a fresh anchor still appends the anchor's activity event.

## Out of Scope

- **Changing any existing output.** No change to the output or exit codes of
  an existing command, `koto status` included; the new read is a separate
  verb.
- **The page or program that shows the position.** This feature gives it the
  data; how it renders "4 of 9" is the consumer's.
- **The forward reads.** A workflow's holders, drivers, successors and direct
  reports belong to `docs/designs/DESIGN-koto-holder-and-reports-reads.md`, and
  so do that design's own records.
- **Naming the harness session.** The read keys on the id; a title is the
  forward-read design's concern.
- **Estimates.** No remaining total for a branching template and no time to
  finish.
- **What the current state asks for.** Gates, evidence, decisions and
  directives stay with `koto next` and `koto status`. The read says where a
  session is, not what it must do next.
- **Harnesses that don't hand koto a session id.** A workflow run with no
  anchor can't be found from a harness session and isn't made findable here.
- **Following a harness session across a new id.** When the harness clears
  its context or resumes under a new id, koto opens a new anchor family
  linked to the old one. The read answers for the id it's given; walking to
  linked families is later work.

## Known Limitations

- The read finds only workflows that an anchor held. A workflow ticked with no
  `KOTO_ANCHOR` in its environment, a child created by koto's scheduler that
  no agent has ticked yet, or a session ticked only by koto's own sessions,
  doesn't show up.
- Once retention removes `anchor-<ID>`, the id reads as unknown, even if
  workflows it held remain.
- Workflows held before the release that adds the record, and never ticked
  again, are either found by a slower path or flagged as possibly missing,
  depending on what the design picks for R17.
- A directed jump or a rewind can take a workflow off its fixed path; it then
  reads without a total until it's back on the chain.
- A template whose failure exits aren't marked as failures reads as branching,
  so it gets no total. That's the safe side: no wrong m is ever shown.

## Decisions and Trade-offs

- **Key on the harness session id, not the anchor name.** The caller holds
  the harness id, not koto's anchor names, and an id spans successors. The
  alternative, taking an anchor name, would push the successor walk onto every
  caller.
- **A position with no total instead of an estimate.** A branching template
  has no honest m before the run ends. Guessing one (the longest path, the
  phase-list length) shows a number that turns out wrong, which is worse than
  showing none. The page shows "step 3" and that's correct.
- **n comes from where the workflow is, not how many moves it made.** A rewind
  moves n back and a directed jump can skip ahead, so counting transitions
  would drift from the template. R5 ties n to the current state's place on
  the chain.
- **Current is the newest live workflow.** R10 picks the non-terminal
  workflow with the newest state change, because that's what the agent is
  working on now. The alternatives were the workflow held by the newest
  anchor (wrong when an agent goes back to an older workflow) and every
  non-terminal workflow (no single answer for the page to show).
- **Damage stays local.** R8 lists a workflow it can't fully read instead of
  failing the read, so one bad template or log doesn't blank the page for a
  session that runs several workflows. Damage to the anchor family itself
  still exits 3, since nothing in the answer would be trustworthy.
- **Bounded cost is a requirement; the record is a means.** R19 fixes the
  cost, and R16, R22 and R23 fix where any record may be written and what it
  may cost or disturb. Whether the record is a pointer under the anchor, and
  what it looks like, is the design's call, and the design must say how that
  sits with the forward-read design's rejection of keying records by an
  anchor.
- **Pre-record data is never silent.** R17 lets the design choose between a
  fallback scan and a named flag, and rules out the one answer that misleads:
  an empty list that's empty because the record didn't exist yet.
- **The refusal follows the read family.** R12 and R13 use the forward-read
  design's stderr error object and exit table rather than the stdout refusal
  some older `koto session` reads print, so programs reading both families
  parse one shape. The design reconciles this with the older reads and keeps
  exit 4 meaning only "unknown" for this verb.
- **Smallest useful read first.** The first consumer needs the workflow, its
  current state, its transitions with times and n of m (AC1, AC2, AC4, AC6,
  AC17, AC18). Those come first, with the record that keeps them from
  scanning. Library parity against a bucket store, limit-driven stops and the
  pre-record path can land in later pieces, each complete when it lands.
- **A separate verb, not more fields on `koto status`.** `koto status` reads
  one workflow by name and its output is already relied on; R20 keeps it as
  it is.
