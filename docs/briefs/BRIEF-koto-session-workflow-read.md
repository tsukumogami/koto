---
schema: brief/v1
status: Draft
problem: |
  A program that holds an agent harness session's id can't ask koto which
  workflow that session runs or where the session is in it. koto records the
  link only inside the workflow session, so the answer today means reading
  every session in the store and rebuilding state and position by hand.
outcome: |
  A program names a harness session and gets back, by parseable field, the
  workflows it runs, each one's current state, the transitions passed with
  the times koto's log records, and its position: n of m on a fixed path, a
  count with no total where the template branches. Existing callers see no change.
---

# BRIEF: Reading a harness session's workflow and position

## Status

Draft

## Problem Statement

An agent harness session (a Claude Code session, say) drives koto workflows.
The harness hands koto its own session id when the session starts: the
koto-skills SessionStart hook runs `koto session anchor open --harness-session
<ID>`, which opens an anchor session named `anchor-<ID>`. When the agent then
runs `koto init` or `koto next`, koto writes a held-by link,
`koto/links/held-by/<anchor>`, into the workflow session it opened or ticked.

That link points one way. It lives in the workflow, and the anchor side gets
only a throttled `anchor_activity` event, at most one per tenth of the idle
period (about 17 hours at the default), so the anchor doesn't list the
workflows it held. A program that holds the harness session id and wants to
know what that session is doing in koto has nowhere to start. It has to read
every session in the store, find the ones whose held-by link names the
anchor or one of its successors (`anchor-<ID>-s2`, `-s3`, ...), and then
assemble the answer itself: read each event log, take the last transition's
target as the current state, list the transitions with their times, load the
compiled template, and work out how far along the path the session is.

Each of those steps has a trap. A scan of the store costs time that grows
with the store: `koto session hierarchy`, which reads the whole store the
same way, takes 2.9 s at 1,381 sessions and passes 10 s at about ten
thousand under load (koto#843). The current state comes from three event
types, not one. And the projection koto already has for a template's phases,
`ordered_phases`, lists every branch in pre-order, so its length isn't a
path length for a template that branches, and the load behind it skips the
hardened template read (koto#770). A caller that gets any of this wrong shows
a position the workflow isn't in, or a total that isn't real.

koto already answers the forward questions about a workflow by name: its
state through `koto status`, its log, its holders and drivers under the
design in `docs/designs/DESIGN-koto-holder-and-reports-reads.md`. Nothing
answers the reverse question, from a harness session to its workflows.

## User Outcome

A program that holds a harness session id asks koto once and learns what
that session is doing: which workflow or workflows it runs, the state each
one is in, the transitions it passed and when, each time matching koto's own
event log, and how far along it is. Where the template fixes the path, the
program can show "step 3 of 7"; where the template branches, it shows "step
3" and never a total it would have had to guess. Every value comes by field,
so the program doesn't match wording that a later release might change.

A session that has started but runs no workflow gets an empty answer, not an
error, and an id koto has never seen gets a refusal that names it, so the
program can tell "nothing yet" from "wrong id". The read costs time that
depends on that session's own workflows, not on how many sessions the store
holds. Everything that reads koto today keeps getting exactly what it got
before.

## User Journeys

### A task page shows where its agent is

A page that tracks a running task holds the task's harness session id. On
each refresh it asks koto for that session's workflow position and shows the
workflow's name, its current state and "4 of 9". When the agent ticks to the
next state, the next refresh shows "5 of 9" with the time koto recorded for
the transition. When the task's agent hasn't started a workflow yet, the
page shows that nothing is running rather than an error.

### A test checks the state a run reached

A test harness starts a harness session, has its agent run a workflow
through three states, then asks koto, with the session id, which workflow
the session runs and which state it reached. It asserts on fields: the
workflow name, the current state, the three transitions in order with times
equal to the ones in the workflow's event log. A typo'd session id makes the
test fail on a refusal naming that id, not on an empty list.

### Reviewing a finished session's history

After a harness session ends, the developer who ran it wants to know what
it did in koto: it ran two workflows, one after the other. The read lists both,
says which is current and which ended, gives the terminal state the first
one reached, and shows the second one's position with no total because its
template branches.

## Scope Boundary

**In scope:**

- A read that starts from a harness session id and returns the workflows that
  session ran, by parseable field, in a shape versioned the way koto's other
  parseable outputs are.
- For each workflow: its current state, the transitions passed in order with
  their times from koto's event log, and its position, as n of m when the
  template fixes the path and as a position with no total when it branches.
- The empty answer for a known harness session that runs nothing, and the
  refusal naming an unknown one.
- Whatever koto must record, inside calls it already makes, so the read
  doesn't scan the store, and what the read says for sessions written before
  that record existed.
- A read that a second program can link as a library as well as call as a
  command, joining the read family the holder-and-reports design started.

**Out of scope:**

- Any change to the output or exit codes of an existing command, the
  per-workflow status read included.
- The page or program that shows the position. This feature gives it the
  data; how it renders "4 of 9" is the consumer's.
- The forward reads the holder-and-reports design covers (a workflow's
  holders, drivers, successors and direct reports), and that design's own
  records.
- Naming the harness session (its title). The read keys on the id; a name is
  the holder-and-reports design's concern.
- Estimating a remaining total for a branching template, or a time to finish.
- Gates, evidence, decisions and directives of the current state. The read
  says where a session is, not what it must do next.
- Harnesses that don't hand koto a session id. A workflow run with no anchor
  can't be found from a harness session and isn't made findable here.

## Open Questions

- How sessions and workflows written before any new record existed should
  read: a fallback scan, an empty answer, or a named state.
- How the answer orders and marks several workflows for one harness session.
- Which states count toward m, and what the position with no total counts.

## References

- `docs/designs/DESIGN-koto-holder-and-reports-reads.md`, the read family
  this read joins.
- koto#843, the measured cost of a read that scans the store.
- koto#770, the phase-list load that skips the hardened template read.
