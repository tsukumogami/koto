---
schema: brief/v1
status: Accepted
problem: |
  An agent session's mode, whether a person is expected to answer it or it
  carries on alone, has no home in koto. It lives only in a session
  watcher's private record, which a person or skill working inside koto
  can't update and which can't see the session's open questions to a person.
outcome: |
  A person or agent sets and reads a session's mode in koto, with who set it
  and when. A watcher that asks koto sees that mode by its next pass, leaves
  a session waiting on its own question alone, and wakes it once the
  question is answered. koto works the same with no watcher present.
motivating_context: |
  niwa now records a dispatched session's mode (tsukumogami/niwa#697) and
  gets a session stuck on a dialog moving again (tsukumogami/niwa#696,
  tsukumogami/niwa#778). A draft contract lets a workspace point niwa's
  questions about a session at a command (tsukumogami/niwa#783). The mode
  and the open questions belong with koto, which already keeps each agent
  session's anchor and its questions; this brief frames moving the mode
  there and letting a watcher read it through that contract.
---

# BRIEF: session-mode-fact

## Status

Accepted

Framed as the first hop of a scoping chain. Requirements, design and plan
follow on the same branch; nothing is built in this phase.

## Problem Statement

Every agent session koto knows about has a mode, even if nobody wrote it
down: either a person is there and expected to answer what the session asks,
or the session is meant to carry on alone. Today that fact has no home in
koto. koto keeps an anchor for each agent session, named after the runner's
session id, and it keeps the questions a session has raised and who each
one waits on. It does not keep the mode.

The mode is kept somewhere else instead. niwa records it for sessions it
dispatched, and niwa's session watcher reads that record when it decides
whether a session standing on a permission prompt or a question dialog
should be got moving. That has three consequences.

1. A person, or a skill acting on what a person typed, who changes the mode
   from inside a koto-driven session has nowhere durable to put the change
   that the session itself, a successor session, or a watcher can read
   back. The change lives in the conversation and is lost on compaction.
2. A session that has recorded a question to a person in koto, and then
   stands on a dialog asking it, looks to the watcher like any other stuck
   session. Nothing tells the watcher the session is waiting on purpose,
   so a watcher acting on its own records may dismiss the very dialog a
   person is meant to answer.
3. When that question is answered, nothing reaches the waiting session. It
   stays on its dialog until someone notices.

The fix has to respect two edges. koto is used without niwa, so whatever it
records must work and make sense with no watcher present. And a watcher
must not come to depend on koto's internal store, because koto's storage
changes between releases and may live in a shared bucket.

## User Outcome

A person working with agent sessions, and the agents themselves, can set a
session's mode in koto and read it back, and koto says who set it and when.
The record is keyed by the runner's session id, so it follows the session
rather than a process, and a one-session read stays fast on a host holding
thousands of sessions.

A workspace owner who connects niwa's questions about a session to koto sees
niwa follow koto's mode: a mode switched through koto shows in niwa's view
of the session by its next pass, with koto named as the source, and koto
has the final say. A session standing on the dialog for its own open
question to a person is left standing as waiting on purpose, and answering
that question on the same host wakes the session and tells it so. Nothing
answers or approves a dialog for anyone.

Someone who uses koto with no watcher at all gets the same mode record and
the same list of open questions, and finds nothing in koto that assumes a
watcher exists.

## User Journeys

### A person switches a session's mode and the watcher follows

A workspace owner has an auto session they now want to supervise. They set
its mode to interactive through koto. On the watcher's next pass, the
watcher's view of that session shows interactive with koto named as the
source, and the session's next dialog is left for the owner. Asked for the
session's mode, koto shows the owner as who set it and the time it was set.

### An auto session asks the owner a question and waits on purpose

An auto worker reaches a decision it can't make, records the question in
koto as open to the owner, and stands on a question dialog asking it. The
watcher sees the session standing on the dialog for its own open question
and leaves it standing. The owner answers the question on the same host,
and the watcher's next pass wakes the session with a message saying its
question was answered.

### koto on its own

A developer uses koto on a machine with no watcher installed. They set a
session's mode, read it back with who set it and when, and list the
session's open questions. All of it works, and nothing in koto's commands,
help or output refers to any particular watcher.

### A busy host

On a host whose koto store holds several thousand sessions, a watcher asks
koto for one session's mode on every pass. Each answer comes back in under
two seconds, and a mode changed between two passes is the one acted on at
the second.

## Scope Boundary

**In:**

- A mode record in koto for each agent session, keyed by the runner's
  session id, carrying the mode, who set it and when.
- Setting and reading that record from koto, with a one-session read fast
  enough to be made on every watcher pass.
- koto answering the watcher's questions, under the workspace-answers
  contract, about a session's mode and about whether the dialog it stands
  on is for its own open question to a person.
- The rule for how koto's mode answer takes precedence over the watcher's
  own mode record, and the contract change that rule needs.
- How a mode switched through niwa after dispatch reaches koto, and how the
  watcher learns that a question was answered on the same host so its pass
  can wake the session.

**Out:**

- Building any of it in this scoping phase.
- shirabe skills reading or setting the mode at their decision points; that
  is separate downstream work.
- Answering, approving or dismissing any dialog on a session's behalf.
- Waking a session for an answer given on another host.
- A new kind of question record: open questions are the escalation records
  koto already keeps, reused as they are.
- niwa-side code reading koto's store directly, or any koto-specific code
  path in niwa outside the configured command.
- Changes to niwa's authority check, unstick limits or arming.

The draft contract lets a workspace command only hold a session back, while
this feature needs koto's mode answer to have the final say. The PRD states
how far that override goes; the design says where on koto's side the mode is
kept and what the read looks like.

## References

- `docs/designs/current/DESIGN-session-retention.md`: the agent-session
  anchor, named after the runner's session id, that the mode record joins on.
- `docs/designs/DESIGN-decision-record.md` and
  `docs/prds/PRD-decision-record.md`: the escalation records and the open
  question list this feature reuses.
- `docs/guides/cli-usage.md`: koto's current commands.
