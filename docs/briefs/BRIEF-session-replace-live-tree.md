---
schema: brief/v1
status: Accepted
problem: |
  Replace refuses any session with live ties, and supersede, the only other
  way to change a session's driver, moves none of them: a superseded
  parent's running child reports to a fenced log, and a superseded child's
  parent waits on a slot that never finishes.
outcome: |
  Anyone can replace a session with live ties (children, a parent, legs,
  questions, a pin, an anchor), every result and answer reaches the new
  session, and what can't move between hosts is refused by name.
---

# BRIEF: Replace a session inside a live tree

## Status

Accepted

This brief frames the need that
`docs/designs/DESIGN-session-replace-live-tree.md` answers. It builds on
`docs/briefs/BRIEF-session-replace.md`, whose design replaces a session
that stands alone and refuses every live tie, and on
`docs/briefs/BRIEF-parent-child-list.md`, whose design has a parent keep
the list of its children in its own log. It restates what koto#676,
koto#1003, koto#1007 and koto#967 describe, and the read-time standing
problem found while reviewing koto#1023.

## Problem Statement

The sessions whose driver most often has to change are the ones tied to
others: a coordinator with workers and open questions, a batch parent, a
batch child, a run bound to a request leg. Replace, as designed for a
session that stands alone, refuses all of them. `init --supersede` accepts
them and moves nothing. Superseding a parent with a running child succeeds
without mentioning the child; when the child finishes it can't tell the
fenced parent, and the new parent is never told. Superseding a child leaves
the successor a root, so the parent's batch can't complete (koto#676). A
leg bound to the old session can't be bound to the new one. Questions
addressed to an agent session's anchor depend on read-time rules about who
took the anchor over, and an answer can stop counting when its answerer is
handed over again (koto#1007, koto#1023).

## User Outcome

Whoever runs a long-lived tree of sessions, a person or an agent, can
replace any session in it and carry on. A parent replaced while a child
runs gets that child's result. A child replaced mid-batch fills its slot.
A replaced session that owed a leg result or asked a question delivers the
result and reads the answer. A new coordinator sees and answers the
questions its workers addressed to the old one, and those answers keep
counting after any number of later replaces. A stale driver that still
types the session's name is refused. Nothing keeps the old session alive
for the new one's sake.

## User Journeys

### Replace a coordinator while its workers run

A coordinator session has running workers, two open questions addressed to
its agent session's anchor and a pin. A new agent session runs
`koto session replace coordinate-x`. The workers keep running, report to
the new session, and their questions list at it; it answers one and passes
the other up. The old agent session, if it's still alive, is refused when
it tries to advance, and is told who took over.

### Replace a batch child

A batch child's driver has to stop partway. `koto session replace
batch.task-b` gives a new session under the same name, the parent's batch
completes with its result in `task-b`'s slot, and nothing about the
parent was rewritten by the replace.

### Replace a parent from another host

A reviewer tries to replace a parent from a second host while a child
runs, and is refused with that child named. Once the child finishes, the
same command succeeds and the new parent holds the child's result.

## Scope Boundary

In scope: which live ties a replace carries and how, the order of writes
around the seal, how reads turn an old id or place into the live session,
how standing to answer is recorded, how a stale driver is stopped, how
retention treats the sealed source and the successor, and what is refused
across hosts.

Out of scope: replacing an anchor itself; moving running children to
another host; delivering a leg's result across hosts (koto#970); the
version floor (koto#669); fork.

## References

- koto#676, koto#1003, koto#1007, koto#967, koto#970 and koto#1023, the
  issues and pull request this brief draws on.
- `docs/designs/current/DESIGN-session-replace.md` and
  `docs/designs/current/DESIGN-parent-child-list.md`, the designs it builds on.
- `docs/designs/DESIGN-session-replace-live-tree.md`, the design that
  answers it.
