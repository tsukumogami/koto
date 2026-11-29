---
schema: brief/v1
status: Accepted
problem: |
  A caller that asks `koto session needed PATH` once per removal candidate
  waits on a cost that grows with the whole session store, not with the
  path asked about, so on a store of about 9,500 sessions it runs out of
  time and keeps candidates that no running session needs.
outcome: |
  Outside the design's two cold-index windows, where the exact scan answers,
  every candidate gets a real answer inside the caller's time budget on a
  store at its 2026-11-27 size (about 9,500 sessions) or larger, with the
  exit code and answer koto gives today.
---

# BRIEF: Answering session needed at store scale

## Status

Accepted

This brief frames the problem for the design that answers it,
`docs/designs/DESIGN-session-needed-cost.md`. It adds no requirement of its
own: how the answer gets cheaper is the design's question.

## Problem Statement

`koto session needed PATH` tells a caller whether a running session still
needs a directory: one anchored under PATH that its lineage hasn't
released, because no later member of its lineage is anchored outside PATH.
Terminal and cancelled sessions never need a path. A workspace manager runs
it as its removal gate, once per candidate instance or worktree, before it
deletes anything, so it doesn't strand a live run.

Each call reads the whole local sessions directory, whatever PATH is. So
the cost of one answer tracks the size of the store, and on a store of
about 9,500 sessions a single call takes seconds. The caller runs its gate
under a fixed time budget and asks serially, so a pass over many
candidates answers only a few of them before the budget runs out.

A candidate whose answer doesn't arrive in time is kept, which is the safe
direction, but it's kept for the wrong reason. Instances that no running
session needs stay on disk pass after pass, with a reason that says time
ran out rather than that a run needs them.

## User Outcome

Every candidate a caller asks about gets a real answer inside the caller's
time budget, on a store at its 2026-11-27 size (about 9,500 sessions) or
larger, outside two named windows. Both are windows of a cold index: after
an upgrade, until the first run builds the index, and after the index is
lost, until the next housekeeping check. Inside them the exact scan
answers. Either way the exit code and answer are the ones koto gives today:
a path that a running, unreleased session is anchored under is never
reported as not needed.

## User Journeys

A workspace manager runs one removal pass over its finished instances. It
asks `koto session needed` for each candidate and, outside the cold-index
windows, gets every answer back in time, so it removes the ones no running
session needs and keeps the rest for that reason alone.

## Scope Boundary

In scope: the time one `koto session needed` call takes on a large store,
and keeping its exit codes and answers as they are today. The caller's side
that the design changes is in scope too: the gate's check that koto has the
verb moves into an optional preflight the workspace manager runs once per
pass, not once per candidate.

Out of scope: how the answer gets cheaper, which is the design's question;
changing what the gate's answer means, or the caller's time budgets;
pruning old sessions from the store.

## References

- `docs/designs/DESIGN-session-needed-cost.md`, the design that answers it.
