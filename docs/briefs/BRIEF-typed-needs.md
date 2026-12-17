---
schema: brief/v1
status: Draft
problem: |
  A session that wants something from the owner can only raise a question, so
  the owner can't tell an answer owed from an action, a check of an assumption
  or a review, nor what each offered choice would mean. Every such want counts
  as a question, against the open-question gate and the run's limit of twenty.
outcome: |
  A session says what it wants from the owner as a typed need, with the
  choices and what each one means, and keeps working. Whoever names a session
  reads every need open in that session's tree in one read, and a settlement
  reads back as what it meant rather than as label text.
---

# BRIEF: Typed needs

## Status

Draft

## Problem Statement

When an agent session in koto wants something from the owner, the one record
it can write is a question: an `escalate` decision addressed to
`person:owner`. The `need` subject it may carry says only whether the raiser
can settle it (`decision`, `credential`, `reserved-step`). It doesn't say what
kind of thing is wanted. An answer the owner owes, an action only they can
take, an assumption the session would like checked and a result waiting for
review all look the same in `koto decisions open`. Offered choices are labels
with no stated meaning, so a session reading a settlement back has to match
the label text it wrote to learn whether it was confirmed, declined,
overturned or done.

Because everything is a question, everything counts as one. A session that
only wants a result reviewed, and has no intention of stopping, still trips a
workflow's open-question gate and still uses one of the twenty open items a
run may hold waiting on a person. So sessions either raise fewer of these
wants than they have, leaving them in prose no read finds, or raise them and
distort the gate and the limit.

The owner's side has the same gap. What waits on the owner should be read
from one session and the sessions below it, never from the whole workspace.
koto already has that tree-scoped read for questions (`koto decisions open
--person owner --at <session>`), but it can't show a want that isn't a
question, and a listing that reaches across the workspace is a fault that
nothing should build on.

## User Outcome

An agent session that wants something from the owner raises it as a typed
need: an ask, an action, a check of an assumption or a review of a result,
with the owner's choices and what each choice means. Raising it never stops
the session. A need that isn't a question leaves the session's open-question
gate where it was, and its weight against the run's limit is a stated rule
rather than an accident.

The owner, or a program acting for them, names a session and reads in one
read every need open at that session and below it, with its kind and its
choices, and nothing from any other tree. The read stays fast enough to be
the normal way to ask "what is waiting on me here?" for a tree of many
sessions.

When the owner settles a need by choosing an option, the raising session
learns at its next look what the settlement meant, whether or not it runs a
workflow, without comparing label strings.

## User Journeys

### An agent raises an ask and keeps going

A coding agent partway through a workflow reaches a choice it would like the
owner to confirm but can proceed on a default. It raises an ask with two
options and their meanings, then ticks to its next step. The session isn't
stopped, and its open-question gate reads as it did before the ask.

### The owner reads one tree and settles a need

The owner, or a program acting for them, names the top session of a delivery
run and reads what is open there and below it. They see each need's kind,
its raiser and its options, and none of the needs raised in an unrelated run
on the same machine. They settle one by choosing an option.

### A session learns what a settlement meant

At its next `koto next`, or its next read of its own needs when it runs no
workflow, the raising session sees the settlement and what the chosen option
meant (for example, declined), and acts on that meaning.

### A large tree stays readable

A coordinator with fifty dispatched sessions holding two hundred open needs
between them reads them all from the top session, within a time the design
commits to in advance. One of those sessions holds more than twenty open
items, and the read says by what rule it was admitted or refused.

## Scope Boundary

In scope:

- The kinds of need a session can raise and the body each kind carries,
  including its options and what each option means.
- What a settlement means, read without matching label text.
- How needs that aren't questions count against the open-question gate and
  against the per-run limit of twenty open items.
- Extending the existing tree-scoped read so it lists needs, with a stated
  cost bound for a large tree.
- A raising session reading its settlements back, with or without a workflow.
- Whether a plain terminal list of the read ships with this feature.

Out of scope:

- The settle route for a program acting for the owner, and the rule for
  proving who settled; a later feature owns them, and the need's body stays
  open for them.
- Declared waits and armed or unarmed stops: a wait is what a stopped session
  waits for, a separate later feature.
- Any change to the desktop client that shows these needs; koto doesn't
  depend on it.
- Retiring the workspace-wide pending listing in the workflow skills, which
  another piece of work owns.
- A new or replacement read: this feature extends the tree-scoped one koto
  already has.

## Open Questions

- The names of the need kinds and whether an existing question becomes one of
  them.
- The rule for sessions past twenty open items, and the time budget for the
  two-hundred-need read.

None of these block the brief; the PRD and design settle them.

## References

- `docs/guides/cli-usage.md`, sections "decisions open" and "needs and
  labels", for the tree-scoped read and the `need` subject this extends.
- `docs/designs/DESIGN-decision-record.md`, the decision record questions are
  built on.
