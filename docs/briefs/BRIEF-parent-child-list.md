---
schema: brief/v1
status: Done
problem: |
  A batch parent finds its children by listing the store and matching names,
  and learns a child finished from a notice the child writes into the
  parent's log. A lost notice loses the result, and a lookalike name blocks
  the batch.
outcome: |
  A parent gets every child's result even when it couldn't be reached as the
  child finished, knows exactly which sessions are its children whatever they
  are called, and a rewind no longer renames anything.
---

# BRIEF: A parent holds the list of its children

## Status

Done

This brief frames koto#409 (a child's terminal tick writes into its parent's
log) together with koto#951 and koto#702 for the design that answers them,
`docs/designs/current/DESIGN-parent-child-list.md`. It adds no requirement beyond
those issues; the open questions are about where the list lives, what the
parent reads and how running batches cross over.

## Problem Statement

A batch parent creates one child session per task and waits on a
`children-complete` gate. It finds the children by listing every session in
the store and keeping those whose header names it, and it learns a child
finished from a `ChildCompleted` event that the child's tick appends to the
parent's log.

Run against a local build, with a temporary home: a finished child whose
notice couldn't be written, then removed, showed up at the parent as pending
with no state, its result gone. A session named `<parent>.<task>` that is
not a child kept the batch from completing, with nothing telling the agent
why. On the cloud backend a child that exists only in the bucket comes back
from a listing with no parent link.

## User Outcome

Whoever drives a batch, a person or an agent, sees every finished child's
result at the parent, even if the parent was unwritable, moved, or on
another host when the child finished. An unrelated session is never taken
for a child. A rewind leaves old children where and as they are.

## User Journeys

### A child finishes while the parent can't be written

Write permission on the parent is removed, a child finishes, permission
returns, the parent advances. The outcome is the child's result at the
parent, with no warning from the child's tick.

### Remove a finished child

A batch of three has two finished children; one is removed. The parent
reports both results and the third child still running.

### An unrelated session with a child-like name

A session named like a child exists before the batch spawns it. The outcome
is a batch that completes, with the unrelated session left alone.

## Scope Boundary

In scope: how a parent knows its children, how it learns their results, how
rewind treats old children, and how batches already running cross over.

Out of scope: retention and `session hierarchy` (koto#705), replacing a
session that has running children, and the cleanup command's refusal rules.

## References

- koto#409, koto#951, koto#702, the issues this brief restates.
- `docs/designs/current/DESIGN-parent-child-list.md`, the design that answers it.
