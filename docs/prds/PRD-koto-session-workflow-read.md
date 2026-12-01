---
schema: prd/v1
status: Draft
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
upstream: docs/briefs/BRIEF-koto-session-workflow-read.md
---

# PRD: Reading a harness session's workflow and position

## Status

Draft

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

## Requirements

### Functional

- **R1. Lookup by harness session id.** The read takes a harness session id,
  the same value `koto session anchor open --harness-session` takes and
  checked by the same id grammar, and answers about the workflows held by
  every anchor in that id's family: `anchor-<ID>` and each successor
  (`-s2`, `-s3`, ...). An id is known when `anchor-<ID>` exists as an
  anchor.
- **R2. Workflow identity.** Each workflow in the answer is named by its koto
  session name in its own field.
- **R3. Current state.** Each workflow carries its current state, the same
  value `koto status` reports as `current_state` for it, and whether that
  state is terminal.
- **R4. Transitions.** Each workflow lists every state-changing event in its
  event log, in log order, starting with the entry into the initial state:
  the state it left (null for that first entry), the state it entered, the
  time exactly as the event log records it, and what kind of move it was (an
  ordinary transition, a directed jump, or a rewind). Events that don't
  change state (evidence, gates, context writes) aren't listed.
- **R5. Position with a total.** When the workflow's template has a fixed
  path and the current state is on it, the workflow carries a position n and
  a total m, where m is the number of states on that path and n is the
  current state's place on it, counting the initial state as 1. The rule
  that decides "fixed path" is stated once, in the design, and the same
  template always gets the same answer.
- **R6. Position without a total.** When the template branches, or the
  current state isn't on the fixed path, the workflow carries a position and
  a null total. The answer never carries a total that isn't the fixed path's
  length. What the position counts is defined once, in the design, and holds
  for every workflow.
- **R7. Template that can't be read.** When a workflow's template is
  missing, unreadable or over koto's template read cap, the workflow still
  carries its name, current state and transitions, and a field says its
  position is unknown. No guessed value appears.
- **R8. Workflows that are gone.** A workflow the family held that no longer
  exists in the store (removed by cleanup, say) never makes the read fail.
  The design fixes whether it is left out or listed as removed by a field.
- **R9. Several workflows.** When the family held more than one workflow,
  each appears once, in an order the design fixes and documents. Each is
  marked current or past and terminal or not, and at most one is current.
- **R10. Empty answer.** When the id's anchor family exists and holds no
  workflow, the read prints its normal shape with an empty list and exits 0.
- **R11. Refusal.** When koto has no anchor for the id, the read exits 4 and
  writes the read family's error object to stderr, naming the id in its
  `unknown` list.
- **R12. The rest of the exit table.** A malformed id or a usage error exits
  2; a store koto can't read exits 3. Both use the read family's stderr error
  object.
- **R13. Library entry point.** The same read is callable from koto's
  read-only session reader library, against the local store and the bucket
  store, and gives the same answer the command prints.
- **R14. Limits and stops.** The read honours the read family's limits. When
  it stops early it says why, with a value from the family's stop list, and
  what it returned before stopping is still correct.
- **R15. Records written inside existing calls.** Whatever koto writes so
  that the read doesn't scan the store is written inside commands that
  already write a workflow (`koto init`, `koto next`), never by the read and
  never by the session-start hook. It is written whenever it is absent, not
  only when the held-by link is new.
- **R16. Data from before the record.** Workflows held before the release
  that adds R15's record are either found or reported as possibly missing by
  a named field; they're never left out in silence. A live workflow gains the
  record on its next `koto init` or `koto next` tick, with no manual
  migration. A workflow that is never ticked again (finished, parked or
  cancelled) is covered by the same rule: found, or flagged.
- **R17. Versioned shape.** The output carries `"v": 1` and is documented
  next to the read family's other outputs as a stable parseable shape. Adding
  a field doesn't change `v`; removing or renaming one does.

### Non-functional

- **R18. Cost follows the session, not the store.** For a family whose
  workflows all carry R15's record, the number of store objects the read
  touches depends on those workflows and their event logs, and doesn't grow
  with the number of other sessions in the store. If the design answers R16
  with a slower path, that path runs only for data written before the record
  and the answer says it ran.
- **R19. No change to existing commands.** Every existing koto command prints
  the same output and exits with the same codes as before, `koto status`
  included.
- **R20. Hardened reads.** The read loads anchors, links, event logs and
  templates through koto's size-capped store reads. A malformed or oversized
  anchor, link or event log gives exit 3 or a stop value; a template gives
  R7's unknown position. None of them crashes the read or yields a partial
  answer presented as whole.
- **R21. No added cost on a held tick.** A `koto next` on a workflow whose
  record already exists does no more store writes than it does today, and at
  most one extra existence check per holding anchor. The record costs at
  most one extra write the first time a given anchor holds a given workflow.
- **R22. No side effects on other koto behaviour.** The record changes no
  retention verdict, adds no hierarchy edge, and doesn't suppress or delay
  the anchor's activity events.

## Acceptance Criteria

- [ ] **AC1 (R1, R2, R3).** A test opens an anchor for harness id H, runs
      `koto init` and two `koto next` ticks on one workflow under it so the
      workflow has passed three states, then runs the read for H. The output
      parses as JSON with `"v": 1`, holds exactly one workflow whose name field
      equals the workflow's session name, and whose current-state field equals
      `current_state` from `koto status` for that workflow.
