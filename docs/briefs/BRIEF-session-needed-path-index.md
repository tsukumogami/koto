---
schema: brief/v1
status: Accepted
problem: |
  `koto session needed PATH` is the removal gate a workspace manager runs
  per candidate. Its time grows with the store size, and under the cloud
  backend with one serial bucket walk per running session under PATH, so on
  9,500 sessions or an instance with many running sessions it outruns its budget.
outcome: |
  Every candidate gets a real answer in under two seconds on a store of 9,500
  sessions or more, on the local backend and the cloud backend, with the
  answers, exit codes and keep-on-doubt behavior koto gives today.
motivating_context: |
  The merged design for the store-scan half is
  `docs/designs/DESIGN-session-needed-cost.md`, status Proposed. It leaves the
  bucket walk untouched, and it left several implementation points open for
  whoever builds it. A later measurement on a cloud-backend host showed the
  walk dominates wall time for instances with more than a handful of running
  sessions.
---

# BRIEF: Making session needed fast on a large store and on the cloud backend

## Status

Accepted

This brief frames the build that follows `docs/briefs/BRIEF-session-needed-cost.md`
and `docs/designs/DESIGN-session-needed-cost.md`. Those settle the approach to
the store scan. This one adds the problem the cloud backend brings and asks
for a plan that builds both.

## Problem Statement

A workspace manager asks `koto session needed PATH` once per candidate
instance before it removes anything, under a fixed time budget, one call
after another. A call that doesn't answer in time keeps the candidate, which
is safe, but for the wrong reason: nothing running needs it.

Two costs sit in each call. The first is the local read. Every call reads
every session's header, so on a store of about 9,500 sessions it takes
seconds on a loaded host, whatever PATH is. The second is the cloud backend's bucket walk. For each
running session under PATH, koto lists the session's prefix in the bucket
and reads its successors, one session after another, about a quarter second
of network wait each. Measured on a macOS host with a real store of 809
sessions, an instance with five running sessions took 1.5 to 1.7 seconds
under the cloud backend and 0.2 to 0.4 seconds under the local one; asking
about the home directory, with 45 sessions under it, took 11.1 seconds
against under one second locally. An index doesn't touch that wait, so an
instance with more than about six running sessions misses two seconds even
with a perfect index.

The workspace manager's gate also runs under a ten-second timeout, and the
same host has seen `needed` take about that long on a busy store. The gate
keeps a candidate that times out, so a busy host removes nothing.

## User Outcome

The workspace manager gets a real answer for each of at least twenty
candidates in under two seconds on a store of at least 9,500 sessions, under
either backend, including an instance with many running sessions. The answer
and exit code are the ones koto gives today. A read that fails or times out
still keeps the path, and an index that is missing, stale or unreadable never
turns a needed path into a not-needed one: koto falls back to the scan.

The gate's ten-second timeout is stated against koto's measured time, with
margin, and changes only if the measurement says it must.

## User Journeys

A workspace manager runs a removal pass over twenty finished instances on a
store of 9,500 sessions. Each `needed` call returns in under two seconds, so
the pass removes the ones nothing runs in and keeps only the ones a running session needs.

An operator on a cloud-backend host asks whether an instance with a dozen
running sessions can go. The call returns in about the time of the slowest
bucket read, not the sum of a dozen, and says which session holds the path.

A koto upgrade lands on a host with no index. The first call falls back to
the exact scan with one line on stderr naming the fix, later calls use the
index, and no answer differs along the way.

## Scope Boundary

In scope: answering from a path index kept beside the store, with a way to rebuild
and inspect it and a periodic refresh, as the merged design settles them, and the decisions that design
leaves open; running the per-session bucket walks concurrently, within a
bound, with the same answers; measuring both on a generated store of at least
9,500 sessions and on a cloud-backend instance with more than six running
sessions; stating the gate's timeout against the measured time.

Out of scope: changing what `needed` answers, the flag that says the path's owner has ended, its
keep for anything unreadable, and its exit codes; removing the continues
relation or session lineage, which another effort owns; pruning old terminal
sessions; the workspace manager's own once-per-pass check (the design's later
phases).

## References

- `docs/briefs/BRIEF-session-needed-cost.md`, the framing this extends.
- `docs/designs/DESIGN-session-needed-cost.md`, the approach it builds.
