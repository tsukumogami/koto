---
schema: brief/v1
status: Done
problem: |
  A session can't be continued in a new one that holds everything it held:
  import is cloud-only, loses decisions on a second hop and commits without
  a condition, and supersede fences first and copies only chosen keys.
outcome: |
  Anyone can replace a session that stands alone with a whole new one, under
  a new id and by default the same name, with the same command and result on
  one host and between two, after which every writer on every host is
  refused at the old one and told where the new one is.
---

# BRIEF: Replace a session with a whole new one

## Status

Done

This brief frames the need that `docs/designs/current/DESIGN-session-replace.md`
answers. It restates the gaps koto#560, koto#583, koto#375 and koto#745
describe, and the import-marker hazard of half-done moves, and adds one
requirement those issues leave implicit: the name moves to the new session
by default.

## Problem Statement

People and scripts keep returning to an old session for three reasons. A
successor holds only part of its predecessor: `init --supersede` copies the
keys a caller lists, and a carry that fails strands both runs (koto#560).
A successor reads its decisions by walking back through predecessors, so
removing an old session loses answers, and `session import` drops decisions
an earlier import carried. And the old session has no reliable way to refuse
a late writer: import's commit is an unconditional marker, and a fenced
session reads alive forever for retention (koto#583).

## User Outcome

Whoever runs a long-lived workflow, a person or an agent, can retire a
session into a fresh one that holds every event, key, decision, answer and
template, and then remove the old one by hand with nothing lost. Callers
that rebuild a session's name on each use keep reaching the live session.
A host that still holds the old session, or an older koto on some path, is
refused and told the successor's name rather than writing into either.

## User Journeys

### Replace in place, same name

A session `scope-x` has run for weeks. Its owner runs
`koto session replace scope-x`. The outcome is a session still called
`scope-x`, with a new id, every key and decision, and `koto next` working as
before; a second host that held the old copy is refused once, then follows.

### Replace from another host

The same command on a second host against the same bucket gives the same
result. If the connection drops mid-copy, running it again finishes without
copying what already arrived (koto#745).

### Replace with a fresh start

`koto session replace scope-x --restart --template new.md` gives a session
at the new template's first state that still holds the old keys and
decisions, with the old log kept for the record.

### A session that doesn't stand alone

A session with a running child, an open request leg or an open question is
refused, with each tie named, and nothing is written.

## Scope Boundary

In scope: a session that stands alone, on the local and cloud backends;
what moves, how the old session is sealed, how writers learn of it, how a
replace recovers and races, and how import and supersede coexist with it.

Out of scope: replacing a session inside a live tree and moving its ties;
the version floor itself (koto#669); making import commit conditionally;
atomic pulls (koto#375), which the design recommends but doesn't require.

## References

- koto#560, koto#583, koto#375, koto#745 and koto#669, the issues this brief
  draws on.
- `docs/designs/current/DESIGN-session-replace.md`, the design that answers it.