- [ ] **AC2 (R4).** In AC1's output, the workflow's transitions list has one
      entry per `transitioned`, `directed_transition` or `rewound` event in
      its event log, in log order, the first with a null source state, and
      each entry's time string is byte-equal to that event's timestamp in the
      log.
- [ ] **AC3 (R4).** A workflow that was rewound once lists the rewind as its
      own entry, marked as a rewind, at its place in log order.
- [ ] **AC4 (R5).** For a template whose states form one chain from the
      initial state to one success terminal, a workflow in its third state
      reads n = 3 and m equal to the chain's length.
- [ ] **AC5 (R5).** A template whose only extra edges are self-loops or edges
      into terminals marked as failures reads as a fixed path, with the same m
      as the chain without those edges.
- [ ] **AC6 (R6).** For a template where a state between the initial state
      and a success terminal has two distinct forward targets, the workflow
      reads a position and a null total at every state it passes.
- [ ] **AC7 (R6).** On a fixed-path template, a workflow moved by a directed
      jump to a state that isn't on the chain reads a position and a null
      total.
- [ ] **AC8 (R7).** A workflow whose compiled template is deleted, or is
      larger than the template read cap, still reads with its name, current
      state and transitions, and its position field says unknown; the read
      exits 0.
- [ ] **AC9 (R8).** After a workflow the family held is removed from the
      store, the read exits 0 and either omits it or marks it removed, as the
      design documents.
- [ ] **AC10 (R9).** A harness session that runs workflow A to a terminal
      state, then starts workflow B, reads both, in the documented order, with
      A marked past and terminal and B marked current and not terminal.
- [ ] **AC11 (R1, R9).** A workflow first held through a successor anchor
      (`-s2`) appears in the read for the same harness id as workflows held
      through the first anchor.
- [ ] **AC12 (R10).** For a harness id whose anchor is open and which has run
      no `koto init` or `koto next`, the read prints the `"v": 1` shape with an
      empty workflow list and exits 0.
- [ ] **AC13 (R11).** For a harness id koto has never opened an anchor for,
      the read exits 4, prints nothing on stdout, and stderr parses as JSON
      with `error`, `command` and an `unknown` list that contains the id.
- [ ] **AC14 (R12).** An id that fails the harness id grammar exits 2, and a
      store directory the process can't read exits 3, each with the family's
      stderr error object.
- [ ] **AC15 (R13).** For the stores from AC1 and AC10, the library call
      returns a value whose JSON form is equal to the command's stdout,
      against the local store and against a bucket store holding the same
      sessions.
- [ ] **AC16 (R14).** With the hop or request limit set below what the read
      needs, it returns the workflows it reached and a stop value from the
      family's list, and exits as the family's exit table says for that stop.
- [ ] **AC17 (R15, R21).** Running the read changes no file in the store. A
      `koto next` on a workflow whose record already exists performs the same
      number of store writes as before the change; the first hold of a
      workflow by an anchor performs at most one more.
- [ ] **AC18 (R16).** A store written by the previous koto release, holding a
      workflow under an anchor for H, reads under the new release either with
      that workflow listed or with the named field saying workflows may be
      missing. After one `koto next` on that workflow under the new release,
      the read lists it.
- [ ] **AC19 (R18).** For a family whose workflows all carry the record, the
      read for H touches the same number of store objects in a store holding
      only H's sessions and in the same store with 10,000 unrelated sessions
      added.
- [ ] **AC20 (R19).** The existing CLI snapshot and golden-output tests pass
      unchanged, and no existing command's exit codes change in the test
      suite.
- [ ] **AC21 (R17).** docs/STABILITY.md lists the read's output at `"v": 1`
      with its fields, beside the read family's other outputs.
- [ ] **AC22 (R20).** An anchor whose event log exceeds the log read cap, or
      a held-by link body that isn't valid JSON, gives exit 3 or a stop value
      naming the object, and the read doesn't crash.
- [ ] **AC23 (R22).** For a store with anchors and held workflows, the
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
- Workflows held before the release that adds the record, and never ticked
  again, are either found by a slower path or flagged as possibly missing,
  depending on what the design picks for R16.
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
- **Bounded cost is a requirement; the record is a means.** R18 fixes the
  cost, and R15, R21 and R22 fix where any record may be written and what it
  may cost or disturb. Whether the record is a pointer under the anchor, and
  what it looks like, is the design's call, and the design must say how that
  sits with the forward-read design's rejection of keying records by an
  anchor.
- **Pre-record data is never silent.** R16 lets the design choose between a
  fallback scan and a named flag, and rules out the one answer that misleads:
  an empty list that's empty because the record didn't exist yet.
- **The refusal follows the read family.** R11 and R12 use the forward-read
  design's stderr error object and exit table rather than the stdout refusal
  some older `koto session` reads print, so programs reading both families
  parse one shape. The design reconciles this with the older reads and keeps
  exit 4 meaning only "unknown" for this verb.
- **Smallest useful read first.** The first consumer needs the workflow, its
  current state, its transitions with times and n of m (AC1, AC2, AC4, AC6,
  AC12, AC13). Those come first, with the record that keeps them from
  scanning. Library parity against a bucket store, limit-driven stops and the
  pre-record path can land in later pieces, each complete when it lands.
- **A separate verb, not more fields on `koto status`.** `koto status` reads
  one workflow by name and its output is already relied on; R19 keeps it as
  it is.
