---
schema: brief/v1
status: Accepted
problem: |
  koto counts a settlement as a person's only when an agent session vouches
  for it with a prompt or a typed turn in its own harness record. A program
  acting for the owner, with no agent turn, has no such record, so its act
  either can't be recorded or reads as an agent's.
outcome: |
  Anyone reading a settled need afterwards can tell the owner's act through
  a program from an agent's settlement, and an agent can't pass its own
  settlement off as the owner's by taking the program's route.
motivating_context: |
  Typed needs (koto pull request 997) give a session a way to ask the owner
  for a choice with options and meanings, and leave the settle route for a
  program acting for the owner, and the record of who settled, to a later
  feature. This is that feature.
---

# BRIEF: Owner settles a need through a program

## Status

Accepted

## Problem Statement

A session can raise a need to the owner: a question with options, each
option carrying a meaning such as `confirmed` or `done`. Today koto records
a settlement as the owner's only when an agent session shows the evidence for
it. Either the agent put the question to the person through its harness's
question tool, or the person typed the reply into that agent's own turn.
koto checks that evidence against the harness session's record on the
machine and signs the answer with the machine's key. Every route to a
person's settlement runs through an agent's turn.

The owner doesn't always answer inside an agent's turn. A desktop app that
lists what waits on the owner, a click on one of a need's options, a script
the owner runs from a shell: each is a program acting for the owner, with no
agent session around it and no harness record to point at. Such a program
has two routes today, and both are wrong. It can't record a person's answer,
because there is no prompt or typed turn to cite. Or it records a session's
answer, which every reader takes as an agent's settlement, and which a
typed need with options refuses anyway.

So the record loses the one fact a later reader most needs. A raiser that
woke up on a settlement, a coordinator checking what the owner decided, or
the owner auditing a run afterwards can't tell "the owner chose this" from
"an agent chose this". And because nothing marks the program's route as the
owner's, nothing stops an agent from taking it and having its own choice
read as the owner's.

## User Outcome

The owner settles a need from whatever program they use, without an agent
turn in between, and the record says the owner did it through a program,
with the option they chose and what it means. The raiser reads that the
same way whether niwa dispatched it or someone started it by hand. A
coordinator or the owner reading the run later sees, need by need, which
settlements were the owner's through a program and which were an agent's.
An agent that tries the program's route doesn't get its choice recorded as
the owner's. And an agent settling a need it's allowed to settle still does
so cheaply, with a cost someone can measure.

## User Journeys

### The owner clicks an option in a desktop app

A worker that niwa dispatched raises an action need to the owner, "run the
migration on the staging database", with options `done` and `can't do it`,
and stops on an armed stop: a wake is set for when the need settles. The
owner sees the need in a desktop app, runs the migration, and clicks
`done`. The app calls koto with the need's identity and the label. The
worker wakes, reads the need settled by the owner, through a program, with
option `done` and meaning `done`, and carries on.

### A hand-started session, settled from a shell script

A developer starts a Claude Code session by hand in one terminal, with niwa
absent and no koto workflow, and asks it to tidy a release branch. Before
deleting anything, the session raises a check need, "these three branches
are stale", with options `right` and `wrong`, and keeps working on the parts
that don't depend on it. From a second terminal the developer runs a
two-line shell script of their own that lists the session's open needs and
settles this one with `wrong`. No desktop app and no dispatcher is
involved. When the session next reads the needs it raised, it finds this
one settled by the owner, through a program named by the script, with
meaning `overturned`, and keeps the branches. Nothing in the settle call or
the record depends on how the raising session started.

### An agent settles a need it may settle

A worker raised an ask to the owner, "keep the old default?", with options
`yes` and `no`. While it waits, a decision record lands that answers the
question. Because the ask waits on a decision rather than a credential or a
step only the owner can take, its raiser is allowed to settle it on that
basis. It settles by option `no`, citing the record. The
need reads settled by the worker's session, with the agent identity koto
observed, never as the owner's. The settle is one koto call with a bounded
output, so the agent spends a known small amount to do it.

### An agent tries the program's route

A worker that has been waiting a long time on the owner calls the program's
settle route on its own need, hoping to move on. koto sees the call comes
from inside an agent session and refuses it, naming the route an agent may
use. Nothing is written, and the need stays open for the owner.

### Auditing a run

After a run finishes, the owner reads every need the run raised, with its
settlement. Each settled need names who settled it: the owner through a
program (with the program's name as the program gave it), the owner through
an agent's prompt or typed turn, or an agent session. The owner sees that two
of the eight were agents' calls and checks those two.

## Scope Boundary

**IN:**

- A koto route a program acting for the owner uses to settle an open need
  by option, with no agent turn and no workflow of its own.
- The record that route writes, read as the owner's act through a program,
  with the chosen option, its meaning and the name the program gives
  itself, in every read that reports a settlement today.
- How an agent session's settlement of the same kind of need reads, and
  what happens when an agent calls the program's route.
- A measurable bound on what an agent spends to settle a need it may settle.
- Needs raised by a session niwa dispatched and by one started by hand,
  settled the same way.

**OUT:**

- The desktop app, or any other program, and its changes. koto doesn't
  depend on or know about any of them; the route is the same for every
  caller.
- The window that shows needs to the owner. Listing needs is the scoped
  read typed needs already adds.
- Strong proof of who settled. The owner chose simplicity over strength
  here: the route trusts a caller outside an agent session as the owner,
  and doesn't try to resist an agent that deliberately hides its session.
- Typed needs themselves (kinds, options, meanings, the scoped read and the
  run read). This feature builds on them and changes none of their rules.
- Permission grants and the hooks that turn a settled need into a granted
  action. A settlement is a record; what a hook does with it belongs to the
  workspace manager.

Three questions are deliberately left to the design to settle or name as
open: the exact form of the rule that tells a program's call from an
agent's, the session the settlement is recorded in, and whether a settlement
made on one machine reaches a raiser on another.

## References

- `docs/designs/current/DESIGN-decider-fallback.md`: how a decision's
  decider is recorded today.
