---
schema: brief/v1
status: Draft
problem: |
  A stopped agent session looks the same from outside whatever it waits for:
  CI, a dispatched session, the owner's answer, the owner's next instruction,
  or nothing at all. koto records what a session needs from a person, but not
  which of those needs the session is stopped on or whether anything will end it.
outcome: |
  For any stopped session, a person or a program reads from koto what it waits
  for, whether something will signal it when the wait is over, which of its
  needs hold it up and which it moved past, and that it went back to work. A
  workflow-driven session gets this without the agent doing anything.
---

# BRIEF: Declared waits

## Status

Draft

## Problem Statement

One person runs many agent sessions and has to find out, for each one that has
stopped, whether it needs them. Today a stopped session tells them almost
nothing. A session waiting on a CI run, one waiting on a session it dispatched,
one waiting on the owner's answer to a question, one that finished and wants
its next instruction, and one that simply stopped with work left and nothing
coming are all "idle". The tools that watch sessions (niwa's session watch,
bunki's window) can only guess, from the harness's view of the session and
from transcripts, and a guess can't tell a stop that will end by itself from
one that will sit forever.

That second distinction is the one that matters most when nobody is watching.
A session that stops on CI will be woken when the run finishes, if something is
set up to wake it. A session that stops with nothing set up to wake it is a
fault: it holds work up until the owner happens to look. Nothing in koto lets a
reader say which kind of stop a session is in, so nothing can catch the second
kind, and nothing can show the owner which sessions are fine to leave alone.

koto now records what a session needs from a person as a typed need, written
when the need arises, and the session can keep working after raising it. That
fixed one half of the picture and exposed the other. An open need says the
owner owes something; it doesn't say whether a session is stopped on it. A
reader looking at five open needs can't tell the one holding a session up from
the four a working session raised and moved past, and so can't tell the owner
which to answer first, or warn them when a session runs out of other work and
stops on one.

The information exists only in one place: the session, at the moment it stops.
Unless the session writes it down, it is lost, and every reader downstream goes
back to guessing.

## User Outcome

The owner, and the programs acting for them, can read any stopped session's
wait from koto. They see what it waits for, as items a program can check: these
CI checks, that dispatched session, this need, an outside event, a time, or the
owner's next instruction. They see whether the stop is armed, meaning
something will signal the session when the wait is over, or unarmed, meaning
nothing will. They see which open needs the session is stopped on and which it
raised and kept working past, and the line between the two moves when a
session that kept going runs out of work and stops on a need it raised earlier.
And once the session is back at work, it no longer reads as waiting.

A session driven by a workflow gets this for free. Where a workflow state
already means "waiting on review" or "waiting on the sessions I dispatched",
entering the state records the wait, so the agent doesn't spend a step saying
what its template already knows. A session waiting for the owner's next
instruction says so as a wait, without opening a question the owner has to
answer.

The tools built on top of koto stop guessing. The owner's window can show what
each session waits for and mark the needs that hold work up; a check for
unarmed stops has a record to check against; a wake path knows what to wait
for. Each of those is its own piece of work, and each reads the record this
feature writes.

## User Journeys

### A session stops and says what it waits for

An agent session in the middle of a task opens a pull request and has nothing
to do until CI finishes. Before it ends its turn it records a wait on the named
CI checks. The owner, glancing over their sessions, sees this one waiting on
those checks and sees the stop as armed, so they leave it alone. Had it stopped
without recording anything, a program checking for stalled sessions would read
it as stopped with nothing declared: unarmed.

### A workflow state declares the wait on entry

A coordinator's workflow reaches the state where it waits for the sessions it
dispatched. The template marks that state as waiting on those sessions. The
moment the workflow enters it, the wait is on record, with no step in the
agent's transcript that declared it, and the workflow's author, reading the
session, sees the coordinator waiting on its children by name.

### A need the session moved past becomes the one it stops on

A worker raises a need asking the owner to confirm an assumption and carries on
with the parts of its task that don't depend on the answer. The owner, reading
their open needs, sees it open and non-blocking, and knows it can wait. Later
the worker runs out of independent work and stops on that need. The owner's
next read shows it as blocking, and the stop as a wait on their answer, so it
moves to the front.

### The topmost session finishes and waits for its next instruction

The session at the top of a tree finishes what it was asked to do. It records a
wait for the owner's next instruction. The owner sees that value against the
session, and doesn't find a new question in their list asking them nothing in
particular.

### The session goes back to work

A session stopped on CI is woken when the run finishes and starts working
again. A program watching the fleet reads it next and no longer sees it as
waiting, and the wait it had is marked over, so the program doesn't wake it a
second time.

## Scope Boundary

**In scope**

- The record of a wait: what it names, how it's written, how it's marked over,
  and the read that returns a session's current wait.
- The kinds of wait the first release accepts, and which of them count as armed.
  A kind that nothing can end is left out of the first release.
- How a wait names a typed need, and the blocking or non-blocking mark on each
  open need, including a need moving from one to the other.
- Waiting for the owner's next instruction as a wait value, not a question.
- A template marker that declares a state's wait, recorded on entry.
- How the record treats a background task the session started itself, and a
  wake sent only to keep a session reachable.

**Out of scope**

- Noticing or recording unarmed stops across the fleet, and pushing a session
  that stopped unarmed to declare, arm or carry on. Those are separate features
  built on this record.
- Waking a session when its wait is met or its need is settled. This feature
  says what a session waits for; something else ends the wait.
- Sessions cut off by a usage limit, a failed request or a dead process. They
  didn't end their turn, so they declared nothing, and niwa's session watch owns
  them.
- Whether a session is interactive. A reader combines that with the wait to
  decide whether an unarmed stop is a fault; recording it is a separate feature.
- Converting shirabe's workflow templates to declare their waits. This feature
  provides the marker; the templates adopt it afterwards.
- How the owner's window shows waits. bunki reads the record; its display is
  bunki's work.

## Open Questions

- Who checks a wait on a pull request or a CI run as met, and whether koto does
  any checking at all or only records.
- How koto marks a wait over, given that it sees no turn start.
- Whether a background task the session started itself is a kind of wait. The
  harness wakes the session when the task ends, and niwa's session watch
  leaves such a session alone until this is settled.
- Whether a wake sent only to keep a session reachable leaves the wait as it
  stood.

None of these questions block the brief; the PRD and design settle them.
