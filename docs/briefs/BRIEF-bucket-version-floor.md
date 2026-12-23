---
schema: brief/v1
status: Accepted
problem: |
  Several hosts write one shared cloud bucket, and nothing in it says
  which koto releases may write it. An older build keeps writing the old
  way, so any guarantee that needs every writer current can only be
  confirmed by checking each host by hand.
outcome: |
  A bucket records the oldest koto release that may write it; a release
  that knows this and doesn't meet it refuses to write, naming both
  versions, and still reads. Only an operator moves the minimum, and
  session replace can tell when it's in effect before it seals.
---

# BRIEF: A minimum koto version for a shared bucket

## Status

Accepted

This brief frames the problem for the design that answers it,
`docs/designs/DESIGN-bucket-version-floor.md`. It adds no requirement of
its own beyond koto#669 and the floor requirements session replace states:
where the minimum lives and how it's checked are the design's questions.

## Problem Statement

A cloud bucket is shared by every host that points at it. When koto
changes what it writes, an older build on some host keeps writing the old
way, and the bucket can't tell. koto#669 names the first place this hurts:
the bucket's name index can only be declared complete once every writer
maintains it, and the only way to know that today is to ask each host. One
forgotten host quietly breaks the guarantee.

Session replace (`docs/designs/current/DESIGN-session-replace.md`) turns this into
a precondition. A replace seals the old session, and a build too old to
honour the seal would write past it. Replace can't make an old build read
something it predates, so builds below a named release have to be stopped
before their first write, and replace has to know that they are before it
seals.

## User Outcome

An operator records a minimum release for a bucket with one command, after
confirming the hosts that should keep writing run it. From then on, a host
running a release that knows about the minimum and doesn't meet it writes
nothing to that bucket: each writing command refuses with its own version,
the minimum and how to upgrade, and reads keep working. A command that
meets the minimum costs what it cost before. Session replace asks whether
the minimum is in effect and refuses to seal when it isn't.

## User Journeys

An operator ships a release that replace needs, confirms each host has
upgraded, and raises the bucket's minimum to it. A host nobody upgraded
runs `koto next` and gets a refusal naming both versions, with nothing
written; its owner upgrades and runs the command again. A few minutes
later, replace finds the minimum in effect and goes on.

## Scope Boundary

In scope: where the minimum lives in the bucket, how a writing command
checks it without slowing a tick, what a refused build sees, how the
minimum is raised and lowered, and how replace learns it is in effect.

Out of scope: builds that predate the check, which nothing in the bucket
can refuse; migrating sessions to a new layout when the minimum rises;
making `koto session index declare` depend on the minimum; the local
backend, which has no shared bucket.

## References

- koto#669, the issue this brief answers.
- `docs/designs/current/DESIGN-session-replace.md`, whose floor requirements this
  brief carries.
- `docs/designs/DESIGN-bucket-version-floor.md`, the design that answers it.
