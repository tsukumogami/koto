---
schema: design/v1
status: Draft
problem: |
  When a session is removed, its open questions and needs go with it or are
  left stranded. koto's removal check releases an unfinished run whatever it
  holds once its harness sessions have ended, and nothing hands the
  session's decision records to the session that dispatched it. The parent
  can't find what a removed child decided, or what it was still waiting on.
---

# DESIGN: Teardown hands a child's decisions to its parent

## Status

Draft

## Context and Problem Statement

A coordinator dispatches workers. Each worker records its decisions in its
own koto session: questions raised, settled, withdrawn, answered, mooted or
carried, and needs raised or met. When the worker's instance is removed,
`koto session needed` decides whether the removal goes ahead. Today it
releases an unfinished run with `--owner-ended`, whatever questions the run
still holds, and the run's store goes with the instance. Two things are lost:

- **Open items.** A dead worker's open question or need is removed, or it
  stays in a store no one reads. Nothing tells the coordinator it existed.
- **The record.** What the worker decided, and why, is gone with its store.
  A coordinator reviewing the work later can't read it.

The fix has four parts:

1. **A copy at record time.** When a session writes a decision record, koto
   writes a standalone copy into its parent's reserved area. The copy holds
   the record, the escalation packets, the child's own entries aimed at it,
   a header snapshot and the cited events, so it reads with the child gone.
2. **Import and dismiss.** The session responsible for a child's open item
   either imports it, as a new item of its own linked to the original, or
   dismisses it with a disposition and a reason. Nothing has a default
   disposition.
3. **A removal that waits.** `koto session needed` keeps a path while any
   session under it holds an open item, or owes a copy, with or without
   `--owner-ended`. Its kept line names the responsible session. The check
   stays read-only; a separate ensure command writes owed copies first.
4. **One exception to one-writer.** The decision-record design says nothing
   writes into another session. This adds one stated exception: koto,
   create-only, copy bundles only, into the reserved area only.

The niwa side, running the ensure command before the check in the removal
hook, is a dependency this design names but doesn't specify.

## Decision Drivers

- **Nothing dropped by default.** An open item leaves a session only by an
  import or a dismissal that someone recorded.
- **The parent is responsible.** The session that dispatched the child (or
  the nearest reachable one above it) handles its items, not a person.
- **Readable after the child is gone.** A copy needs nothing from the
  child's store.
- **The removal check stays read-only.** Two tests hash the store around
  it, and its contract is that it writes nothing.
- **Workers run in other workspace prefixes.** Each niwa-dispatched worker
  runs in its own instance, so its prefix differs from its coordinator's.
- **koto's checks are consistency checks.** Anyone with the bucket
  credentials can write any prefix; per-prefix permissions are the
  boundary.
- **No bulk rewrite of history.** Existing records aren't backfilled across
  the fleet.
- **One corner is still open.** When no session in a child's chain is
  reachable, whether the owner sees its items as a last resort hasn't been
  decided. The design has to work either way.

## Considered Options

Not written yet: a later /design phase replaces this line.

## Decision Outcome

Not written yet: a later /design phase replaces this line.

## Solution Architecture

Not written yet: a later /design phase replaces this line.

## Implementation Approach

Not written yet: a later /design phase replaces this line.

## Security Considerations

Not written yet: a later /design phase replaces this line.

## Consequences

Not written yet: a later /design phase replaces this line.
