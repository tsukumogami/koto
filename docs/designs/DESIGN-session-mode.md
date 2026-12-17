---
schema: design/v1
status: Draft
problem: |
  koto keeps an anchor for every agent session but no mode, no record of a
  program's report that the owner is present, and no read that answers
  "interactive now, and why". The PRD fixes the read rule; this design picks
  where the three facts live, how a read finds them for one session in under
  two seconds on a store of 5,000, how writes stay whole under races, what
  commands carry them, and how a watcher reaches them without koto naming it.
upstream: docs/prds/PRD-session-mode.md
---

# DESIGN: session-mode

## Status

Draft

## Context and Problem Statement

The PRD asks koto to keep, per agent session, a mode record (mode, origin,
setter, label, time), leases a program renews, and the latest activity a caller
reported, and to answer one read under a fixed rule: a person's hand-set mode
first, then a live lease, then recent activity, then any other record, and
interactive with `no-record` when there is none. The answer must follow a
session across resumes and cleared contexts, stay on the host it was written
on, and come back in under two seconds on a store of 5,000 sessions.

koto already has most of the pieces:

- Each runner id gets an anchor, `anchor-<runner id>`, whose creating
  `anchor_started` event names its predecessor when a resume or a cleared
  context gave the session a new id (`recorded_predecessor` in
  `src/session/anchor.rs`). There is no backward walk helper; the existing
  multi-hop walks go forward and scan the whole store.
- `koto/anchor/authority` is a bare file under the anchor's context directory,
  written by `write_authority` (temporary file, fsync, rename) inside the
  family lock, read without a lock, kept out of the manifest so it never
  syncs, and dropped by exact name on import (`dropped_on_import` in
  `src/session/import_links.rs`).
- `koto context add` refuses agent writes under the `koto/` prefix
  (`check_writer_key`).
- `host_env` reads `CLAUDE_CODE_SESSION_ID`; the agent-session test also
  accepts `KOTO_ANCHOR`.

What's missing is a general locked write for a koto-owned anchor key, a
backward chain walk bounded to the chain, a check that the latest prompt in a
transcript was labelled a person's, the commands, and a bench that holds the
read to its bound.

## Decision Drivers

- The read is asked on every pass of a watcher, for every session it watches.
  It must open only the asked session's chain.
- A lease must lapse with nothing running: expiry is compared to koto's clock
  at read time.
- Writes from two processes must never interleave, and a reader must never see
  half a record.
- Nothing about presence may leave the host: a mode set here must not be
  replaced by a stale copy from another host.
- Nothing inside an agent session may extend its own presence.
- koto names no watcher. Mapping koto's answer to a watcher's vocabulary is
  the workspace's job.
- The answer object must leave room for the wait design's fields, so one read
  can carry both.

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
