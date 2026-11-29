---
schema: brief/v1
status: Accepted
problem: |
  A caller that asks `koto session needed PATH` once per removal candidate
  waits on a cost that grows with the whole session store, not with the
  path asked about, so on a store of thousands of sessions it runs out of
  time and keeps candidates no run needs.
outcome: |
  Every candidate a caller asks about gets a real answer inside the
  caller's time budget, on a store of thousands of sessions, and the answer
  is the same one koto gives today.
---

# BRIEF: Answering session needed at store scale

## Status

Accepted

This brief frames the problem for the design that answers it,
`docs/designs/DESIGN-session-needed-cost.md`. It adds no requirement of its
own: how the answer gets cheaper is the design's question.

## Problem Statement

`koto session needed PATH` tells a caller whether any stored session is
anchored under PATH, so the caller can decide whether removing a directory
would strand a live run. A workspace manager runs it as its removal gate,
once per candidate instance or worktree, before it deletes anything.

Each call reads the whole local sessions directory, whatever PATH is. So
the cost of one answer tracks the size of the store, and on a store of
thousands of sessions a single call takes seconds. The caller runs its gate
under a fixed time budget and asks serially, so a pass over many
candidates answers only a few of them before the budget runs out.

A candidate whose answer doesn't arrive in time is kept, which is the safe
direction, but it's kept for the wrong reason. Instances that no run needs
stay on disk pass after pass, with a reason that says time ran out rather
than that a run needs them.

## User Outcome

Every candidate a caller asks about gets a real answer inside the caller's
time budget, on a store of thousands of sessions. The answer is the one
koto gives today: a path a session is anchored under is never reported as
not needed.

## User Journeys

A workspace manager runs one removal pass over its finished instances. It
asks `koto session needed` for each candidate and gets every answer back in
time, so it removes the ones no run needs and keeps the rest for that
reason alone.

## Scope Boundary

In scope: the time one `koto session needed` call takes on a large store,
and keeping its answers exactly as they are today.

Out of scope: how the answer gets cheaper, which is the design's question;
changing the caller's contract with koto or its time budgets; pruning old
sessions from the store.

## References

- `docs/designs/DESIGN-session-needed-cost.md`, the design that answers it.
